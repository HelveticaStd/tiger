//! A registry of all the script variables that have been defined somewhere.
//!
//! It is filled by scanning all script for the effects that create variables, lists, and maps,
//! and is then used to warn about variables that are read but never set anywhere.
//!
//! Variables belong to the scope object they were set on, so every scope type is a separate namespace
//! for variable names. During validation, the scope types that variables are set on and read from are
//! recorded here, together with the scope types of their values.
//!
//! The value of a variable may come from another variable, which may be validated later. That's why
//! the script is validated repeatedly, until [`Variables::finish_pass`] finds nothing new about the
//! types of the values. During each pass the known types don't change, so
//! that the results don't depend on the order of validation.
//!
//! Local variables are not handled here. Their lifetime is limited to one script execution, so
//! they are tracked by the [`ScopeContext`](crate::context::ScopeContext) instead.

use std::collections::BTreeSet;
use std::fmt::{Display, Formatter};
use std::sync::{Mutex, RwLock};

use rayon::iter::{IntoParallelRefIterator, ParallelIterator};

use crate::block::{BV, Block, Comparator, Eq::Single, Field};
use crate::cancel::is_canceled;
use crate::helpers::{TigerHashMap, TigerHashSet, stringify_list};
use crate::parse::pdxfile::PdxfileMemory;
use crate::report::{ErrorKey, Fix, untidy, warn};
use crate::scopes::Scopes;
use crate::text::Text;
use crate::token::{Loc, Token};

/// The separate namespaces of non-local script variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VarKind {
    Variable,
    GlobalVariable,
    List,
    GlobalList,
    Map,
    GlobalMap,
}

impl VarKind {
    pub const ALL: [VarKind; 6] = [
        VarKind::Variable,
        VarKind::GlobalVariable,
        VarKind::List,
        VarKind::GlobalList,
        VarKind::Map,
        VarKind::GlobalMap,
    ];

    /// Deduce the variable namespace from the name of the trigger, effect, iterator or scope
    /// prefix that uses it, such as `has_global_variable_list` or `var`.
    /// Returns `None` for the local variants, which are not handled by the registry.
    pub fn from_key(key: &str) -> Option<Self> {
        let key = key.to_ascii_lowercase();
        if key.contains("local_") {
            return None;
        }
        let global = key.contains("global_");
        let kind = if key.contains("map") {
            if global { VarKind::GlobalMap } else { VarKind::Map }
        } else if key.contains("list") {
            if global { VarKind::GlobalList } else { VarKind::List }
        } else if global {
            VarKind::GlobalVariable
        } else {
            VarKind::Variable
        };
        Some(kind)
    }

    /// Global variables don't belong to a scope object.
    pub fn is_global(self) -> bool {
        matches!(self, VarKind::GlobalVariable | VarKind::GlobalList | VarKind::GlobalMap)
    }

    fn index(self) -> usize {
        self as usize
    }

    /// How to refer to this kind of variable when its name follows directly.
    pub fn prefix(self) -> &'static str {
        match self {
            VarKind::Variable => "var:",
            VarKind::GlobalVariable => "global_var:",
            VarKind::List => "variable list ",
            VarKind::GlobalList => "global list ",
            VarKind::Map => "variable map ",
            VarKind::GlobalMap => "global variable map ",
        }
    }

    /// Example effect that creates this kind of variable, for use in messages.
    pub fn creator(self) -> &'static str {
        match self {
            VarKind::Variable => "set_variable",
            VarKind::GlobalVariable => "set_global_variable",
            VarKind::List => "add_to_variable_list",
            VarKind::GlobalList => "add_to_global_variable_list",
            VarKind::Map => "add_to_variable_map",
            VarKind::GlobalMap => "add_to_global_variable_map",
        }
    }
}

impl Display for VarKind {
    fn fmt(&self, f: &mut Formatter) -> std::fmt::Result {
        let s = match self {
            VarKind::Variable => "variable",
            VarKind::GlobalVariable => "global variable",
            VarKind::List => "variable list",
            VarKind::GlobalList => "global variable list",
            VarKind::Map => "variable map",
            VarKind::GlobalMap => "global variable map",
        };
        f.write_str(s)
    }
}

/// A reference to a variable, list or map on a scope object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarRef {
    pub kind: VarKind,
    pub name: Text,
    /// The possible types of the scope object. It's `Scopes::all()` if the type is not known, and
    /// for global variables.
    pub owner: Scopes,
}

impl VarRef {
    pub fn new(kind: VarKind, name: Text, owner: Scopes) -> Self {
        Self { kind, name, owner: if kind.is_global() { Scopes::all() } else { owner } }
    }

    pub fn global(kind: VarKind, name: Text) -> Self {
        Self { kind, name, owner: Scopes::all() }
    }

    fn key(&self) -> VarKey {
        (self.kind, self.name.clone())
    }

    /// Is it known which scope type's namespace this variable is in?
    fn is_owner_known(&self) -> bool {
        is_owner_known(self.kind, self.owner)
    }
}

/// Is it known which scope type's namespace a variable on `owner` is in?
fn is_owner_known(kind: VarKind, owner: Scopes) -> bool {
    kind.is_global() || owner != Scopes::all()
}

/// What is known about a value that is stored in a variable or added to a variable list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VarValue {
    Known(Scopes),
    /// The value is this literal flag, without the `flag:` prefix.
    Flag(Text),
    /// The value is taken directly from another variable.
    Copy(VarRef),
}

impl VarValue {
    /// Return the value for script that stores `target`, which was found to have one of the types in
    /// `scopes` and to come from the variable `source`, if any.
    pub fn new(target: &Token, scopes: Scopes, source: Option<VarRef>) -> Self {
        if let Some(source) = source {
            Self::Copy(source)
        } else if let Some(flag) = literal_flag(target) {
            Self::Flag(flag)
        } else {
            Self::Known(scopes)
        }
    }
}

/// If `target` is a literal flag such as `flag:foo`, then return its name.
fn literal_flag(target: &Token) -> Option<Text> {
    let (prefix, name) = target.split_once(':')?;
    prefix.lowercase_is("flag").then(|| name.text().clone())
}

type VarKey = (VarKind, Text);

/// A place where a variable on one of the types in `owner` is set to, or used as, one of the types
/// in `scopes`.
#[derive(Debug, Clone, PartialEq)]
struct Place<T> {
    owner: Scopes,
    scopes: Scopes,
    origin: T,
}

/// The script that sets a variable.
#[derive(Debug, Clone, PartialEq)]
struct SetOrigin {
    token: Token,
    value: VarValue,
}

/// Everything known about the variables with a certain name, on all scope types.
#[derive(Debug, Clone, PartialEq)]
struct VarInfo<S = SetOrigin, U = Token> {
    sets: Vec<Place<S>>,
    uses: Vec<Place<U>>,
    /// Is there a place that sets the variable, but that was not seen during validation?
    has_unseen_sets: bool,
}

/// The part of [`VarInfo`] that determines the types of the variables.
type VarTypes = VarInfo<(), ()>;

impl<S, U> Default for VarInfo<S, U> {
    fn default() -> Self {
        Self { sets: Vec::new(), uses: Vec::new(), has_unseen_sets: false }
    }
}

impl VarInfo {
    fn types(&self) -> VarTypes {
        VarInfo {
            sets: place_types(&self.sets),
            uses: place_types(&self.uses),
            has_unseen_sets: self.has_unseen_sets,
        }
    }
}

fn place_types<T>(places: &[Place<T>]) -> Vec<Place<()>> {
    let mut types: Vec<_> = places
        .iter()
        .map(|place| Place { owner: place.owner, scopes: place.scopes, origin: () })
        .collect();
    types.sort_unstable_by_key(|place| (place.owner.bits(), place.scopes.bits()));
    types.dedup();
    types
}

/// The types of variables that were learned by validating a mod. They don't refer to the loaded
/// files, so they can be used after reloading the mod.
#[derive(Clone, Debug, Default)]
pub struct VariableTypes(TigerHashMap<VarKey, VarTypes>);

/// Two places in the script that treat a variable as different scope types.
#[derive(Debug)]
struct Conflict {
    var: VarRef,
    /// Is this about the values that the variable is set to, or about how it's used?
    is_set: bool,
    token: Token,
    scopes: Scopes,
    other_token: Token,
    other_scopes: Scopes,
}
#[derive(Debug)]
pub struct Variables {
    /// The registered names, one map per [`VarKind`], with the places where they are set.
    namespaces: [TigerHashMap<Text, TigerHashSet<Loc>>; 6],

    /// Value types that were set in the config file. They apply regardless of the owner's scope type.
    overrides: TigerHashMap<VarKey, Scopes>,
    /// What was learned about the variables in the previous validation pass.
    known: RwLock<TigerHashMap<VarKey, VarTypes>>,

    /// The places that set a variable, as found during the current validation pass.
    sets: Mutex<TigerHashMap<VarKey, Vec<Place<SetOrigin>>>>,
    /// The places that use the value of a variable, as found during the current validation pass.
    uses: Mutex<TigerHashMap<VarKey, Vec<Place<Token>>>>,
    /// The places that compare a variable to a literal flag, or look for one in a variable list, as
    /// found during the current validation pass. The tokens are the flags.
    flag_tests: Mutex<Vec<(VarRef, Token)>>,
    /// The scope types that variables were read from, as found during the current validation pass.
    read_from: Mutex<Vec<(VarKind, Token, Scopes)>>,
    /// The variables that are read somewhere, as found during the current validation pass.
    read: Mutex<TigerHashSet<VarKey>>,
    /// The names of variables that are mentioned in gui or localization code. It's not always known
    /// what kind of variable that code reads.
    mentioned: Mutex<TigerHashSet<Text>>,
    /// The places that read, change or remove a global variable, as found during the current
    /// validation pass.
    global_references: Mutex<TigerHashMap<Text, TigerHashSet<Loc>>>,

    /// Global variables that are removed in the same block of script that set them, or in a block
    /// inside it. These are the tokens that name the variable where it's set and where it's removed.
    removed_globals: Vec<(Token, Token)>,
}

impl Variables {
    pub fn new() -> Self {
        Self {
            namespaces: Default::default(),
            overrides: TigerHashMap::default(),
            known: RwLock::default(),
            sets: Mutex::default(),
            uses: Mutex::default(),
            flag_tests: Mutex::default(),
            read_from: Mutex::default(),
            read: Mutex::default(),
            mentioned: Mutex::default(),
            global_references: Mutex::default(),
            removed_globals: Vec::new(),
        }
    }

    /// Return a registry with the same knowledge about types, but without any registered names.
    pub fn without_names(&self) -> Self {
        let known = RwLock::new(self.known.read().unwrap().clone());
        Self { overrides: self.overrides.clone(), known, ..Self::new() }
    }

    /// Set the type of a variable's value from the config file.
    pub fn config_override(&mut self, kind: VarKind, name: Text, scopes: Scopes) {
        self.overrides.insert((kind, name), scopes);
    }

    pub fn register(&mut self, kind: VarKind, name: &Token) {
        let places = self.namespaces[kind.index()].entry(name.text().clone()).or_default();
        places.insert(unlinked(name.loc));
    }

    /// Return the names of the variables with all the places that set them.
    pub fn iter_places(&self) -> impl Iterator<Item = (VarKind, &Text, Loc)> {
        VarKind::ALL.into_iter().flat_map(|kind| {
            let names = self.namespaces[kind.index()].iter();
            names.flat_map(move |(name, locs)| locs.iter().map(move |&loc| (kind, name, loc)))
        })
    }

    /// Scan blocks of script for effects that set a variable, and register its name.
    ///
    /// Inside the bodies of macro effects, names built from `$PARAM$` are not parsed whole, so
    /// what gets registered there is junk; that's harmless. The real names come from expanding
    /// the calls, including the calls found inside those expansions.
    pub fn scan(
        &mut self,
        blocks: &[&Block],
        macro_effects: &MacroEffects,
        memory: &PdxfileMemory,
    ) {
        let scanner = Scanner::new(macro_effects);
        // Calls that were already expanded, by effect name and argument values.
        let mut seen_calls = TigerHashSet::default();
        let mut found = Scanner::scan_all(blocks, |block, found| {
            let start = found.names.len();
            scanner.scan(block, found);
            // If the whole name is a macro parameter, then this found the name of the parameter
            let parms = block.macro_parms();
            if !parms.is_empty() {
                let names = found.names.split_off(start);
                found
                    .names
                    .extend(names.into_iter().filter(|(_, name)| !parms.contains(name.text())));
            }
            find_removed_globals(block, &mut Vec::new(), &mut found.removed_globals);
        });
        self.removed_globals.append(&mut found.removed_globals);
        loop {
            for (kind, name) in &found.names {
                self.register(*kind, name);
            }
            found.calls.retain(|(key, args)| {
                let values: Vec<Text> = args.iter().map(|(_, arg)| arg.text().clone()).collect();
                seen_calls.insert((key.text().clone(), values))
            });
            if found.calls.is_empty() || is_canceled() {
                break;
            }
            found = Scanner::scan_all(&found.calls, |(key, args), found| {
                if let Some((block, _)) = scanner.macro_effects.get(key.as_str())
                    && let Some(expanded) = block.expand_macro(args, key.loc, memory)
                {
                    scanner.scan(&expanded, found);
                }
            });
        }
    }

    pub fn exists(&self, kind: VarKind, name: &str) -> bool {
        self.namespaces[kind.index()].contains_key(name)
    }

    /// Warn if the variable `name` is never created anywhere in the mod or vanilla.
    /// `info` overrides the explanation in the report.
    pub fn verify_exists(&self, kind: VarKind, name: &Token, info: Option<&str>) {
        // Names with unexpanded macro parameters can't be checked.
        if name.as_str().contains('$') || name.as_str().is_empty() {
            return;
        }
        if !self.exists(kind, name.as_str()) {
            let msg = format!("{kind} `{name}` is never set");
            let info = info.map(str::to_owned).or_else(|| self.suggest(kind, name.as_str()));
            let info = info
                .unwrap_or_else(|| format!("no `{}` or similar effect creates it", kind.creator()));
            warn(ErrorKey::UnknownVariable).msg(msg).info(info).loc(name).push();
        }
    }

    /// Record that the script sets variable `var` to `value`. `name` is the token that names it.
    pub fn record_set(&self, var: &VarRef, name: &Token, value: VarValue) {
        // The scopes of a copied value are determined in `solve`.
        let scopes = match value {
            VarValue::Known(scopes) => scopes,
            VarValue::Flag(_) => Scopes::Flag,
            VarValue::Copy(_) => Scopes::empty(),
        };
        let origin = SetOrigin { token: name.clone(), value };
        let place = Place { owner: var.owner, scopes, origin };
        self.sets.lock().unwrap().entry(var.key()).or_default().push(place);
    }

    /// Record that the script compares variable `var` to `target`, or looks for `target` in it if it's
    /// a variable list. This only matters if `target` is a literal flag.
    pub fn record_test(&self, var: &VarRef, target: &Token) {
        if literal_flag(target).is_some() {
            self.flag_tests.lock().unwrap().push((var.clone(), target.clone()));
        }
    }

    /// Record that the script reads variable `name` from a scope object of one of the types in `owner`.
    pub fn record_read(&self, kind: VarKind, name: &Token, owner: Scopes) {
        if !kind.is_global() && owner != Scopes::all() {
            self.read_from.lock().unwrap().push((kind, name.clone(), owner));
        }
    }

    /// Record that something reads the variable `name`.
    pub fn mark_read(&self, kind: VarKind, name: &Token) {
        self.read.lock().unwrap().insert((kind, name.text().clone()));
    }

    /// Record that `name` is an argument in gui or localization code, so it may be a variable name.
    pub fn mark_mentioned(&self, name: &Token) {
        if VarKind::ALL.iter().any(|&kind| self.exists(kind, name.as_str())) {
            self.mentioned.lock().unwrap().insert(name.text().clone());
        }
    }

    /// Return the variables that are set but never read, each with the first place that sets it.
    ///
    /// One line in a scripted effect can set many variables, if their names are built from macro
    /// parameters. Those are only returned if none of them are read, and then only one of them.
    fn unused(&self) -> Vec<(VarKind, &Text, Loc)> {
        let read = self.read.lock().unwrap();
        let mentioned = self.mentioned.lock().unwrap();
        let mut unused = Vec::new();
        for kind in VarKind::ALL {
            let names = &self.namespaces[kind.index()];
            let is_read =
                |name: &Text| mentioned.contains(name) || read.contains(&(kind, name.clone()));
            let read_locs: TigerHashSet<Loc> = names
                .iter()
                .filter(|(name, _)| is_read(name))
                .flat_map(|(_, locs)| locs.iter().copied())
                .collect();
            let mut by_loc: TigerHashMap<Loc, &Text> = TigerHashMap::default();
            for (name, locs) in names {
                if name.contains('$') || is_read(name) || !locs.is_disjoint(&read_locs) {
                    continue;
                }
                if let Some(&loc) = locs.iter().min() {
                    let example = by_loc.entry(loc).or_insert(name);
                    // The unexpanded name is cut off at the macro parameter, so prefer longer ones
                    if (name.len(), name.as_str()) > (example.len(), example.as_str()) {
                        *example = name;
                    }
                }
            }
            unused.extend(by_loc.into_iter().map(|(loc, name)| (kind, name, loc)));
        }
        unused.sort_by_key(|&(_, _, loc)| loc);
        unused
    }

    /// Warn about variables that are set but never read. This must be done after everything else has
    /// been validated.
    pub fn report_unused(&self) {
        for (kind, name, loc) in self.unused() {
            let msg = format!("{kind} `{name}` is set but never read");
            untidy(ErrorKey::UnusedItem).msg(msg).loc(loc).push();
        }
    }

    /// Record that the script reads, changes or removes the variable `name`.
    pub fn record_reference(&self, kind: VarKind, name: &Token) {
        if kind == VarKind::GlobalVariable {
            let mut references = self.global_references.lock().unwrap();
            references.entry(name.text().clone()).or_default().insert(unlinked(name.loc));
        }
    }

    /// Return the global variables that are only used between the place where they are set and the
    /// place where they are removed, both in the same block of script. These are the tokens that name
    /// the variable in those places, and the number of places that use it.
    fn temporary_globals(&self) -> Vec<(&Token, &Token, usize)> {
        let kind = VarKind::GlobalVariable;
        let read = self.read.lock().unwrap();
        let mentioned = self.mentioned.lock().unwrap();
        let references = self.global_references.lock().unwrap();
        let mut found: Vec<(&Token, &Token, usize)> = Vec::new();
        for (set, removed) in &self.removed_globals {
            let name = set.text();
            if mentioned.contains(name) || !read.contains(&(kind, name.clone())) {
                continue;
            }
            let position = |loc: &Loc| (loc.line, loc.column);
            let range = position(&set.loc)..=position(&removed.loc);
            let is_inside = |loc: &Loc| loc.idx == set.loc.idx && range.contains(&position(loc));
            let sets = self.namespaces[kind.index()].get(name).into_iter().flatten();
            let places: TigerHashSet<&Loc> =
                sets.chain(references.get(name).into_iter().flatten()).collect();
            let is_temporary = places.iter().all(|loc| is_inside(loc));
            if is_temporary && !found.iter().any(|(other, _, _)| other.text() == name) {
                found.push((set, removed, places.len()));
            }
        }
        found.sort_by_key(|(set, _, _)| set.loc);
        found
    }

    /// Suggest local variables instead of global ones that are only used as temporary storage. This
    /// must be done after everything else has been validated.
    pub fn report_temporary_globals(&self) {
        for (set, removed, places) in self.temporary_globals() {
            let msg = format!("global variable `{set}` is only used as temporary storage");
            let info = "a local variable would do, and other script can't interfere with it";
            untidy(ErrorKey::TemporaryGlobal)
                .msg(msg)
                .info(info)
                .loc(set)
                .loc_msg(removed, "removed here")
                .fix(Fix::UseLocalVariable { name: set.to_string(), places })
                .push();
        }
    }

    /// Return the possible types of the variable's value.
    pub fn scopes(&self, var: &VarRef) -> Scopes {
        self.value_scopes(&self.known.read().unwrap(), var)
    }

    /// Like [`Self::scopes`], but don't rely on how the variable is used.
    pub fn scopes_from_sets(&self, var: &VarRef) -> Scopes {
        self.set_scopes(&self.known.read().unwrap(), var)
    }

    /// Record that the variable's value is used as one of the types in `scopes`.
    pub fn expect(&self, var: &VarRef, token: &Token, scopes: Scopes) {
        if is_unknown(scopes) {
            return;
        }
        let place = Place { owner: var.owner, scopes, origin: token.clone() };
        self.uses.lock().unwrap().entry(var.key()).or_default().push(place);
    }

    /// Warn about variables that are used as something that they can't be.
    fn report_wrong_uses(&self, solved: &TigerHashMap<VarKey, VarInfo>) {
        let known = self.known.read().unwrap();
        for (key, info) in solved {
            for Place { owner, scopes, origin: token } in &info.uses {
                let var = VarRef { kind: key.0, name: key.1.clone(), owner: *owner };
                let actual = self.value_scopes(&known, &var);
                if actual.intersects(*scopes) {
                    continue;
                }
                let overridden = self.overrides.contains_key(key);
                let verb = if overridden { "configured" } else { "deduced" };
                let msg = format!(
                    "{}{} was {verb} to be {actual} but scope seems to be {scopes}",
                    var.kind.prefix(),
                    var.name
                );
                let example = info.sets.iter().find(|set| set.owner.intersects(*owner));
                let example = example.filter(|_| !overridden).map(|set| set.origin.token.clone());
                warn(ErrorKey::Scopes)
                    .weak()
                    .msg(msg)
                    .loc(token)
                    .opt_loc_msg(example, "set here")
                    .push();
            }
        }
    }

    /// Return the types of the values that the variable is set to.
    /// Return `Scopes::all()` if that's not known.
    fn set_scopes<S, U>(
        &self,
        known: &TigerHashMap<VarKey, VarInfo<S, U>>,
        var: &VarRef,
    ) -> Scopes {
        let key = var.key();
        if let Some(scopes) = self.overrides.get(&key) {
            return *scopes;
        }
        let Some(info) = known.get(&key).filter(|info| !info.has_unseen_sets) else {
            return Scopes::all();
        };
        info.sets
            .iter()
            .filter(|set| set.owner.intersects(var.owner))
            .map(|set| set.scopes)
            .reduce(|a, b| a | b)
            .unwrap_or(Scopes::all())
    }

    /// Like [`Self::set_scopes`], but if the types are not known then deduce them from how the
    /// variable is used.
    fn value_scopes<S, U>(
        &self,
        known: &TigerHashMap<VarKey, VarInfo<S, U>>,
        var: &VarRef,
    ) -> Scopes {
        let scopes = self.set_scopes(known, var);
        if !is_unknown(scopes) || !var.is_owner_known() {
            return scopes;
        }
        let Some(info) = known.get(&var.key()) else {
            return scopes;
        };
        let used_as = info
            .uses
            .iter()
            .filter(|u| is_owner_known(var.kind, u.owner))
            .filter(|u| u.owner.intersects(var.owner))
            .fold(scopes, |acc, u| acc & u.scopes);
        // If the uses contradict each other then they're no help.
        if used_as.is_empty() { scopes } else { used_as }
    }

    /// Combine the information that was recorded in the current validation pass, and determine the
    /// types of the values that are copied from other variables.
    fn solve(&self) -> TigerHashMap<VarKey, VarInfo> {
        let mut known: TigerHashMap<VarKey, VarInfo> = TigerHashMap::default();
        for ((kind, name), sets) in self.sets.lock().unwrap().iter() {
            let mut sets = sets.clone();
            // The same script may have been validated more than once
            sets.sort_by_key(|set| (set.origin.token.loc, set.owner.bits(), set.scopes.bits()));
            sets.dedup_by(|a, b| a.origin.token.loc == b.origin.token.loc && a == b);
            let seen: TigerHashSet<Loc> =
                sets.iter().map(|set| unlinked(set.origin.token.loc)).collect();
            let places = self.namespaces[kind.index()].get(name);
            let has_unseen_sets = places.is_some_and(|places| !places.is_subset(&seen));
            let info = VarInfo { sets, uses: Vec::new(), has_unseen_sets };
            known.insert((*kind, name.clone()), info);
        }
        for (key, uses) in self.uses.lock().unwrap().iter() {
            let mut uses = uses.clone();
            uses.sort_by_key(|u| (u.origin.loc, u.owner.bits(), u.scopes.bits()));
            uses.dedup_by(|a, b| a.origin.loc == b.origin.loc && a == b);
            known.entry(key.clone()).or_default().uses = uses;
        }

        // The copied values start out as empty, and gain types until nothing changes. That way,
        // variables that are copied to each other don't obscure the types they get from elsewhere.
        while self.update_copies(&mut known, |known, _, source| self.set_scopes(known, source)) {}
        // What is still empty never got a value from anywhere.
        self.update_copies(
            &mut known,
            |_, scopes, _| {
                if scopes.is_empty() { Scopes::all() } else { scopes }
            },
        );
        // Every value can only change from unknown to known here, so this will finish.
        while self.update_copies(&mut known, |known, scopes, source| {
            if is_unknown(scopes) { self.value_scopes(known, source) } else { scopes }
        }) {}
        known
    }

    /// Update the types of all copied values to the result of `f(known, scopes, source)`, where
    /// `scopes` is the current value and `source` is the variable that is copied.
    /// Return true iff anything changed.
    #[allow(clippy::unused_self)] // it makes the calls easier to read
    fn update_copies<F>(&self, known: &mut TigerHashMap<VarKey, VarInfo>, f: F) -> bool
    where
        F: Fn(&TigerHashMap<VarKey, VarInfo>, Scopes, &VarRef) -> Scopes,
    {
        let mut updates = Vec::new();
        for (key, info) in &*known {
            for (i, set) in info.sets.iter().enumerate() {
                if let VarValue::Copy(source) = &set.origin.value {
                    let scopes = f(known, set.scopes, source);
                    if scopes != set.scopes {
                        updates.push((key.clone(), i, scopes));
                    }
                }
            }
        }
        for (key, i, scopes) in &updates {
            if let Some(set) = known.get_mut(key).and_then(|info| info.sets.get_mut(*i)) {
                set.scopes = *scopes;
            }
        }
        !updates.is_empty()
    }

    /// Forget what was recorded in the previous validation pass, but keep what was learned from it.
    pub fn start_pass(&self) {
        self.sets.lock().unwrap().clear();
        self.uses.lock().unwrap().clear();
        self.flag_tests.lock().unwrap().clear();
        self.read_from.lock().unwrap().clear();
        self.read.lock().unwrap().clear();
        self.mentioned.lock().unwrap().clear();
        self.global_references.lock().unwrap().clear();
    }

    /// Finish a validation pass, and make what was learned available to the next one.
    /// Return true iff something new was learned.
    pub fn finish_pass(&self) -> bool {
        // Copy the names, so that they don't keep the text of the files in memory.
        let types = self
            .solve()
            .iter()
            .map(|((kind, name), info)| ((*kind, name.to_string().into()), info.types()))
            .collect();
        let mut known = self.known.write().unwrap();
        let changed = *known != types;
        *known = types;
        changed
    }

    /// Return what was learned in the latest validation pass.
    pub fn types(&self) -> VariableTypes {
        VariableTypes(self.known.read().unwrap().clone())
    }

    /// Use what was learned from an earlier version of the mod in the first validation pass.
    pub fn set_types(&self, types: VariableTypes) {
        *self.known.write().unwrap() = types.0;
    }

    /// Return the recorded reads from scope types that the variable is never set on, each with the
    /// scope types that it is set on and an example of a place where it's set.
    fn misplaced_reads(
        &self,
        known: &TigerHashMap<VarKey, VarInfo>,
    ) -> Vec<(VarKind, Token, Scopes, Scopes, Token)> {
        let mut found = Vec::new();
        for (kind, name, from) in self.read_from.lock().unwrap().iter() {
            if let Some(info) = known.get(&(*kind, name.text().clone()))
                && !info.has_unseen_sets
                // The sets are sorted by loc
                && let Some(example) = info.sets.first()
            {
                let owners = info.sets.iter().fold(Scopes::empty(), |acc, set| acc | set.owner);
                if !owners.intersects(*from) {
                    found.push((*kind, name.clone(), *from, owners, example.origin.token.clone()));
                }
            }
        }
        // The same script may have been validated more than once
        found.sort_by_key(|(_, name, from, _, _)| (name.loc, from.bits()));
        found.dedup_by_key(|(_, name, from, _, _)| (name.loc, from.bits()));
        found
    }

    /// Find variables that are set to different scope types on the same type of owner, or whose type
    /// is not known but which are used as different scope types.
    fn conflicts(&self, known: &TigerHashMap<VarKey, VarInfo>) -> Vec<Conflict> {
        let mut found = Vec::new();
        for (key, info) in known {
            let (kind, name) = (key.0, &key.1);
            if self.overrides.contains_key(key) {
                continue;
            }
            let sets: Vec<_> =
                info.sets.iter().map(|set| (&set.origin.token, set.owner, set.scopes)).collect();
            let uses: Vec<_> = info
                .uses
                .iter()
                // If the type is known then `report_wrong_uses` checks the use.
                .filter(|u| {
                    let var = VarRef::new(kind, name.clone(), u.owner);
                    is_unknown(self.set_scopes(known, &var))
                })
                .map(|u| (&u.origin, u.owner, u.scopes))
                .collect();
            for (is_set, places) in [(true, sets), (false, uses)] {
                let places: Vec<_> = places
                    .into_iter()
                    .filter(|&(_, owner, scopes)| {
                        is_owner_known(kind, owner) && !is_unknown(scopes)
                    })
                    .collect();
                for (i, &(token, owner, scopes)) in places.iter().enumerate() {
                    // Compare to the first place that disagrees
                    if let Some(&(other_token, other_owner, other_scopes)) =
                        places.iter().take(i).find(|(_, other_owner, other_scopes)| {
                            other_owner.intersects(owner) && !other_scopes.intersects(scopes)
                        })
                    {
                        found.push(Conflict {
                            var: VarRef { kind, name: name.clone(), owner: owner & other_owner },
                            is_set,
                            token: token.clone(),
                            scopes,
                            other_token: other_token.clone(),
                            other_scopes,
                        });
                    }
                }
            }
        }
        found
    }

    /// Add the flags that `var` can have as its value to `found`. Return false if there may be others.
    /// `seen` has the variables that were already looked at.
    fn collect_flags(
        known: &TigerHashMap<VarKey, VarInfo>,
        var: &VarRef,
        seen: &mut Vec<VarRef>,
        found: &mut BTreeSet<Text>,
    ) -> bool {
        if seen.contains(var) {
            return true;
        }
        seen.push(var.clone());
        let Some(info) = known.get(&var.key()).filter(|info| !info.has_unseen_sets) else {
            return false;
        };
        let mut sets = info.sets.iter().filter(|set| set.owner.intersects(var.owner)).peekable();
        sets.peek().is_some()
            && sets.all(|set| match &set.origin.value {
                VarValue::Known(scopes) => !scopes.intersects(Scopes::Flag),
                VarValue::Flag(flag) => {
                    found.insert(flag.clone());
                    true
                }
                VarValue::Copy(source) => Self::collect_flags(known, source, seen, found),
            })
    }

    /// Return the recorded tests for flags that the variable never has, each with the flags that it
    /// can have. Variables that never have any flag are left to the checks of their type.
    ///
    /// A scripted effect or trigger that takes the flag as a macro parameter may be called for every
    /// flag in some list, whether it's in use or not. So if the same test is for an existing flag in
    /// another call, then only the flags that look misspelled are returned.
    fn impossible_flags(
        &self,
        known: &TigerHashMap<VarKey, VarInfo>,
    ) -> Vec<(VarRef, Token, BTreeSet<Text>)> {
        let mut impossible = Vec::new();
        // Tests in macros that are for an existing flag in at least one of the calls
        let mut generic = TigerHashSet::default();
        for (var, target) in self.flag_tests.lock().unwrap().iter() {
            let Some(flag) = literal_flag(target) else { continue };
            let mut flags = BTreeSet::new();
            if !Self::collect_flags(known, var, &mut Vec::new(), &mut flags) || flags.is_empty() {
                continue;
            }
            if !flags.contains(&flag) {
                impossible.push((var.clone(), target.clone(), flags));
            } else if target.loc.link_idx.is_some() {
                generic.insert((var.key(), unlinked(target.loc)));
            }
        }
        impossible.retain(|(var, target, flags)| {
            !generic.contains(&(var.key(), unlinked(target.loc)))
                || literal_flag(target).is_some_and(|flag| similar_flag(&flag, flags).is_some())
        });
        // The same script may have been validated more than once
        impossible.sort_by_key(|(var, target, _)| (target.loc, var.owner.bits()));
        impossible.dedup_by_key(|(_, target, _)| target.loc);
        impossible
    }

    /// Warn about tests for flags that the variable never has. They are always false, and the game
    /// does not log anything about them.
    fn report_impossible_flags(&self, known: &TigerHashMap<VarKey, VarInfo>) {
        const MAX_EXAMPLES: usize = 8;
        for (var, target, flags) in self.impossible_flags(known) {
            let VarRef { kind, name, .. } = &var;
            let is_list = matches!(kind, VarKind::List | VarKind::GlobalList);
            let msg = if is_list {
                format!("`{target}` is never added to {kind} `{name}`")
            } else {
                format!("{kind} `{name}` is never set to `{target}`")
            };
            let similar = literal_flag(&target).and_then(|flag| {
                let similar = similar_flag(&flag, &flags)?;
                Some((similar, similar.eq_ignore_ascii_case(&flag)))
            });
            let fix = similar.map(|(flag, _)| Fix::replace(&target, format!("flag:{flag}")));
            let info = if let Some((similar, is_same)) = similar {
                let reason = if is_same { "flags are case-sensitive, " } else { "" };
                format!("{reason}did you mean `flag:{similar}`?")
            } else {
                let mut names: Vec<&str> =
                    flags.iter().take(MAX_EXAMPLES).map(Text::as_str).collect();
                let others = format!("{} others", flags.len() - names.len());
                if flags.len() > MAX_EXAMPLES {
                    names.push(&others);
                }
                format!("its flags are {}", stringify_list(&names))
            };
            warn(ErrorKey::UnknownFlag).msg(msg).info(info).loc(target).opt_fix(fix).push();
        }
    }

    /// Warn about variables that are read from a scope type that they are never set on, and about
    /// variables that have values of different scope types.
    /// This must be done after everything else has been validated.
    pub fn report_problems(&self) {
        let known = self.solve();
        self.report_wrong_uses(&known);
        self.report_impossible_flags(&known);
        for (kind, name, from, owners, example) in self.misplaced_reads(&known) {
            let msg = format!("{kind} `{name}` is never set on {from}");
            let info = format!("it is only set on {owners}");
            warn(ErrorKey::UnknownVariable)
                .msg(msg)
                .info(info)
                .loc(name)
                .loc_msg(example, "set here")
                .push();
        }
        for conflict in self.conflicts(&known) {
            let Conflict { var, is_set, token, scopes, other_token, other_scopes } = conflict;
            let VarRef { kind, name, owner } = var;
            let verb = if is_set { "set to" } else { "used as" };
            let on = if kind.is_global() { String::new() } else { format!(" on {owner}") };
            let msg = format!("{kind} `{name}`{on} is {verb} different scope types");
            let info = format!("it is {verb} {scopes} here, but {other_scopes} elsewhere");
            let builder =
                if is_set { warn(ErrorKey::Variables) } else { warn(ErrorKey::Variables).weak() };
            let other_msg = format!("{verb} {other_scopes} here");
            builder.msg(msg).info(info).loc(token).loc_msg(other_token, other_msg).push();
        }
    }

    /// If the name exists in one of the other namespaces, the cause is probably a mixup.
    fn suggest(&self, kind: VarKind, name: &str) -> Option<String> {
        VarKind::ALL
            .iter()
            .find(|&&other| other != kind && self.exists(other, name))
            .map(|other| format!("there is a {other} with that name"))
    }
}

/// The blocks of scripted effects, by name.
pub type MacroEffects<'a> = TigerHashMap<&'a str, &'a Block>;

/// What was found in some blocks of script.
#[derive(Debug, Default)]
struct Found {
    /// The names of variables that are set.
    names: Vec<(VarKind, Token)>,
    /// Calls to scripted effects that take macro parameters, with the arguments.
    calls: Vec<(Token, Vec<(Text, Token)>)>,
    /// See [`Variables::removed_globals`]
    removed_globals: Vec<(Token, Token)>,
}

impl Found {
    fn merge(mut self, mut other: Self) -> Self {
        self.names.append(&mut other.names);
        self.calls.append(&mut other.calls);
        self.removed_globals.append(&mut other.removed_globals);
        self
    }
}

/// Looks for effects that set a variable.
#[derive(Debug)]
struct Scanner<'a> {
    /// Effect names to look for, mapped to the namespace they create a variable in and the way
    /// to find the variable's name.
    creators: TigerHashMap<&'static str, (VarKind, Extract)>,
    /// Scripted effects that take macro parameters, with their parameter names.
    /// Variable names built from parameters can only be known at the call sites, so calls to
    /// these are expanded and scanned too.
    macro_effects: TigerHashMap<&'a str, (&'a Block, Vec<Text>)>,
}

impl<'a> Scanner<'a> {
    fn new(effects: &MacroEffects<'a>) -> Self {
        Self {
            creators: CREATORS.iter().map(|&(effect, kind, ex)| (effect, (kind, ex))).collect(),
            macro_effects: effects
                .iter()
                .map(|(&name, &block)| (name, (block, block.macro_parms())))
                .filter(|(_, (_, parms))| !parms.is_empty())
                .collect(),
        }
    }

    /// Call `scan` for all items in parallel, and combine what it found.
    fn scan_all<T: Sync, F: Fn(&T, &mut Found) + Sync>(items: &[T], scan: F) -> Found {
        let add = |mut found, item| {
            scan(item, &mut found);
            found
        };
        items.par_iter().fold(Found::default, add).reduce(Found::default, Found::merge)
    }

    /// Recursively scan a block.
    fn scan(&self, block: &Block, found: &mut Found) {
        for Field(key, cmp, bv) in block.iter_fields() {
            if let Some(&(kind, extract)) = self.creators.get(key.as_str()) {
                if matches!(cmp, Comparator::Equals(Single))
                    && let Some(name) = extract.extract(bv)
                {
                    found.names.push((kind, name.clone()));
                }
            } else if let Some(block) = bv.get_block() {
                if let Some((_, parms)) = self.macro_effects.get(key.as_str()) {
                    // Collect the arguments the same way the effect validator does.
                    let args: Option<Vec<_>> = parms
                        .iter()
                        .map(|parm| {
                            block.get_field_value(parm).map(|arg| (parm.clone(), arg.clone()))
                        })
                        .collect();
                    if let Some(args) = args {
                        found.calls.push((key.clone(), args));
                    }
                }
                // Scope openers can use `?=` as well as `=`, so don't check the comparator here.
                self.scan(block, found);
            }
        }
    }
}

/// Look for global variables that are set in `block` or a block around it, and removed later on.
/// `set` has the names that were set so far in the surrounding blocks.
fn find_removed_globals(block: &Block, set: &mut Vec<Token>, found: &mut Vec<(Token, Token)>) {
    let outer = set.len();
    for Field(key, _, bv) in block.iter_fields() {
        if key.lowercase_is("set_global_variable") {
            set.extend(Extract::AssignOrField("name").extract(bv).cloned());
        } else if key.lowercase_is("remove_global_variable") {
            if let Some(name) = bv.get_value()
                && let Some(first) = set.iter().find(|first| *first == name)
            {
                found.push((first.clone(), name.clone()));
            }
        } else if let Some(block) = bv.get_block() {
            find_removed_globals(block, set, found);
        }
    }
    set.truncate(outer);
}

/// Do these scope types say nothing about what a value could be?
fn is_unknown(scopes: Scopes) -> bool {
    scopes.contains(Scopes::all_but_none())
}
/// The same place in the script, regardless of which macro call it was expanded from.
fn unlinked(mut loc: Loc) -> Loc {
    loc.link_idx = None;
    loc
}

/// Return the one of `flags` that `flag` is probably a misspelling of, if any.
fn similar_flag<'a>(flag: &str, flags: &'a BTreeSet<Text>) -> Option<&'a Text> {
    // Short names are often similar to each other without being misspelled
    let max_distance = match flag.len() {
        0..=3 => 0,
        4..=7 => 1,
        _ => 2,
    };
    let flag = flag.to_ascii_lowercase();
    flags
        .iter()
        .map(|other| (edit_distance(&flag, &other.to_ascii_lowercase()), other))
        .filter(|(distance, _)| *distance <= max_distance)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, other)| other)
}

/// Return the number of characters that have to be added, removed or replaced to turn `a` into `b`.
fn edit_distance(a: &str, b: &str) -> usize {
    // The distances from the part of `a` that was handled so far to every prefix of `b`
    let mut row: Vec<usize> = (0..=b.chars().count()).collect();
    for a_char in a.chars() {
        let mut diagonal = row.first().copied().unwrap_or_default();
        let mut left = diagonal + 1;
        if let Some(first) = row.first_mut() {
            *first = left;
        }
        for (cell, b_char) in row.iter_mut().skip(1).zip(b.chars()) {
            let replaced = diagonal + usize::from(a_char != b_char);
            diagonal = *cell;
            left = replaced.min(diagonal + 1).min(left + 1);
            *cell = left;
        }
    }
    row.last().copied().unwrap_or_default()
}

#[derive(Debug, Clone, Copy)]
enum Extract {
    Field(&'static str),
    AssignOrField(&'static str),
}

impl Extract {
    pub fn extract(self, bv: &BV) -> Option<&Token> {
        match (self, bv) {
            (Self::AssignOrField(_), BV::Value(name)) => Some(name),
            (Self::Field(field) | Self::AssignOrField(field), BV::Block(block)) => {
                // The game accepts `Name = ` too, so look up the field case-insensitively.
                // The last one wins, as with other fields.
                block
                    .iter_fields()
                    .filter(|Field(key, _, _)| key.lowercase_is(field))
                    .filter_map(|Field(_, _, bv)| bv.get_value())
                    .last()
            }
            (Self::Field(_), BV::Value(_)) => None,
        }
    }
}

/// The effects that create variables.
/// `change_variable` and `change_global_variable` are not among them: they do nothing to a
/// variable that wasn't set before.
const CREATORS: &[(&str, VarKind, Extract)] = &[
    ("set_variable", VarKind::Variable, Extract::AssignOrField("name")),
    ("set_global_variable", VarKind::GlobalVariable, Extract::AssignOrField("name")),
    ("add_to_variable_list", VarKind::List, Extract::Field("name")),
    ("add_to_global_variable_list", VarKind::GlobalList, Extract::Field("name")),
    ("add_to_variable_map", VarKind::Map, Extract::Field("name")),
    ("add_to_global_variable_map", VarKind::GlobalMap, Extract::Field("name")),
];

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::fileset::FileKind;

    /// Scan a script snippet the way `Everything` does. Every top-level item is a scripted effect.
    fn scanned(src: &'static str) -> Variables {
        let block = crate::parse::pdxfile::parse_pdx_internal(src, "test");
        let mut v = Variables::new();
        let effects: MacroEffects = block
            .iter_fields()
            .map(|Field(key, _, bv)| (key.as_str(), bv.get_block().unwrap()))
            .collect();
        let blocks: Vec<&Block> = effects.values().copied().collect();
        v.scan(&blocks, &effects, &PdxfileMemory::default());
        v
    }

    #[test]
    fn scans_inside_conditional_scope_openers() {
        let v = scanned("event = { c:USA ?= { set_variable = foo } }");
        assert!(v.exists(VarKind::Variable, "foo"));
    }

    #[test]
    fn name_field_is_case_insensitive() {
        let v = scanned("event = { set_variable = { Name = foo value = 1 } }");
        assert!(v.exists(VarKind::Variable, "foo"));
    }

    #[test]
    fn change_variable_does_not_create() {
        let v = scanned("event = { change_variable = { name = foo add = 1 } }");
        assert!(!v.exists(VarKind::Variable, "foo"));
    }

    #[test]
    fn variable_that_is_never_read_is_unused() {
        let v = scanned("event = { set_variable = a set_variable = b set_variable = c }");
        v.mark_read(VarKind::Variable, &token("a"));
        v.mark_read(VarKind::GlobalVariable, &token("b"));
        v.mark_mentioned(&token("c"));
        let unused: Vec<_> = v.unused().iter().map(|(_, name, _)| name.to_string()).collect();
        assert_eq!(unused, ["b"]);
    }

    #[test]
    fn names_from_one_macro_line_are_unused_together() {
        let src = "m = { set_variable = { name = foo_$X$ value = 1 } }\n\
                   event = { m = { X = a } m = { X = b } }";
        let v = scanned(src);
        assert_eq!(v.unused().len(), 1);
        v.mark_read(VarKind::Variable, &token("foo_b"));
        assert_eq!(v.unused().len(), 0);
    }

    #[test]
    fn names_from_nested_macro_calls() {
        let v = scanned(
            "inner = { set_variable = { name = foo_$X$ value = 1 } }\n\
             outer = { inner = { X = $Y$ } }\n\
             event = { outer = { Y = bar } }",
        );
        assert!(v.exists(VarKind::Variable, "foo_bar"));
    }

    /// Return a scanned script in which the first and the last mention of `a` are recorded as uses.
    fn with_global(src: &'static str) -> Variables {
        let v = scanned(src);
        v.mark_read(VarKind::GlobalVariable, &token("a"));
        for (_, removed) in &v.removed_globals {
            v.record_reference(VarKind::GlobalVariable, removed);
        }
        v
    }

    #[test]
    fn global_can_be_temporary() {
        let v = with_global(
            "e = { set_global_variable = { name = a value = 1 } if = { remove_global_variable = a } }",
        );
        assert_eq!(v.temporary_globals().len(), 1);
        // It's also used in another file
        v.record_reference(VarKind::GlobalVariable, &token("a"));
        assert_eq!(v.temporary_globals().len(), 0);
    }

    #[test]
    fn global_that_outlasts_block_is_not_temporary() {
        let v = with_global("e = { if = { set_global_variable = a } remove_global_variable = a }");
        assert_eq!(v.temporary_globals().len(), 0);
        let v = with_global(
            "e = { set_global_variable = a remove_global_variable = a } f = { set_global_variable = a }",
        );
        assert_eq!(v.temporary_globals().len(), 0);
    }

    #[test]
    fn from_key_ignores_word_order() {
        assert_eq!(VarKind::from_key("remove_list_global_variable"), Some(VarKind::GlobalList));
    }

    fn foo_token() -> Token {
        token("foo")
    }

    /// Every token is on a new line, so that they all have different locs.
    fn token(name: &str) -> Token {
        static LINE: AtomicU32 = AtomicU32::new(1);
        let mut loc = Loc::for_file(Path::new("r"), FileKind::Mod, Path::new("r"));
        loc.line = LINE.fetch_add(1, Ordering::Relaxed);
        Token::new(name, loc)
    }

    fn var(name: &'static str, owner: Scopes) -> VarRef {
        VarRef::new(VarKind::Variable, name.into(), owner)
    }

    /// Register a new place that sets the variable, and pretend that validation found it.
    fn set(v: &mut Variables, var: &VarRef, value: VarValue) {
        let name = token(&var.name);
        v.register(var.kind, &name);
        v.record_set(var, &name, value);
    }

    #[test]
    fn read_from_other_scope_type_is_misplaced() {
        let mut v = Variables::new();
        set(&mut v, &var("foo", Scopes::Character), VarValue::Known(Scopes::Value));
        v.record_read(VarKind::Variable, &foo_token(), Scopes::Character | Scopes::State);
        assert_eq!(v.misplaced_reads(&v.solve()).len(), 0);
        v.record_read(VarKind::Variable, &foo_token(), Scopes::Country);
        assert_eq!(v.misplaced_reads(&v.solve()).len(), 1);
    }

    #[test]
    fn unvalidated_set_could_be_on_any_scope_type() {
        let mut v = Variables::new();
        set(&mut v, &var("foo", Scopes::Character), VarValue::Known(Scopes::Value));
        v.register(VarKind::Variable, &foo_token());
        v.record_read(VarKind::Variable, &foo_token(), Scopes::Country);
        assert_eq!(v.misplaced_reads(&v.solve()).len(), 0);
    }

    #[test]
    fn type_is_inferred_through_copies() {
        let mut v = Variables::new();
        let [a, b, c] = ["a", "b", "c"].map(|name| var(name, Scopes::Country));
        set(&mut v, &c, VarValue::Copy(b.clone()));
        set(&mut v, &b, VarValue::Copy(a.clone()));
        // A cycle doesn't add any types
        set(&mut v, &a, VarValue::Copy(c.clone()));
        set(&mut v, &a, VarValue::Known(Scopes::State));
        assert!(v.finish_pass());
        assert_eq!(v.scopes(&c), Scopes::State);
    }

    #[test]
    fn repeated_pass_learns_nothing_new() {
        let mut v = Variables::new();
        let foo = var("foo", Scopes::Country);
        let name = token("foo");
        v.register(foo.kind, &name);
        v.record_set(&foo, &name, VarValue::Known(Scopes::State));
        assert!(v.finish_pass());

        // The same place, but also seen through a macro call
        let link = crate::macros::MACRO_MAP.get_or_insert_loc(token("call").loc);
        v.start_pass();
        v.record_set(&foo, &name, VarValue::Known(Scopes::State));
        v.record_set(&foo, &name.clone().linked(Some(link)), VarValue::Known(Scopes::State));
        assert!(!v.finish_pass());

        v.start_pass();
        v.record_set(&foo, &name, VarValue::Known(Scopes::Character));
        assert!(v.finish_pass());
    }

    #[test]
    fn copies_without_origin_are_unknown() {
        let mut v = Variables::new();
        let [a, b] = ["a", "b"].map(|name| var(name, Scopes::Country));
        set(&mut v, &a, VarValue::Copy(b.clone()));
        set(&mut v, &b, VarValue::Copy(a.clone()));
        v.finish_pass();
        assert_eq!(v.scopes(&a), Scopes::all());
    }

    #[test]
    fn scope_types_have_separate_namespaces() {
        let mut v = Variables::new();
        let on_country = var("foo", Scopes::Country);
        let on_state = var("foo", Scopes::State);
        set(&mut v, &on_country, VarValue::Known(Scopes::Character));
        set(&mut v, &on_state, VarValue::Known(Scopes::Value));
        assert!(v.conflicts(&v.solve()).is_empty());
        v.finish_pass();
        assert_eq!(v.scopes(&on_country), Scopes::Character);
        assert_eq!(v.scopes(&on_state), Scopes::Value);
    }

    fn flag(name: &'static str) -> VarValue {
        VarValue::Flag(name.into())
    }

    /// Is `target` one that `var` can't be equal to?
    fn is_impossible(v: &Variables, var: &VarRef, target: &str) -> bool {
        v.flag_tests.lock().unwrap().clear();
        v.record_test(var, &token(target));
        !v.impossible_flags(&v.solve()).is_empty()
    }

    #[test]
    fn test_for_flag_that_is_never_set() {
        let mut v = Variables::new();
        let foo = var("foo", Scopes::Country);
        set(&mut v, &foo, flag("a"));
        set(&mut v, &foo, VarValue::Known(Scopes::Value));
        assert!(!is_impossible(&v, &foo, "flag:a"));
        assert!(is_impossible(&v, &foo, "flag:b"));
        assert!(is_impossible(&v, &foo, "flag:A"));
        assert!(!is_impossible(&v, &foo, "scope:b"));
        // It's a flag, but it's not known which one
        set(&mut v, &foo, VarValue::Known(Scopes::Flag));
        assert!(!is_impossible(&v, &foo, "flag:b"));
    }

    #[test]
    fn flags_depend_on_owner() {
        let mut v = Variables::new();
        let [on_country, on_state] = [Scopes::Country, Scopes::State].map(|s| var("foo", s));
        set(&mut v, &on_country, flag("a"));
        set(&mut v, &on_state, flag("b"));
        assert!(is_impossible(&v, &on_country, "flag:b"));
        assert!(!is_impossible(&v, &var("foo", Scopes::all()), "flag:b"));
        // There is a place that sets it, but validation did not reach that
        v.register(VarKind::Variable, &foo_token());
        assert!(!is_impossible(&v, &on_country, "flag:b"));
    }

    #[test]
    fn macro_can_be_called_for_unused_flags() {
        let mut v = Variables::new();
        let foo = var("foo", Scopes::Country);
        set(&mut v, &foo, flag("support"));
        let place = token("flag:$F$").loc;
        let test = |v: &Variables, target: &str| {
            let link = crate::macros::MACRO_MAP.get_or_insert_loc(token("call").loc);
            v.record_test(&foo, &Token::new(target, place).linked(Some(link)));
            v.impossible_flags(&v.solve()).len()
        };
        assert_eq!(test(&v, "flag:unused"), 1);
        assert_eq!(test(&v, "flag:support"), 0);
        assert_eq!(test(&v, "flag:suport"), 1);
    }

    #[test]
    fn similar_flags() {
        let flags = BTreeSet::from(["support".into(), "oppose".into(), "a".into()]);
        let similar = |flag| similar_flag(flag, &flags).map(Text::as_str);
        assert_eq!(similar("Oppose"), Some("oppose"));
        assert_eq!(similar("suport"), Some("support"));
        assert_eq!(similar("neutral"), None);
        assert_eq!(similar("b"), None);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(edit_distance("", "abc"), 3);
    }
    #[test]
    fn flags_are_followed_through_copies() {
        let mut v = Variables::new();
        let [a, b] = ["a", "b"].map(|name| var(name, Scopes::Country));
        set(&mut v, &a, VarValue::Copy(b.clone()));
        set(&mut v, &b, VarValue::Copy(a.clone()));
        set(&mut v, &b, flag("x"));
        assert!(!is_impossible(&v, &a, "flag:x"));
        assert!(is_impossible(&v, &a, "flag:y"));
        set(&mut v, &b, VarValue::Copy(var("unknown", Scopes::Country)));
        assert!(!is_impossible(&v, &a, "flag:y"));
    }

    #[test]
    fn different_types_in_same_namespace_conflict() {
        let mut v = Variables::new();
        let foo = var("foo", Scopes::Country);
        set(&mut v, &foo, VarValue::Known(Scopes::Character));
        set(&mut v, &foo, VarValue::Known(Scopes::Value));
        assert_eq!(v.conflicts(&v.solve()).len(), 1);
    }
}
