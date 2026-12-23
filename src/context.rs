//! [`ScopeContext`] tracks our knowledge of the scope types used in script and validates its consistency.

use std::borrow::Cow;
use std::thread::panicking;

use crate::block::BV;
use crate::everything::Everything;
use crate::helpers::{ActionOrEvent, TigerHashMap, TigerHashSet, stringify_choices};
use crate::macros::{MACRO_MAP, MacroMapIndex};
use crate::report::{ErrorKey, ReportBuilderFull, err, untidy, warn};
use crate::scopes::Scopes;
use crate::token::{Loc, Token};
use crate::variables::{VarKind, VarRef};

/// When reporting an unknown scope, list alternative scope names if there are not more than this.
const MAX_SCOPE_NAME_LIST: usize = 6;

/// Maps the names of named scopes to indices into the `ScopeContext::named` vector.
type ScopeNames = TigerHashMap<&'static str, (usize, Temporary)>;

/// The `ScopeContext` represents what we know about the scopes leading to the `Block`
/// currently being validated.
#[derive(Clone, Debug)]
pub struct ScopeContext {
    /// `scope_stack` contains all known previous scopes, with `this` at the end. The oldest scope
    /// is at index 0. INVARIANT: it is never empty, because there is always `this`.
    ///
    /// Normally, `this` starts as a `ScopeEntry::Rootref`, but there are cases where the
    /// relationship to root is not known.
    scope_stack: Vec<ScopeEntry>,

    /// root is always a `ScopeEntry::Scope`
    root: ScopeEntry,

    /// Names of named scopes; the values are indices into the `named` vector.
    scope_names: ScopeNames,
    /// Names of named lists; the values are indices into the `named` vector.
    scope_list_names: TigerHashMap<&'static str, (usize, Temporary)>,
    /// Names of local variables; the values are indices into the `named` vector.
    local_names: TigerHashMap<&'static str, usize>,
    /// Names of local variable lists; the values are indices into the `named` vector.
    local_list_names: TigerHashMap<&'static str, usize>,

    /// Named scope values are `ScopeEntry::Scope` or `ScopeEntry::Named` or `ScopeEntry::Rootref`.
    /// Invariant: there are no cycles in the array via `ScopeEntry::Named` entries.
    /// Invariant: entries are only added, never removed or rearranged.
    /// This is because the indices are used by `ScopeEntry::Named` values throughout this `ScopeContext`.
    named: Vec<ScopeEntry>,

    /// Same indices as `named`, is a token iff the named scope is expected to be set on entry to the current scope context.
    /// Invariant: `named` and `is_input` are the same length.
    is_input: Vec<Option<Token>>,

    /// Where the script saved a named scope, set a local variable, or added to a local variable list,
    /// by index into `named`. Entries that were supplied by the game engine or by the caller, or that
    /// are only known because the script checked them, are not here.
    saved_at: TigerHashMap<usize, Token>,

    /// The sets of mutually exclusive branches that are being validated, with the innermost one last.
    branch_points: Vec<BranchPoint>,

    /// How many iterators or `while` loops are we inside of, in this scope context?
    loop_depth: usize,

    /// Named scopes for which the script checked that they do not exist.
    checked_absent: TigerHashSet<&'static str>,

    /// Input scopes that are also saved by this scope context, but in a different branch than the one
    /// that needs them. If the script runs in a loop, an earlier iteration may have saved them.
    sibling_inputs: TigerHashSet<&'static str>,

    /// Is this scope level a level in progress? `is_builder` is used when evaluating scope chains
    /// like `root.liege.primary_title`. It affects the handling of `prev`, because the builder
    /// scope is not a real scope level yet.
    is_builder: bool,

    /// Was this `ScopeContext` created as an unrooted context? Unrooted means we do not know
    /// whether `this` and `root` are the same at the start.
    is_unrooted: bool,

    /// How many dummy `prev` levels were added to this scope context?
    /// They affect how the scope context is cleaned up.
    /// Usually 0 or 1.
    prev_levels: usize,

    /// Is this scope context one where all the named scopes are (or should be) known in advance?
    /// If `strict_scopes` is false, then the `ScopeContext` will assume any name might be a valid
    /// scope name that we just don't know about yet.
    strict_scopes: bool,

    /// Is this the scope context of the body of a scripted trigger, scripted effect, or named
    /// script value? Those are expected to depend only on their calling scope and saved scopes,
    /// so using `root` in them is reported as untidy.
    scripted_body: bool,
    /// If the scripted body is a macro expansion, this is the link index of its call site.
    /// Tokens in the body text are linked to it; tokens substituted from macro arguments are not,
    /// because they come from the caller, so a `root` passed in as an argument isn't reported.
    scripted_body_call: Option<MacroMapIndex>,

    /// A special flag for scope contexts that are known to be wrong. It's used for the
    /// `scope_override` config file feature. If `no_warn` is set then this `ScopeContext` will not
    /// emit any reports.
    no_warn: bool,

    /// A token indicating where this context was created and its named scopes were initialized.
    source: Token,

    /// A history of the actions and events that were triggered on the way from `source` to the
    /// current context.
    traceback: Vec<ActionOrEvent>,
}

/// A point where the script chooses at most one out of several branches, such as an `if`/`else` sequence.
#[derive(Clone, Debug)]
struct BranchPoint {
    /// The named scopes that are known when entering the next branch.
    base: ScopeNames,
    /// The named scopes that were known at the end of each branch that has been validated.
    finished: Vec<ScopeNames>,
    /// Can the branches be executed more than once?
    in_loop: bool,
}

#[derive(Clone, Debug, Default)]
/// `ScopeEntry` is a description of what we know of a scope's type and its connection to other
/// scopes.
///
/// It is used both to look up a scope's type, and to propagate knowledge about that type backward
/// to the scope's source. For example if `this` is a Rootref, and we find out that `this` is a
/// `Character`, then `root` must be a `Character` too.
enum ScopeEntry {
    /// Backref is for when the current scope is made with `prev` or `this`.
    /// It counts as a scope in the chain, for purposes of `prev` and such, but any updates
    /// to it (such as narrowing of scope types) need to be propagated back to the
    /// real origin of that scope.
    ///
    /// The backref number is a relative count into `scope_stack`, counting backwards from the
    /// entry in question.
    /// It may go past the edge of `scope_stack`, if the script being analyzed uses `prev` farther
    /// than we know about
    ///
    /// INVARIANT: The `usize` must not be zero.
    Backref(usize),

    /// A Rootref is for when the current scope is made with `root`. Most of the time,
    /// we also start with `this` being a Rootref.
    #[default]
    Rootref,

    /// `Reason` why we think the `Scopes` value is what it is.
    /// It's usually the token that was the cause of the latest narrowing.
    Scope(Scopes, Reason),

    /// The scope takes its value from a named scope. The `usize` is an index into the `ScopeContext::named` vector.
    Named(usize),

    /// The scope takes its value from a variable or from an entry in a variable list
    Variable(VarRef, Reason),
}

/// This enum records the reason why we think a certain scope has the type it does.
/// It is used for error reporting.
///
/// TODO: make a `ReasonRef` that contains an `&Token`, and a `Borrow` impl for it.
/// This will avoid some cloning.
#[derive(Clone, Debug)]
pub enum Reason {
    /// The reason can be explained by pointing at some token
    Token(Token),
    /// The scope was supplied by the game engine. The `Token` points at a key explaining this, for
    /// example the key of an `Item` or the field key of a trigger or effect in an item.
    Builtin(Token),
    /// The vic3 engine evaluates `multiplier` in `add_modifier` in root scope, which is probably a
    /// bug. Explain it to the user when it comes up. The `Token` points at the `multiplier` key.
    MultiplierBug(Token),
    /// The scope type was taken from info about a variable or variable list in the given namespace.
    VariableReference(Token, &'static str),
}

/// Information about a temporarily suspended scope-building operation.
/// This is used in constructs like `squared_distance(prev.capital_province)`,
/// where the builder scope opened by `squared_distance` needs to be preserved
/// while `prev.capital_province` is evaluated in the original scope.
#[repr(transparent)]
pub struct StashedBuilder {
    this: ScopeEntry,
}

/// The essential characteristics of a `ScopeContext` for the purpose of deciding whether an event
/// has already been evaluated with a similar-enough `ScopeContext`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Signature {
    root: Scopes,
    // these are all sorted
    scope_names: Vec<(&'static str, Scopes)>,
    scope_list_names: Vec<(&'static str, Scopes)>,
    local_names: Vec<(&'static str, Scopes)>,
    local_list_names: Vec<(&'static str, Scopes)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Temporary {
    No,
    Yes,
    Wiped,
}

/// Backref index to pass to refer to the `this` scope.
const THIS: usize = 1;
/// Backref index to pass to refer to the `prev` scope.
const PREV: usize = 2;

impl Reason {
    pub fn token(&self) -> &Token {
        match self {
            Reason::Token(t)
            | Reason::Builtin(t)
            | Reason::MultiplierBug(t)
            | Reason::VariableReference(t, _) => t,
        }
    }

    // TODO: change this to Display ?
    pub fn msg(&self) -> Cow<'_, str> {
        match self {
            Reason::Token(t) => Cow::Owned(format!("deduced from `{t}` here")),
            Reason::Builtin(_) => Cow::Borrowed("supplied by the game engine"),
            Reason::MultiplierBug(_) => {
                Cow::Borrowed("evaluated in root scope for `multiplier` (as of 1.9.8")
            }
            Reason::VariableReference(t, namespace) => {
                Cow::Owned(format!("based on {namespace}{t}"))
            }
        }
    }
}

impl ScopeContext {
    /// Make a new `ScopeContext`, with `this` and `root` the same, and `root` of the given scope
    /// types. `token` is used when reporting errors about the use of `root`.
    pub fn new<T: Into<Token>>(root: Scopes, token: T) -> Self {
        let token = token.into();
        ScopeContext {
            scope_stack: vec![ScopeEntry::Rootref],
            root: ScopeEntry::Scope(root, Reason::Builtin(token.clone())),
            scope_names: TigerHashMap::default(),
            scope_list_names: TigerHashMap::default(),
            local_names: TigerHashMap::default(),
            local_list_names: TigerHashMap::default(),
            named: Vec::new(),
            is_input: Vec::new(),
            saved_at: TigerHashMap::default(),
            branch_points: Vec::new(),
            loop_depth: 0,
            checked_absent: TigerHashSet::default(),
            sibling_inputs: TigerHashSet::default(),
            is_builder: false,
            is_unrooted: false,
            prev_levels: 0,
            strict_scopes: true,
            scripted_body: false,
            scripted_body_call: None,
            no_warn: false,
            source: token,
            traceback: Vec::new(),
        }
    }

    /// Make a new `ScopeContext`, with `this` and `root` unconnected, and `this` of the given scope
    /// types. `token` is used when reporting errors about the use of `this`, `root`, or `prev`.
    ///
    /// This function is useful for the scope contexts created for scripted effects, scripted
    /// triggers, and script values. In those, it's not known what the caller's `root` is.
    pub fn new_unrooted<T: Into<Token>>(this: Scopes, token: T) -> Self {
        let token = token.into();
        ScopeContext {
            scope_stack: vec![ScopeEntry::Scope(this, Reason::Token(token.clone()))],
            root: ScopeEntry::Scope(Scopes::all(), Reason::Token(token.clone())),
            scope_names: TigerHashMap::default(),
            scope_list_names: TigerHashMap::default(),
            local_names: TigerHashMap::default(),
            local_list_names: TigerHashMap::default(),
            named: Vec::new(),
            is_input: Vec::new(),
            saved_at: TigerHashMap::default(),
            branch_points: Vec::new(),
            loop_depth: 0,
            checked_absent: TigerHashSet::default(),
            sibling_inputs: TigerHashSet::default(),
            is_builder: false,
            is_unrooted: true,
            prev_levels: 0,
            strict_scopes: true,
            scripted_body: false,
            scripted_body_call: None,
            no_warn: false,
            source: token,
            traceback: Vec::new(),
        }
    }

    /// Declare whether all the named scopes in this scope context are known. Default is true.
    ///
    /// Set this to false in for example events, which start with the scopes defined by their
    /// triggering context.
    ///
    /// Having strict scopes set to true makes the `ScopeContext` emit errors when encountering
    /// unknown scope names.
    pub fn set_strict_scopes(&mut self, strict: bool) {
        self.strict_scopes = strict;
    }

    /// Mark this `ScopeContext` as the body of a scripted trigger, scripted effect, or named script
    /// value, which makes uses of `root` in it be reported as untidy.
    /// `macro_call` is the loc of the call site if the body is a macro expansion.
    pub fn set_scripted_body(&mut self, macro_call: Option<Loc>) {
        self.scripted_body = true;
        self.scripted_body_call = macro_call.map(|loc| MACRO_MAP.get_or_insert_loc(loc));
    }

    /// Return whether this `ScopeContext` has strict scopes set to true.
    /// See [`Self::set_strict_scopes`].
    pub fn is_strict(&self) -> bool {
        self.strict_scopes
    }

    /// Set whether this `ScopeContext` should emit reports at all. `no_warn` defaults to false.
    ///
    /// It's used for scope contexts that are known to be wrong, related to the `scope_override` config file feature.
    pub fn set_no_warn(&mut self, no_warn: bool) {
        self.no_warn = no_warn;
    }

    /// Change this context's `source` value to something more appropriate than the default (which
    /// is the token passed to `new`).
    pub fn set_source<T: Into<Token>>(&mut self, source: T) {
        self.source = source.into();
    }

    /// Helper function for `root_for_event` and `root_for_action`.
    fn root_for(&self, trace: ActionOrEvent, data: &Everything) -> Option<Self> {
        if !self.strict_scopes || self.no_warn || self.traceback.contains(&trace) {
            return None;
        }
        let mut new_sc = self.clone();
        for named in &mut new_sc.named {
            if matches!(named, ScopeEntry::Rootref) {
                *named = new_sc.root.clone();
            }
        }
        let (scopes, reason) = new_sc.scopes_reason(data);
        new_sc.root = ScopeEntry::Scope(scopes, reason.clone());
        new_sc.scope_stack = vec![ScopeEntry::Rootref];
        new_sc.prev_levels = 0;
        new_sc.is_unrooted = false;
        new_sc.scripted_body = false;
        new_sc.branch_points.clear();
        new_sc.loop_depth = 0;
        new_sc.traceback.push(trace);
        new_sc.wipe_temporaries();
        Some(new_sc)
    }

    /// Create a `ScopeContext` to use for a triggered event, if validating the event with this
    /// scope context is useful.
    pub fn root_for_event<T: Into<Token>>(&self, event_id: T, data: &Everything) -> Option<Self> {
        self.root_for(ActionOrEvent::new_event(event_id.into()), data)
    }

    /// Create a `ScopeContext` to use for a triggered action, if validating the action with this
    /// scope context is useful.
    pub fn root_for_action<T: Into<Token>>(&self, action: T, data: &Everything) -> Option<Self> {
        let action = action.into();
        if self.source == action {
            return None;
        }
        self.root_for(ActionOrEvent::new_action(action), data)
    }

    pub fn wipe_temporaries(&mut self) {
        for (_, t) in self.scope_names.values_mut() {
            if *t == Temporary::Yes {
                *t = Temporary::Wiped;
            }
        }
        for (_, t) in self.scope_list_names.values_mut() {
            if *t == Temporary::Yes {
                *t = Temporary::Wiped;
            }
        }
    }

    /// Make `scope:name` refer to a new entry in `named`, and return the index of that entry.
    ///
    /// The previous entry, if any, is left alone because other branches may still refer to it.
    /// `saved_at` is the place in the script where the scope was saved, if it was saved by script.
    #[doc(hidden)]
    fn bind_scope_name(
        &mut self,
        name: &'static str,
        entry: ScopeEntry,
        temp: Temporary,
        saved_at: Option<Token>,
    ) -> usize {
        let idx = self.named.len();
        let old = self.scope_names.insert(name, (idx, temp));
        self.named.push(entry);
        // Overwriting an input scope doesn't change that it was needed as input.
        #[allow(clippy::indexing_slicing)] // invariant guarantees no panic
        self.is_input.push(old.and_then(|(old_idx, _)| self.is_input[old_idx].clone()));
        if let Some(token) = saved_at {
            self.saved_at.insert(idx, token);
        }
        idx
    }

    /// Declare that this `ScopeContext` contains a named scope of the given name and type,
    /// supplied by the game engine.
    ///
    /// The associated `token` will be used in error reports related to this named scope.
    pub fn define_name<T: Into<Token>>(&mut self, name: &'static str, scopes: Scopes, token: T) {
        let entry = ScopeEntry::Scope(scopes, Reason::Builtin(token.into()));
        self.bind_scope_name(name, entry, Temporary::No, None);
    }

    /// Declare that this `ScopeContext` contains a named scope of the given name and type,
    /// *not* supplied by the game engine but deduced from script.
    ///
    /// The associated `token` will be used in error reports related to this named scope.
    /// The token should reflect why we think the named scope has the scope type it has.
    pub fn define_name_token<T: Into<Token>>(
        &mut self,
        name: &'static str,
        scopes: Scopes,
        token: T,
        temp: Temporary,
    ) {
        let token = token.into();
        let entry = ScopeEntry::Scope(scopes, Reason::Token(token.clone()));
        self.bind_scope_name(name, entry, temp, Some(token));
    }

    /// Start validating a set of mutually exclusive branches, and enter the first one.
    ///
    /// Call [`Self::next_branch()`] between branches and [`Self::finish_branches()`] at the end.
    pub fn start_branches(&mut self) {
        self.branch_points.push(BranchPoint {
            base: self.scope_names.clone(),
            finished: Vec::new(),
            in_loop: self.loop_depth > 0,
        });
    }

    /// Declare that the condition of the current branch has been validated and its body comes next.
    ///
    /// The condition is evaluated before any later branch is tried, so the named scopes that are
    /// saved in it are also available in the later branches.
    pub fn branch_condition_done(&mut self) {
        if let Some(point) = self.branch_points.last_mut() {
            point.base.clone_from(&self.scope_names);
        }
    }

    /// Leave the current branch and enter the next one. The named scopes that were saved in the
    /// body of the current branch will not be available there.
    pub fn next_branch(&mut self) {
        let point = self.branch_points.last_mut().expect("matching start_branches");
        let mut names = point.base.clone();
        for (&name, &binding) in &self.scope_names {
            // If the script checked that the scope does not exist, then the other branches are
            // the ones where it does exist.
            if !self.saved_at.contains_key(&binding.0)
                || point.in_loop
                || self.checked_absent.contains(name)
            {
                names.entry(name).or_insert(binding);
            }
        }
        point.finished.push(std::mem::replace(&mut self.scope_names, names));
    }

    /// Leave the last branch. A named scope is considered to be available from here on if it is
    /// available at the end of any of the branches.
    ///
    /// `exhaustive` is true iff one of the branches is always executed.
    pub fn finish_branches(&mut self, exhaustive: bool, data: &Everything) {
        let point = self.branch_points.pop().expect("matching start_branches");
        let mut outcomes = point.finished;
        outcomes.push(std::mem::take(&mut self.scope_names));
        if !exhaustive {
            outcomes.push(point.base);
        }

        let mut bindings: TigerHashMap<&'static str, Vec<(usize, Temporary)>> =
            TigerHashMap::default();
        for (name, binding) in outcomes.into_iter().flatten() {
            bindings.entry(name).or_default().push(binding);
        }
        for (name, mut bindings) in bindings {
            if bindings.iter().any(|(_, temp)| *temp != Temporary::Wiped) {
                bindings.retain(|(_, temp)| *temp != Temporary::Wiped);
            }
            let temp = if bindings.iter().any(|(_, temp)| *temp == Temporary::No) {
                Temporary::No
            } else {
                bindings[0].1
            };
            let mut indices: Vec<usize> = bindings.into_iter().map(|(idx, _)| idx).collect();
            indices.sort_unstable();
            indices.dedup();
            let idx = self.join_named(&indices, data);
            self.scope_names.insert(name, (idx, temp));
        }
    }

    /// Return the index of a `named` entry that can stand for any of the entries in `indices`.
    /// `indices` must not be empty.
    #[doc(hidden)]
    #[allow(clippy::indexing_slicing)]
    fn join_named(&mut self, indices: &[usize], data: &Everything) -> usize {
        let input = indices.iter().copied().find(|&idx| self.is_input[idx].is_some());
        let origin = self.named_origin(indices[0]);
        if indices.iter().all(|&idx| self.named_origin(idx) == origin) {
            return input.unwrap_or(indices[0]);
        }

        let mut scopes = Scopes::empty();
        for &idx in indices {
            scopes |= self.resolve_named(idx, data).0;
        }
        let last = indices[indices.len() - 1];
        let reason = self.resolve_named(last, data).1.clone();
        let saved_at = indices.iter().rev().find_map(|idx| self.saved_at.get(idx)).cloned();

        let joined = self.named.len();
        self.named.push(ScopeEntry::Scope(scopes, reason));
        self.is_input.push(input.and_then(|idx| self.is_input[idx].clone()));
        if let Some(token) = saved_at {
            self.saved_at.insert(joined, token);
        }
        joined
    }

    /// Return the index of the `named` entry that ultimately determines the scope type of the entry
    /// at `idx`, or `None` if that is `root`.
    #[doc(hidden)]
    #[allow(clippy::indexing_slicing)]
    fn named_origin(&self, mut idx: usize) -> Option<usize> {
        loop {
            match self.named[idx] {
                ScopeEntry::Named(i) => idx = i,
                ScopeEntry::Rootref => return None,
                _ => return Some(idx),
            }
        }
    }

    /// If `scope:name` was saved in a branch that excludes the current one, return the place where
    /// it was saved.
    #[doc(hidden)]
    fn saved_in_other_branch(&self, name: &str) -> Option<&Token> {
        self.branch_points
            .iter()
            .rev()
            .flat_map(|point| &point.finished)
            .find_map(|names| names.get(name).and_then(|(idx, _)| self.saved_at.get(idx)))
    }

    /// Declare that the script being validated next may be executed repeatedly.
    pub fn enter_loop(&mut self) {
        self.loop_depth += 1;
    }

    /// Leave the loop entered with [`Self::enter_loop()`].
    pub fn exit_loop(&mut self) {
        self.loop_depth -= 1;
    }

    /// This is called when the script checks that `scope:name` does not exist.
    pub fn absent_scope(&mut self, name: &'static str) {
        self.checked_absent.insert(name);
    }

    /// Look up a named scope and return its scope types if it's known.
    ///
    /// Callers should probably check [`Self::is_strict()`] as well.
    pub fn is_name_defined(&mut self, name: &str, data: &Everything) -> Option<Scopes> {
        if let Some(&(idx, temp)) = self.scope_names.get(name) {
            if temp == Temporary::Wiped {
                None
            } else {
                #[allow(clippy::indexing_slicing)] // invariant guarantees no panic
                Some(match self.named[idx] {
                    ScopeEntry::Scope(s, _) => s,
                    ScopeEntry::Backref(_) => unreachable!(),
                    ScopeEntry::Rootref => self.resolve_root().0,
                    ScopeEntry::Named(idx) => self.resolve_named(idx, data).0,
                    ScopeEntry::Variable(var, _) => data.variables.scopes(var),
                })
            }
        } else {
            None
        }
    }

    /// This is called when the script does `exists = scope:name`.
    ///
    /// It records `name` as "known", but with no scope type information, and records that the
    /// caller is expected to provide this scope.
    ///
    /// The `ScopeContext` only tracks which branch a scope was saved in. It assumes that if you do
    /// `exists` on a scope, then from that point on it exists.
    pub fn exists_scope<T: Into<Token>>(&mut self, name: &'static str, token: T) {
        if !self.scope_names.contains_key(name) {
            let idx = self.named.len();
            self.scope_names.insert(name, (idx, Temporary::No));
            self.named.push(ScopeEntry::Scope(Scopes::all(), Reason::Token(token.into())));
            self.is_input.push(None);
        }
    }

    /// This is called when the script does `exists = local_var:name` or `has_local_variable = name`.
    ///
    /// It records `name` as "known", but with no scope type information, and records that the
    /// caller is expected to provide this local variable.
    pub fn exists_local<T: Into<Token>>(&mut self, name: &'static str, token: T) {
        if !self.local_names.contains_key(name) {
            self.local_names.insert(name, self.named.len());
            self.named.push(ScopeEntry::Scope(Scopes::all(), Reason::Token(token.into())));
            self.is_input.push(None);
        }
    }

    /// This is called when the script does `has_local_variable_list = name`.
    ///
    /// It records `name` as "known", but with no scope type information, and records that the
    /// caller is expected to provide this local variable list.
    pub fn exists_local_list<T: Into<Token>>(&mut self, name: &'static str, token: T) {
        if !self.local_list_names.contains_key(name) {
            self.local_list_names.insert(name, self.named.len());
            self.named.push(ScopeEntry::Scope(Scopes::all(), Reason::Token(token.into())));
            self.is_input.push(None);
        }
    }

    #[doc(hidden)]
    fn define_list_internal(
        &mut self,
        name: &'static str,
        scopes: Scopes,
        reason: Reason,
        temp: Temporary,
    ) {
        if let Some(&(idx, _)) = self.scope_list_names.get(name) {
            self.break_chains_to(idx);
            self.named[idx] = ScopeEntry::Scope(scopes, reason);
        } else {
            self.scope_list_names.insert(name, (self.named.len(), temp));
            self.named.push(ScopeEntry::Scope(scopes, reason));
            self.is_input.push(None);
        }
    }

    /// Declare that this `ScopeContext` contains a list of the given name and type,
    /// supplied by the game engine.
    ///
    /// The associated `token` will be used in error reports related to this list.
    ///
    /// Lists and named scopes exist in different namespaces, but under the hood
    /// `ScopeContext` treats them the same. This means that lists are expected to
    /// contain items of a single scope type, which sometimes leads to false positives.
    pub fn define_list<T: Into<Token>>(&mut self, name: &'static str, scopes: Scopes, token: T) {
        self.define_list_internal(name, scopes, Reason::Builtin(token.into()), Temporary::No);
    }

    /// This is like [`Self::define_name_token()`], but `scope:name` is declared equal to the current `this`.
    pub fn save_current_scope(&mut self, name: &Token, temp: Temporary) {
        let saved_at = name.clone();
        let name = name.as_str();
        if let Some(&(idx, _)) = self.scope_names.get(name) {
            // Guard against `scope:foo = { save_scope_as = foo }`
            if let ScopeEntry::Named(i) = self.resolve_backrefs(THIS)
                && *i == idx
            {
                // Leave the scope as its original value
                self.scope_names.insert(name, (idx, temp));
                return;
            }
        }
        let new_idx = self.named.len();
        let this = self.resolve_backrefs_mut(THIS);
        let entry = if matches!(this, ScopeEntry::Rootref | ScopeEntry::Named(_)) {
            // `this` is already a reference, so the named scope can share it.
            this.clone()
        } else {
            // Move the entry into the named scope and make `this` refer to it, so that narrowing
            // either one narrows both. This matters in unrooted contexts (script values, scripted
            // triggers and effects), where `this` is not a `Rootref`: there, a script value that
            // does `save_temporary_scope_as = ig` and then uses `scope:ig` as an interest group
            // must be known to expect an interest group as `this`.
            std::mem::replace(this, ScopeEntry::Named(new_idx))
        };
        self.bind_scope_name(name, entry, temp, Some(saved_at));
    }

    /// Sets a local variable to the provided scope type
    pub fn set_local_variable(&mut self, name: &Token, scope: Scopes) {
        if let Some(&idx) = self.local_names.get(name.as_str()) {
            self.break_chains_to(idx);
            self.named[idx] = ScopeEntry::Scope(scope, Reason::Token(name.clone()));
            self.saved_at.insert(idx, name.clone());
        } else {
            self.saved_at.insert(self.named.len(), name.clone());
            self.local_names.insert(name.as_str(), self.named.len());
            self.named.push(ScopeEntry::Scope(scope, Reason::Token(name.clone())));
            self.is_input.push(None);
        }
    }

    /// If list `name` exists, narrow its scope type down to `this` and narrow the `this` scope
    /// types down to the existing list.
    /// Otherwise, define it as having the same scope type as `this`.
    pub fn define_or_expect_list_this(&mut self, name: &Token, data: &Everything, temp: Temporary) {
        if let Some((idx, t)) = self.scope_list_names.get_mut(name.as_str()) {
            *t = temp;
            let idx = *idx;
            // TODO: remove need to clone reason
            let (s, reason) = self.resolve_named(idx, data);
            self.expect(s, &reason.clone(), data);
            let (s, reason) = self.scopes_reason(data);
            let reason = reason.clone();
            self.expect_named(idx, s, &reason, data);
            // It often happens that an iterator does is_in_list before add_to_list,
            // and in those cases we want the add_to_list to take precedence: conclude that the
            // list is being built here, and isn't an input list.
            self.is_input[idx] = None;
        } else {
            self.scope_list_names.insert(name.as_str(), (self.named.len(), temp));
            self.named.push(self.resolve_backrefs(THIS).clone());
            self.is_input.push(None);
        }
    }

    /// If list `name` exists, narrow its scope type down to the given scopes.
    /// Otherwise, define it as having the given scopes.
    pub fn define_or_expect_list(
        &mut self,
        name: &Token,
        scope: Scopes,
        data: &Everything,
        temp: Temporary,
    ) {
        if let Some((idx, t)) = self.scope_list_names.get_mut(name.as_str()) {
            *t = temp;
            let idx = *idx;
            self.expect_named(idx, scope, &Reason::Token(name.clone()), data);
            // It often happens that an iterator does is_in_list before add_to_list,
            // and in those cases we want the add_to_list to take precedence: conclude that the
            // list is being built here, and isn't an input list.
            self.is_input[idx] = None;
        } else {
            self.scope_list_names.insert(name.as_str(), (self.named.len(), temp));
            self.named.push(ScopeEntry::Scope(scope, Reason::Token(name.clone())));
            self.is_input.push(None);
        }
    }

    /// If local variable list `name` exists, narrow its scope type down to the given scopes.
    /// Otherwise, define it as having the given scopes.
    pub fn define_or_expect_local_list(&mut self, name: &Token, scope: Scopes, data: &Everything) {
        if let Some(&idx) = self.local_list_names.get(name.as_str()) {
            self.expect_named(idx, scope, &Reason::Token(name.clone()), data);
            // It often happens that an iterator does is_in_list before add_to_list,
            // and in those cases we want the add_to_list to take precedence: conclude that the
            // list is being built here, and isn't an input list.
            self.is_input[idx] = None;
        } else {
            self.local_list_names.insert(name.as_str(), self.named.len());
            self.named.push(ScopeEntry::Scope(scope, Reason::Token(name.clone())));
            self.is_input.push(None);
        }
    }

    /// This is like [`Self::define_or_expect_local_list()`], but for script that adds an item to the
    /// list, rather than checking or removing one.
    pub fn add_to_local_list(&mut self, name: &Token, scope: Scopes, data: &Everything) {
        self.define_or_expect_local_list(name, scope, data);
        if let Some(&idx) = self.local_list_names.get(name.as_str()) {
            self.saved_at.insert(idx, name.clone());
        }
    }

    /// Expect list `name` to be known and (with strict scopes) warn if it isn't.
    /// Narrow the type of `this` down to the list's type.
    pub fn expect_list(&mut self, name: &Token, data: &Everything) {
        if let Some((idx, t)) = self.scope_list_names.get(name.as_str()) {
            if *t == Temporary::Wiped {
                let msg = format!("list `{name}` was temporary and is no longer available here");
                err(ErrorKey::TemporaryScope).weak().msg(msg).loc(name).push();
            } else {
                let (s, reason) = self.resolve_named(*idx, data);
                let reason = reason.clone(); // TODO: remove need to clone
                self.expect3(s, &reason, name, THIS, "list", data);
            }
        } else if self.strict_scopes {
            let msg = "unknown list";
            err(ErrorKey::UnknownList).weak().msg(msg).loc(name).push();
        }
    }

    /// Expect local variable list `name` to be known and (with strict scopes) warn if it isn't.
    /// Narrow the type of `this` down to the list's type.
    pub fn expect_local_list(&mut self, name: &Token, data: &Everything) {
        if let Some(&idx) = self.local_list_names.get(name.as_str()) {
            let (s, reason) = self.resolve_named(idx, data);
            let reason = reason.clone(); // TODO: remove need to clone
            self.expect3(s, &reason, name, THIS, "local variable list", data);
        } else if self.strict_scopes {
            let msg = "unknown local variable list";
            err(ErrorKey::UnknownList).weak().msg(msg).loc(name).push();
        }
    }

    /// Expect local variable `name` to be known and (with strict scopes) warn if it isn't.
    pub fn expect_local(&mut self, name: &Token, scope: Scopes, data: &Everything) {
        if let Some(&idx) = self.local_names.get(name.as_str()) {
            self.expect_named(idx, scope, &Reason::Token(name.clone()), data);
        } else if self.strict_scopes {
            let msg = "unknown local variable";
            err(ErrorKey::UnknownVariable).msg(msg).loc(name).push();
        }
    }

    /// Cut `idx` out of any [`ScopeEntry::Named`] chains. This avoids infinite loops.
    #[doc(hidden)]
    /// This covers the scope levels too, since [`Self::save_current_scope()`] can make them refer
    /// to a named scope.
    #[allow(clippy::indexing_slicing)]
    fn break_chains_to(&mut self, idx: usize) {
        for i in 0..self.named.len() {
            if i == idx {
                continue;
            }
            if let ScopeEntry::Named(ni) = self.named[i]
                && ni == idx
            {
                self.named[i] = self.named[idx].clone();
            }
        }
        for entry in &mut self.scope_stack {
            if let ScopeEntry::Named(ni) = *entry
                && ni == idx
            {
                *entry = self.named[idx].clone();
            }
        }
    }

    /// Open a new scope level of `scopes` scope type. Record `token` as the reason for this type.
    ///
    /// This is mostly used by iterators.
    /// `prev` will refer to the previous scope level.
    pub fn open_scope(&mut self, scopes: Scopes, token: Token) {
        self.scope_stack.push(ScopeEntry::Scope(scopes, Reason::Token(token)));
    }

    /// Open a new, temporary scope level. Initially it will have its `this` the same as the
    /// previous level's `this`.
    ///
    /// The purpose is to handle scope chains like `root.liege.primary_title`. Call the `replace_`
    /// functions to update the value of `this`, and at the end either confirm the new scope level
    /// with [`Self::finalize_builder()`] or discard it with [`Self::close()`].
    pub fn open_builder(&mut self) {
        self.scope_stack.push(ScopeEntry::Backref(THIS));
        self.is_builder = true;
    }

    pub fn stash_builder(&mut self) -> StashedBuilder {
        let stash = StashedBuilder { this: self.scope_stack.pop().unwrap() };
        self.is_builder = false;
        stash
    }

    pub fn unstash_builder(&mut self, stash: StashedBuilder) {
        self.scope_stack.push(stash.this);
        self.is_builder = true;
    }

    /// Declare that the temporary scope level opened with [`Self::open_builder()`] is a real scope level.
    pub fn finalize_builder(&mut self) {
        self.is_builder = false;
    }

    /// Exit a scope level and return to the previous level.
    pub fn close(&mut self) {
        self.scope_stack.pop().expect("matching open and close scopes");
        self.is_builder = false;
    }

    /// Return an object that captures the essentials of this `ScopeContext`, to be used for
    /// hashing.
    pub fn signature(&self, data: &Everything) -> Signature {
        fn process_scope_names(
            sc: &ScopeContext,
            names: &TigerHashMap<&'static str, (usize, Temporary)>,
            data: &Everything,
        ) -> Vec<(&'static str, Scopes)> {
            let mut names: Vec<_> = names
                .iter()
                .filter(|(_, (_, temp))| *temp != Temporary::Wiped)
                .map(|(&name, (i, _))| (name, sc.resolve_named(*i, data).0))
                .collect();
            names.sort_by_key(|(name, _)| *name);
            names
        }

        fn process_local_names(
            sc: &ScopeContext,
            names: &TigerHashMap<&'static str, usize>,
            data: &Everything,
        ) -> Vec<(&'static str, Scopes)> {
            let mut names: Vec<_> =
                names.iter().map(|(&name, &i)| (name, sc.resolve_named(i, data).0)).collect();
            names.sort_by_key(|(name, _)| *name);
            names
        }

        let root = self.resolve_root().0;

        Signature {
            root,
            scope_names: process_scope_names(self, &self.scope_names, data),
            scope_list_names: process_scope_names(self, &self.scope_list_names, data),
            local_names: process_local_names(self, &self.local_names, data),
            local_list_names: process_local_names(self, &self.local_list_names, data),
        }
    }

    /// Replace the `this` in a temporary scope level with the given `scopes` type and record
    /// `token` as the reason for this type.
    ///
    /// This is used when a scope chain starts with something absolute like `faith:catholic`.
    pub fn replace(&mut self, scopes: Scopes, token: Token) {
        *self.scope_stack.last_mut().unwrap() = ScopeEntry::Scope(scopes, Reason::Token(token));
    }

    /// Replace the `this` in a temporary scope level with a reference to `root`.
    /// `token` is the `root` token itself, used for reporting.
    pub fn replace_root(&mut self, token: &Token) {
        if self.scripted_body
            && !self.no_warn
            && (token.loc.link_idx.is_none() || token.loc.link_idx == self.scripted_body_call)
        {
            let msg = "`root` used in a scripted trigger, scripted effect, or script value";
            let info = "these are expected to depend only on their calling scope and saved scopes; using `root` makes it unclear where they can be used";
            untidy(ErrorKey::Scopes).msg(msg).info(info).loc(token).push();
        }
        *self.scope_stack.last_mut().unwrap() = ScopeEntry::Rootref;
    }

    /// Replace the `this` in a temporary scope level with a reference to the previous scope level.
    pub fn replace_prev(&mut self) {
        let this = self.scope_stack.last_mut().unwrap();
        let backref = PREV;
        *this = ScopeEntry::Backref(backref);
        while 1 + backref > self.scope_stack.len() {
            // We went further back up the scope chain than we know about.
            let entry = if self.is_unrooted {
                ScopeEntry::Scope(Scopes::all(), Reason::Token(self.source.clone()))
            } else {
                ScopeEntry::Scope(Scopes::None, Reason::Builtin(self.source.clone()))
            };
            self.scope_stack.insert(0, entry);
            self.prev_levels += 1;
        }
    }

    /// Replace the `this` in a temporary scope level with a reference to the real level below it.
    ///
    /// This is usually a no-op, used when scope chains start with `this`. If a scope chain has
    /// `this` in the middle of the chain (which itself will trigger a warning) then it resets the
    /// temporary scope level to the way it started.
    pub fn replace_this(&mut self) {
        *self.scope_stack.last_mut().unwrap() = ScopeEntry::Backref(THIS);
    }

    /// Replace the `this` in a temporary scope level with a reference to the named scope `name`.
    ///
    /// This is used when a scope chain starts with `scope:name`. The `token` is expected to be the
    /// `scope:name` token.
    pub fn replace_named_scope(&mut self, name: &'static str, token: &Token) {
        *self.scope_stack.last_mut().unwrap() = ScopeEntry::Named(self.named_index(name, token));
    }

    /// Replace the `this` in a temporary scope level with a reference to the local variable `name`.
    ///
    /// This is used when a scope chain starts with `local_var:name`. The `token` is expected to be the
    /// `local_var:name` token.
    pub fn replace_local_variable(&mut self, name: &'static str, token: &Token) {
        *self.scope_stack.last_mut().unwrap() = ScopeEntry::Named(self.local_index(name, token));
    }

    /// Replace the `this` in a temporary scope level with a reference to the variable `var`, or to
    /// the entries of `var` if it's a variable list.
    ///
    /// The `token` is the one that refers to the variable, such as `var:name`.
    pub fn replace_variable(&mut self, var: VarRef, token: &Token) {
        let reason = Reason::VariableReference(token.clone(), var.kind.prefix());
        *self.scope_stack.last_mut().unwrap() = ScopeEntry::Variable(var, reason);
    }

    /// Replace the `this` in a temporary scope level with a reference to the scope type of the
    /// list `name`.
    pub fn replace_list_entry(&mut self, name: &Token) {
        *self.scope_stack.last_mut().unwrap() =
            ScopeEntry::Named(self.named_list_index(name.as_str(), name));
    }

    /// Replace the `this` in a temporary scope level with a reference to the scope type of the
    /// local variable list `name`.
    pub fn replace_local_list_entry(&mut self, name: &Token) {
        *self.scope_stack.last_mut().unwrap() =
            ScopeEntry::Named(self.local_list_index(name.as_str(), name));
    }

    /// Get the internal index of named scope `name`, either its existing index or a newly created one.
    ///
    /// If a new index has to be created, and `strict_scopes` is on, then a warning will be emitted.
    #[doc(hidden)]
    fn named_index(&mut self, name: &'static str, token: &Token) -> usize {
        if let Some(&(idx, t)) = self.scope_names.get(name) {
            if t == Temporary::Wiped {
                let msg = format!("`scope:{name}` was temporary and is no longer available here");
                self.log_traceback(err(ErrorKey::TemporaryScope).weak().msg(msg).loc(token)).push();
            }
            idx
        } else {
            let idx = self.named.len();
            self.named.push(ScopeEntry::Scope(Scopes::all(), Reason::Token(token.clone())));
            if self.strict_scopes {
                if !self.no_warn {
                    if let Some(saved_at) = self.saved_in_other_branch(name) {
                        let msg = format!("`scope:{name}` is not available in this branch");
                        let info = "it is only saved in another branch, and at most one of those branches is executed";
                        let builder = err(ErrorKey::StrictScopes).msg(msg).info(info).loc(token);
                        self.log_traceback(builder.loc_msg(saved_at, "saved here")).push();
                    } else {
                        let msg = format!("scope:{name} might not be available here");
                        let mut builder = err(ErrorKey::StrictScopes).weak().msg(msg);
                        if self.scope_names.len() <= MAX_SCOPE_NAME_LIST
                            && !self.scope_names.is_empty()
                        {
                            let mut names: Vec<_> = self.scope_names.keys().copied().collect();
                            names.sort_unstable();
                            let info = format!("available names are {}", stringify_choices(&names));
                            builder = builder.info(info);
                        }
                        self.log_traceback(builder.loc(token)).push();
                    }
                }
                // Don't treat it as an input scope, because we already warned about it
                self.is_input.push(None);
            } else {
                self.is_input.push(Some(token.clone()));
                if self.saved_in_other_branch(name).is_some() {
                    self.sibling_inputs.insert(name);
                }
            }
            // do this after the warnings above, so that it's not listed as available
            self.scope_names.insert(name, (idx, Temporary::No));
            idx
        }
    }

    /// Get the internal index of local variable `name`, either its existing index or a newly created one.
    ///
    /// If a new index has to be created, and `strict_scopes` is on, then a warning will be emitted.
    #[doc(hidden)]
    fn local_index(&mut self, name: &'static str, token: &Token) -> usize {
        if let Some(&idx) = self.local_names.get(name) {
            idx
        } else {
            let idx = self.named.len();
            self.named.push(ScopeEntry::Scope(Scopes::all(), Reason::Token(token.clone())));
            if self.strict_scopes {
                if !self.no_warn {
                    let msg = format!("local_var:{name} might not be available here");
                    let mut builder = err(ErrorKey::StrictScopes).weak().msg(msg);
                    if self.local_names.len() <= MAX_SCOPE_NAME_LIST && !self.local_names.is_empty()
                    {
                        let mut names: Vec<_> = self.local_names.keys().copied().collect();
                        names.sort_unstable();
                        let info = format!("available names are {}", stringify_choices(&names));
                        builder = builder.info(info);
                    }
                    self.log_traceback(builder.loc(token)).push();
                }
                // Don't treat it as an input scope, because we already warned about it
                self.is_input.push(None);
            } else {
                self.is_input.push(Some(token.clone()));
            }
            // do this after the warnings above, so that it's not listed as available
            self.local_names.insert(name, idx);
            idx
        }
    }

    /// Same as [`Self::named_index()`], but for lists. No warning is emitted if a new list is created.
    /// Do warn if a temporary list was used after it was wiped.
    #[doc(hidden)]
    fn named_list_index(&mut self, name: &'static str, token: &Token) -> usize {
        if let Some(&(idx, t)) = self.scope_list_names.get(name) {
            if t == Temporary::Wiped {
                let msg = format!("list `{name}` was temporary and is no longer available here");
                self.log_traceback(err(ErrorKey::TemporaryScope).weak().msg(msg).loc(token)).push();
            }
            idx
        } else {
            let idx = self.named.len();
            self.scope_list_names.insert(name, (idx, Temporary::No));
            self.named.push(ScopeEntry::Scope(Scopes::all(), Reason::Token(token.clone())));
            self.is_input.push(Some(token.clone()));
            idx
        }
    }

    /// Same as [`Self::named_index()`], but for local variable lists.
    /// No warning is emitted if a new list is created.
    #[doc(hidden)]
    fn local_list_index(&mut self, name: &'static str, token: &Token) -> usize {
        if let Some(&idx) = self.local_list_names.get(name) {
            idx
        } else {
            let idx = self.named.len();
            self.local_list_names.insert(name, idx);
            self.named.push(ScopeEntry::Scope(Scopes::all(), Reason::Token(token.clone())));
            self.is_input.push(Some(token.clone()));
            idx
        }
    }

    /// Return true iff it's possible that `this` is the same type as one of the `scopes` types.
    pub fn can_be(&self, scopes: Scopes, data: &Everything) -> bool {
        self.scopes(data).intersects(scopes)
    }

    /// Return the possible scope types of this scope level.
    // TODO: maybe specialize this function for performance?
    pub fn scopes(&self, data: &Everything) -> Scopes {
        self.scopes_reason(data).0
    }

    /// Return the possible scope types of this local variable.
    pub fn local_variable_scopes(&self, name: &str, data: &Everything) -> Scopes {
        if let Some(idx) = self.local_names.get(name).copied() {
            self.resolve_named(idx, data).0
        } else {
            Scopes::all_but_none()
        }
    }

    /// Return the possible scope types of this local variable list.
    pub fn local_list_scopes(&self, name: &str, data: &Everything) -> Scopes {
        if let Some(idx) = self.local_list_names.get(name).copied() {
            self.resolve_named(idx, data).0
        } else {
            Scopes::all_but_none()
        }
    }

    /// Create a `ScopeContext` for the `multiplier` of `add_modifier`, which the game evaluates
    /// with `this` set to `root` (probably a bug). The saved scopes and local variables of the
    /// surrounding context are still available there.
    pub fn get_multiplier_context(&self, key: &Token) -> Self {
        let mut sc = self.clone();
        // Named scopes that referred to root keep their old reason for being that scope type.
        for named in &mut sc.named {
            if matches!(named, ScopeEntry::Rootref) {
                *named = sc.root.clone();
            }
        }
        let scopes = self.resolve_root().0;
        sc.root = ScopeEntry::Scope(scopes, Reason::MultiplierBug(key.clone()));
        sc.scope_stack = vec![ScopeEntry::Rootref];
        sc.is_builder = false;
        sc.is_unrooted = false;
        sc.prev_levels = 0;
        sc
    }

    /// Return the possible scope types of `root`, and the reason why we think it has those types
    fn resolve_root(&self) -> (Scopes, &Reason) {
        match self.root {
            ScopeEntry::Scope(s, ref reason) => (s, reason),
            _ => unreachable!(),
        }
    }

    /// Return the possible scope types of a named scope or list, and the reason why we think it
    /// has those types.
    ///
    /// The `idx` must be an index from the `names` or `list_names` vectors.
    #[doc(hidden)]
    fn resolve_named(&self, idx: usize, data: &Everything) -> (Scopes, &Reason) {
        #[allow(clippy::indexing_slicing)]
        match self.named[idx] {
            ScopeEntry::Scope(s, ref reason) => (s, reason),
            ScopeEntry::Rootref => self.resolve_root(),
            ScopeEntry::Named(idx) => self.resolve_named(idx, data),
            ScopeEntry::Backref(_) => unreachable!(),
            ScopeEntry::Variable(var, ref reason) => (data.variables.scopes(var), reason),
        }
    }

    /// Search through the scope levels to find out what a scope actually refers to.
    /// Pass 1 for `back` to examine the `this` scope.
    ///
    /// The returned `ScopeEntry` will not be a `ScopeEntry::Backref`.
    #[doc(hidden)]
    fn resolve_backrefs(&self, mut back: usize) -> &ScopeEntry {
        loop {
            // SAFETY: `replace_prev` ensures that when backrefs are added, enough scope
            // stack entries are added too.
            assert!(back > 0);
            assert!(back <= self.scope_stack.len());
            let entry = &self.scope_stack[self.scope_stack.len() - back];
            match entry {
                ScopeEntry::Backref(r) => back += *r,
                _ => {
                    return entry;
                }
            }
        }
    }

    /// Search through the scope levels to find out what a scope actually refers to.
    /// Pass 1 for `back` to examine the `this` scope.
    ///
    /// The returned `ScopeEntry` will not be a `ScopeEntry::Backref`.
    #[doc(hidden)]
    fn resolve_backrefs_mut(&mut self, mut back: usize) -> &mut ScopeEntry {
        // TODO: can the duplication with resolve_backrefs be avoided?
        loop {
            // SAFETY: `replace_prev` ensures that when backrefs are added, enough scope
            // stack entries are added too.
            assert!(back > 0);
            assert!(back <= self.scope_stack.len());
            let idx = self.scope_stack.len() - back;
            match self.scope_stack[idx] {
                ScopeEntry::Backref(r) => back += r,
                _ => {
                    return &mut self.scope_stack[idx];
                }
            }
        }
    }

    /// Return the possible scope types for the current scope layer, together with the reason why
    /// we think that.
    pub fn scopes_reason(&self, data: &Everything) -> (Scopes, &Reason) {
        self.scopes_reason_backref(THIS, data)
    }

    #[doc(hidden)]
    fn scopes_reason_backref(&self, back: usize, data: &Everything) -> (Scopes, &Reason) {
        match self.resolve_backrefs(back) {
            ScopeEntry::Scope(s, reason) => (*s, reason),
            ScopeEntry::Backref(_) => unreachable!(),
            ScopeEntry::Rootref => self.resolve_root(),
            ScopeEntry::Named(idx) => self.resolve_named(*idx, data),
            ScopeEntry::Variable(var, reason) => (data.variables.scopes(*var), reason),
        }
    }

    /// Add messages to a report that describe where this `ScopeContext` came from.
    pub fn log_traceback(&self, mut builder: ReportBuilderFull) -> ReportBuilderFull {
        for elem in self.traceback.iter().rev() {
            builder = builder.loc_msg(elem.token(), "triggered from here");
        }
        builder.loc_msg(&self.source, "scopes initialized here")
    }

    #[doc(hidden)]
    fn expect_check(e: &mut ScopeEntry, scopes: Scopes, reason: &Reason, data: &Everything) {
        match e {
            ScopeEntry::Scope(s, r) => {
                if s.intersects(scopes) {
                    // if s is narrowed by the scopes info, remember why
                    if (*s & scopes) != *s {
                        *s &= scopes;
                        *r = reason.clone();
                    }
                } else {
                    let token = reason.token();
                    let msg = format!("`{token}` is for {scopes} but scope seems to be {s}");
                    let msg2 = format!("scope was {}", r.msg());
                    warn(ErrorKey::Scopes).msg(msg).loc(token).loc_msg(r.token(), msg2).push();
                }
            }
            ScopeEntry::Variable(var, _) => data.variables.expect(*var, reason.token(), scopes),
            _ => unreachable!(),
        }
    }

    #[doc(hidden)]
    fn expect_check3(
        e: &mut ScopeEntry,
        scopes: Scopes,
        reason: &Reason,
        key: &Token,
        report: &str,
        data: &Everything,
    ) {
        match e {
            ScopeEntry::Scope(s, r) => {
                if s.intersects(scopes) {
                    // if s is narrowed by the scopes info, remember its token
                    if (*s & scopes) != *s {
                        *s &= scopes;
                        *r = reason.clone();
                    }
                } else {
                    let msg = format!(
                        "`{key}` expects {report} to be {scopes} but {report} seems to be {s}"
                    );
                    let msg2 = format!("expected {report} was {}", reason.msg());
                    let msg3 = format!("actual {report} was {}", r.msg());
                    warn(ErrorKey::Scopes)
                        .msg(msg)
                        .loc(key)
                        .loc_msg(reason.token(), msg2)
                        .loc_msg(r.token(), msg3)
                        .push();
                }
            }
            ScopeEntry::Variable(var, _) => data.variables.expect(*var, reason.token(), scopes),
            _ => unreachable!(),
        }
    }

    // TODO: find a way to report the chain of Named tokens to the user
    #[doc(hidden)]
    fn expect_named(&mut self, mut idx: usize, scopes: Scopes, reason: &Reason, data: &Everything) {
        loop {
            #[allow(clippy::indexing_slicing)]
            match self.named[idx] {
                ScopeEntry::Rootref => {
                    Self::expect_check(&mut self.root, scopes, reason, data);
                    return;
                }
                ScopeEntry::Named(i) => idx = i,
                ScopeEntry::Backref(_) => unreachable!(),
                ScopeEntry::Scope(_, _) | ScopeEntry::Variable(_, _) => {
                    Self::expect_check(&mut self.named[idx], scopes, reason, data);
                    return;
                }
            }
        }
    }

    #[doc(hidden)]
    fn expect_named3(
        &mut self,
        mut idx: usize,
        scopes: Scopes,
        reason: &Reason,
        key: &Token,
        report: &str,
        data: &Everything,
    ) {
        loop {
            #[allow(clippy::indexing_slicing)]
            match self.named[idx] {
                ScopeEntry::Rootref => {
                    Self::expect_check3(&mut self.root, scopes, reason, key, report, data);
                    return;
                }
                ScopeEntry::Named(i) => idx = i,
                ScopeEntry::Backref(_) => unreachable!(),
                ScopeEntry::Scope(_, _) | ScopeEntry::Variable(_, _) => {
                    Self::expect_check3(&mut self.named[idx], scopes, reason, key, report, data);
                    return;
                }
            }
        }
    }

    /// Return true iff `this` in the current scope level ultimately comes from a variable or
    /// variable list. Their scope types are deduced from all of the script, so they should not be
    /// narrowed based on weak evidence.
    pub fn is_this_from_variable(&self) -> bool {
        self.this_variable().is_some()
    }

    /// If `this` in the current scope level ultimately comes from a variable or variable list,
    /// return which one.
    pub fn this_variable(&self) -> Option<VarRef> {
        self.variable_backref(THIS)
    }

    #[doc(hidden)]
    fn variable_backref(&self, back: usize) -> Option<VarRef> {
        let mut entry = self.resolve_backrefs(back);
        loop {
            match entry {
                #[allow(clippy::indexing_slicing)] // invariant guarantees no panic
                ScopeEntry::Named(idx) => entry = &self.named[*idx],
                ScopeEntry::Variable(var, _) => return Some(*var),
                _ => return None,
            }
        }
    }

    /// Return a reference to the variable `name` on the current `this`.
    pub fn variable_ref(&self, kind: VarKind, name: &'static str, data: &Everything) -> VarRef {
        VarRef::new(kind, name, self.variable_owner(data))
    }

    /// Return the possible scope types of `this`, for the purpose of tracking which scope types a
    /// variable is set on or read from. Return `Scopes::all()` if there's no reliable information.
    pub fn variable_owner(&self, data: &Everything) -> Scopes {
        self.variable_owner_backref(THIS, data)
    }

    /// Like [`Self::variable_owner()`], but for the scope level that surrounds the current one.
    /// It's for iterators over a variable list or map, which is looked up in the surrounding scope.
    pub fn variable_owner_prev(&self, data: &Everything) -> Scopes {
        if self.scope_stack.len() < PREV {
            return Scopes::all();
        }
        self.variable_owner_backref(PREV, data)
    }

    #[doc(hidden)]
    fn variable_owner_backref(&self, back: usize, data: &Everything) -> Scopes {
        let scopes = if let Some(var) = self.variable_backref(back) {
            data.variables.scopes_from_sets(var)
        } else {
            let (scopes, reason) = self.scopes_reason_backref(back, data);
            // This is from a variable in a different scope context, and it may have been deduced
            // from how the variable is used. That's not reliable enough.
            if matches!(reason, Reason::VariableReference(_, _)) { Scopes::all() } else { scopes }
        };
        if self.no_warn || scopes.is_empty() || scopes.contains(Scopes::None) {
            Scopes::all()
        } else {
            scopes
        }
    }

    /// Record that the `this` in the current scope level is one of the scope types `scopes`, and
    /// if this is new information, record `token` as the reason we think that.
    /// Emit an error if what we already know about `this` is incompatible with `scopes`.
    pub fn expect(&mut self, scopes: Scopes, reason: &Reason, data: &Everything) {
        // The None scope is special, it means the scope isn't used or inspected
        if self.no_warn || scopes == Scopes::None {
            return;
        }
        let this = self.resolve_backrefs_mut(THIS);
        match this {
            ScopeEntry::Backref(_) => unreachable!(),
            ScopeEntry::Rootref => Self::expect_check(&mut self.root, scopes, reason, data),
            &mut ScopeEntry::Named(idx) => self.expect_named(idx, scopes, reason, data),
            ScopeEntry::Scope(_, _) | ScopeEntry::Variable(_, _) => {
                Self::expect_check(this, scopes, reason, data);
            }
        }
    }

    /// Like [`Self::expect()`], but the error emitted will be located at token `key`.
    ///
    /// This function is used when the expectation of scope compatibility comes from `key`, for
    /// example when matching up a caller's scope context with a scripted effect's scope context.
    fn expect3(
        &mut self,
        scopes: Scopes,
        reason: &Reason,
        key: &Token,
        back: usize,
        report: &str,
        data: &Everything,
    ) {
        // The None scope is special, it means the scope isn't used or inspected
        if scopes == Scopes::None {
            return;
        }
        let this = self.resolve_backrefs_mut(back);
        match this {
            ScopeEntry::Scope(_, _) | ScopeEntry::Variable(_, _) => {
                Self::expect_check3(this, scopes, reason, key, report, data);
            }
            ScopeEntry::Backref(_) => unreachable!(),
            ScopeEntry::Rootref => {
                Self::expect_check3(&mut self.root, scopes, reason, key, report, data);
            }
            &mut ScopeEntry::Named(idx) => {
                self.expect_named3(idx, scopes, reason, key, report, data);
            }
        }
    }

    /// Compare this scope context to `other`, with `key` as the token that identifies `other`.
    ///
    /// This function examines the `root`, `this`, `prev`, and named scopes of the two scope
    /// contexts and warns about any contradictions it finds.
    ///
    /// It expects `self` to be the caller and `other` to be the callee.
    pub fn expect_compatibility(&mut self, other: &ScopeContext, key: &Token, data: &Everything) {
        if self.no_warn {
            return;
        }
        // Compare restrictions on `root`
        match other.root {
            ScopeEntry::Scope(scopes, ref token) => {
                Self::expect_check3(&mut self.root, scopes, token, key, "root", data);
            }
            _ => unreachable!(),
        }

        // Compare restrictions on `this`
        let (scopes, reason) = other.scopes_reason(data);
        self.expect3(scopes, reason, key, THIS, "scope", data);

        // Compare restrictions on `prev`
        // TODO: The self.prev_levels > 0 check isn't right. Instead, create enough prev levels.
        if other.prev_levels > 0 && self.prev_levels > 0 {
            let (scopes, reason) = other.scopes_reason_backref(PREV, data);
            self.expect3(scopes, reason, key, PREV + usize::from(self.is_builder), "prev", data);
        }

        // Compare restrictions on `from`
        // TODO: go all the way back up the chains

        // Compare restrictions on named scopes
        for (&name, &(oidx, otemp)) in &other.scope_names {
            let saved_at = other.saved_at.contains_key(&oidx).then(|| key.clone());
            // An earlier iteration of our loop may have saved the scope for them.
            let from_earlier_call = self.loop_depth > 0 && other.sibling_inputs.contains(name);
            if let Some((idx, t)) = self.scope_names.get(name).copied() {
                let (s, reason) = other.resolve_named(oidx, data);
                if other.is_input[oidx].is_some() {
                    let report = format!("scope:{name}");
                    if t == Temporary::Wiped {
                        let msg = format!(
                            "`{key}` expects {report} to be set but {report} was temporary and is no longer available here"
                        );
                        err(ErrorKey::TemporaryScope).weak().msg(msg).loc(key).push();
                    }
                    self.expect_named3(idx, s, reason, key, &report, data);
                } else if saved_at.is_some() {
                    // Their scopes now become our scopes.
                    let entry = ScopeEntry::Scope(s, reason.clone());
                    self.bind_scope_name(name, entry, otemp, saved_at);
                } else if t != Temporary::Wiped {
                    // They only checked whether the scope exists, so it is still our scope.
                    let report = format!("scope:{name}");
                    self.expect_named3(idx, s, reason, key, &report, data);
                }
            } else if self.strict_scopes && other.is_input[oidx].is_some() && !from_earlier_call {
                let token = other.is_input[oidx].as_ref().unwrap();
                let msg = format!("`{key}` expects scope:{name} to be set");
                let msg2 = "here";
                let mut builder =
                    warn(ErrorKey::StrictScopes).msg(msg).loc(key).loc_msg(token, msg2);
                if let Some(saved_at) = self.saved_in_other_branch(name) {
                    builder = builder.loc_msg(saved_at, "only saved in another branch, here");
                }
                self.log_traceback(builder).push();
            } else {
                // Their scopes now become our scopes.
                let (s, reason) = other.resolve_named(oidx, data);
                let entry = ScopeEntry::Scope(s, reason.clone());
                let idx = self.bind_scope_name(name, entry, otemp, saved_at);
                if !from_earlier_call && other.is_input[oidx].is_some() {
                    self.is_input[idx].clone_from(&other.is_input[oidx]);
                    if other.sibling_inputs.contains(name)
                        || self.saved_in_other_branch(name).is_some()
                    {
                        self.sibling_inputs.insert(name);
                    }
                }
            }
        }
        self.checked_absent.extend(&other.checked_absent);

        // Compare restrictions on lists
        for (name, &(oidx, otemp)) in &other.scope_list_names {
            if let Some((idx, t)) = self.scope_list_names.get(name).copied() {
                let (s, reason) = other.resolve_named(oidx, data);
                if other.is_input[oidx].is_some() {
                    let report = format!("list {name}");
                    if t == Temporary::Wiped {
                        let msg = format!(
                            "`{key}` expects {report} to be set but {report} was temporary and is no longer available here"
                        );
                        err(ErrorKey::TemporaryScope).weak().msg(msg).loc(key).push();
                    }
                    self.expect_named3(idx, s, reason, key, &report, data);
                } else {
                    // Their lists now become our lists.
                    self.scope_list_names.get_mut(name).unwrap().1 = otemp;
                    self.break_chains_to(idx);
                    self.named[idx] = ScopeEntry::Scope(s, reason.clone());
                }
            } else if self.strict_scopes && other.is_input[oidx].is_some() {
                let token = other.is_input[oidx].as_ref().unwrap();
                let msg = format!("`{key}` expects list {name} to exist");
                let msg2 = "here";
                self.log_traceback(
                    warn(ErrorKey::StrictScopes).msg(msg).loc(key).loc_msg(token, msg2),
                )
                .push();
            } else {
                // Their lists now become our lists.
                let (s, reason) = other.resolve_named(oidx, data);
                self.scope_list_names.insert(name, (self.named.len(), otemp));
                self.named.push(ScopeEntry::Scope(s, reason.clone()));
                self.is_input.push(other.is_input[oidx].clone());
            }
        }

        // Compare restrictions on local variables
        for (name, &oidx) in &other.local_names {
            let saved = other.saved_at.contains_key(&oidx);
            if let Some(idx) = self.local_names.get(name).copied() {
                let (s, reason) = other.resolve_named(oidx, data);
                if other.is_input[oidx].is_none() && saved {
                    // Their variables now become our variables
                    self.break_chains_to(idx);
                    self.named[idx] = ScopeEntry::Scope(s, reason.clone());
                    self.saved_at.insert(idx, key.clone());
                } else {
                    // They need it as input or only checked it, so it is still ours.
                    let report = format!("local_var:{name}");
                    self.expect_named3(idx, s, reason, key, &report, data);
                }
            } else if self.strict_scopes && other.is_input[oidx].is_some() {
                let token = other.is_input[oidx].as_ref().unwrap();
                let msg = format!("`{key}` expects local_var:{name} to be set");
                let msg2 = "here";
                self.log_traceback(
                    warn(ErrorKey::StrictScopes).msg(msg).loc(key).loc_msg(token, msg2),
                )
                .push();
            } else {
                // Their variables now become our variables
                let (s, reason) = other.resolve_named(oidx, data);
                if saved {
                    self.saved_at.insert(self.named.len(), key.clone());
                }
                self.local_names.insert(name, self.named.len());
                self.named.push(ScopeEntry::Scope(s, reason.clone()));
                self.is_input.push(other.is_input[oidx].clone());
            }
        }

        // Compare restrictions on local variable lists
        for (name, &oidx) in &other.local_list_names {
            let saved = other.saved_at.contains_key(&oidx);
            if let Some(idx) = self.local_list_names.get(name).copied() {
                let (s, reason) = other.resolve_named(oidx, data);
                if other.is_input[oidx].is_none() && saved {
                    // Their lists now become our lists.
                    self.break_chains_to(idx);
                    self.named[idx] = ScopeEntry::Scope(s, reason.clone());
                    self.saved_at.insert(idx, key.clone());
                } else {
                    // They need it as input or only checked it, so it is still ours.
                    let report = format!("local list {name}");
                    self.expect_named3(idx, s, reason, key, &report, data);
                }
            } else if self.strict_scopes && other.is_input[oidx].is_some() {
                let token = other.is_input[oidx].as_ref().unwrap();
                let msg = format!("`{key}` expects local variable list {name} to exist");
                let msg2 = "here";
                self.log_traceback(
                    warn(ErrorKey::StrictScopes).msg(msg).loc(key).loc_msg(token, msg2),
                )
                .push();
            } else {
                // Their lists now become our lists.
                let (s, reason) = other.resolve_named(oidx, data);
                if saved {
                    self.saved_at.insert(self.named.len(), key.clone());
                }
                self.local_list_names.insert(name, self.named.len());
                self.named.push(ScopeEntry::Scope(s, reason.clone()));
                self.is_input.push(other.is_input[oidx].clone());
            }
        }
    }
}

impl Drop for ScopeContext {
    /// This `drop` function checks that every opened scope level was also closed.
    fn drop(&mut self) {
        // Only assert if not already panicking, to avoid a double panic during unwind.
        if !panicking() {
            // Expect only the prev levels and the `this` level to remain.
            assert_eq!(
                self.scope_stack.len(),
                self.prev_levels + 1,
                "scope chain not properly unwound"
            );
        }
    }
}

/// Tracks which fields of a block form an `if`/`else_if`/`else` sequence, and tells the
/// [`ScopeContext`] that those are mutually exclusive branches.
pub struct IfElseBranches {
    key_if: &'static str,
    key_elseif: &'static str,
    key_else: &'static str,
    /// Is there a sequence in progress?
    open: bool,
    /// Has the sequence in progress ended with an unconditional `else`?
    exhaustive: bool,
}

impl IfElseBranches {
    pub fn new(key_if: &'static str, key_elseif: &'static str, key_else: &'static str) -> Self {
        Self { key_if, key_elseif, key_else, open: false, exhaustive: false }
    }

    /// Call this for every field in the block, before validating it.
    pub fn next_field(&mut self, key: &Token, bv: &BV, sc: &mut ScopeContext, data: &Everything) {
        let is_else = key.lowercase_is(self.key_else);
        let continues = is_else || key.lowercase_is(self.key_elseif);
        if continues && self.open && !self.exhaustive {
            sc.next_branch();
        } else {
            self.finish(sc, data);
            if continues || key.lowercase_is(self.key_if) {
                sc.start_branches();
                self.open = true;
            }
        }
        // An `else` with a `limit` acts like an `else_if`
        self.exhaustive = is_else && !bv.get_block().is_some_and(|block| block.has_key("limit"));
    }

    /// Call this after validating the last field in the block.
    pub fn finish(&mut self, sc: &mut ScopeContext, data: &Everything) {
        if self.open {
            sc.finish_branches(self.exhaustive, data);
            self.open = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::fileset::FileKind;

    fn token(s: &str) -> Token {
        Token::new(s, Loc::for_file(PathBuf::from("test"), FileKind::Mod, PathBuf::from("test")))
    }

    /// Save `scope:x` in the first of two branches, then enter the second.
    fn enter_second_branch(sc: &mut ScopeContext) {
        sc.start_branches();
        sc.save_current_scope(&token("x"), Temporary::No);
        sc.next_branch();
    }

    #[test]
    fn saved_scope_is_hidden_from_other_branch() {
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        enter_second_branch(&mut sc);
        assert!(!sc.scope_names.contains_key("x"));
        assert!(sc.saved_in_other_branch("x").is_some());
    }

    #[test]
    fn resaved_scope_has_original_binding_in_other_branch() {
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.define_name("x", Scopes::State, token("x"));
        let original = sc.scope_names["x"];
        enter_second_branch(&mut sc);
        assert_eq!(sc.scope_names["x"], original);
    }

    #[test]
    fn scope_saved_in_condition_reaches_other_branch() {
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.start_branches();
        sc.save_current_scope(&token("x"), Temporary::Yes);
        sc.branch_condition_done();
        sc.next_branch();
        assert!(sc.scope_names.contains_key("x"));
    }

    #[test]
    fn loop_carries_saved_scope_to_other_branch() {
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.enter_loop();
        enter_second_branch(&mut sc);
        assert!(sc.scope_names.contains_key("x"));
    }

    #[test]
    fn absence_check_implies_scope_exists_in_other_branch() {
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.absent_scope("x");
        enter_second_branch(&mut sc);
        assert!(sc.scope_names.contains_key("x"));
    }

    fn no_data() -> Everything {
        Everything::new(None, None, None, None, Vec::new()).unwrap()
    }

    fn callee() -> ScopeContext {
        let mut callee = ScopeContext::new_unrooted(Scopes::all(), token("callee"));
        callee.set_strict_scopes(false);
        callee
    }

    #[test]
    fn exists_check_in_callee_keeps_scope_type() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.define_name("x", Scopes::State, token("x"));
        let mut callee = callee();
        callee.exists_scope("x", token("scope:x"));
        sc.expect_compatibility(&callee, &token("callee"), &data);
        assert_eq!(sc.is_name_defined("x", &data), Some(Scopes::State));
    }

    #[test]
    fn save_in_callee_replaces_scope_type() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.define_name("x", Scopes::State, token("x"));
        let mut callee = callee();
        callee.exists_scope("x", token("scope:x"));
        callee.define_name_token("x", Scopes::Character, token("x"), Temporary::No);
        sc.expect_compatibility(&callee, &token("callee"), &data);
        assert_eq!(sc.is_name_defined("x", &data), Some(Scopes::Character));
    }

    #[test]
    fn exists_check_in_callee_does_not_restore_wiped_scope() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.save_current_scope(&token("x"), Temporary::Yes);
        sc.wipe_temporaries();
        let mut callee = callee();
        callee.exists_scope("x", token("scope:x"));
        sc.expect_compatibility(&callee, &token("callee"), &data);
        assert_eq!(sc.is_name_defined("x", &data), None);
    }

    #[test]
    fn check_in_callee_keeps_local_types() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.set_local_variable(&token("x"), Scopes::State);
        sc.add_to_local_list(&token("l"), Scopes::State, &data);
        sc.add_to_local_list(&token("m"), Scopes::State, &data);
        let mut callee = callee();
        callee.exists_local("x", token("x"));
        callee.exists_local_list("l", token("l"));
        callee.define_or_expect_local_list(&token("m"), Scopes::all_but_none(), &data);
        sc.expect_compatibility(&callee, &token("callee"), &data);
        assert_eq!(sc.local_variable_scopes("x", &data), Scopes::State);
        assert_eq!(sc.local_list_scopes("l", &data), Scopes::State);
        assert_eq!(sc.local_list_scopes("m", &data), Scopes::State);
    }

    #[test]
    fn set_in_nested_callee_replaces_local_types() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.set_local_variable(&token("x"), Scopes::State);
        sc.add_to_local_list(&token("l"), Scopes::State, &data);
        let mut inner = callee();
        inner.set_local_variable(&token("x"), Scopes::Character);
        inner.add_to_local_list(&token("l"), Scopes::Character, &data);
        let mut outer = callee();
        // The outer callee only knows `x` from a check, and doesn't know `l`.
        outer.exists_local("x", token("x"));
        outer.expect_compatibility(&inner, &token("inner"), &data);
        sc.expect_compatibility(&outer, &token("outer"), &data);
        assert_eq!(sc.local_variable_scopes("x", &data), Scopes::Character);
        assert_eq!(sc.local_list_scopes("l", &data), Scopes::Character);
    }
}
