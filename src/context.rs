//! [`ScopeContext`] tracks our knowledge of the scope types used in script and validates its consistency.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::thread::panicking;

use crate::block::{BV, Block, BlockItem, Field};
use crate::everything::Everything;
use crate::helpers::{ActionOrEvent, TigerHashMap, TigerHashSet, stringify_choices};
use crate::index::BlockKind;
use crate::macros::{MACRO_MAP, MacroMapIndex};
use crate::place::Place;
use crate::report::{ErrorKey, Fix, Guard, ReportBuilderFull, err, untidy, warn};
use crate::scopes::Scopes;
use crate::text::Text;
use crate::token::{Loc, Token};
use crate::validate::validate_scope_chain;
use crate::variables::{VarKind, VarRef};
use crate::vic3::tables::nullability::{
    ALIVE, is_country_tag, is_needed_on_right, is_variable_link, iterator_items_are_owned,
    link_can_be_null, link_implied_by_iterator, link_may_be_null, modifier_in_link, modifier_link,
};
use crate::vic3::tables::targets::scope_to_scope;

/// When reporting an unknown scope, list alternative scope names if there are not more than this.
const MAX_SCOPE_NAME_LIST: usize = 6;

/// This is not a real link. From the place of a `named` entry, it stands for the fact that the script
/// checked that the name is set, so that those checks are tracked in the same way as other links.
const IS_SET: &str = "<set>";

/// Maps the names of named scopes or local variables to indices into the `ScopeContext::named` vector.
type NameMap = TigerHashMap<Text, (usize, Temporary)>;

/// Names of named scopes and local variables, with the index of the `named` entry made for each.
/// It's usually empty, and unlike a hash map, an empty `BTreeMap` costs nothing to create.
type Facts = BTreeMap<(NameKind, Text), usize>;

/// Links that are known to lead to an object, with the index of the `named` entry made for each.
type LinkFacts = BTreeMap<Place, usize>;

/// The names that were found to exist and the ones that were found not to exist.
#[derive(Clone, Debug, Default)]
struct Findings {
    exists: Facts,
    absent: Facts,
    /// The links that were found to exist.
    links: LinkFacts,
}

/// The namespaces that are tracked separately for each branch of the script.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum NameKind {
    Scope,
    Local,
}

/// The named scopes and local variables that are known at some point in the script.
#[derive(Clone, Debug, Default)]
struct KnownNames {
    scopes: NameMap,
    locals: NameMap,
    /// Names that the script checked and that don't exist here. They may still be in the maps
    /// above, because they can exist in other branches.
    absent: Facts,
    /// Links that the script checked and that do exist here.
    links: LinkFacts,
    /// Links that an effect made lead nowhere, at least in some branches. A later check can still
    /// find that they exist, and then they are in `links` too.
    cleared: BTreeSet<Place>,
    /// Countries and characters that the script annexed or killed, with the effect that did it. The
    /// game keeps them around for a while, and `exists` is true for them until then.
    dead: BTreeMap<Place, Token>,
}

impl KnownNames {
    fn get(&self, kind: NameKind) -> &NameMap {
        match kind {
            NameKind::Scope => &self.scopes,
            NameKind::Local => &self.locals,
        }
    }

    fn get_mut(&mut self, kind: NameKind) -> &mut NameMap {
        match kind {
            NameKind::Scope => &mut self.scopes,
            NameKind::Local => &mut self.locals,
        }
    }

    /// Look up a name, unless it was cleared or is known to be absent.
    fn find(&self, kind: NameKind, name: &Text) -> Option<(usize, Temporary)> {
        if !self.absent.is_empty() && self.absent.contains_key(&(kind, name.clone())) {
            return None;
        }
        self.get(kind).get(name).copied().filter(|(_, temp)| *temp != Temporary::Cleared)
    }

    /// Return the names that [`Self::find()`] can find.
    fn present(&self, kind: NameKind) -> NameMap {
        let mut names = self.get(kind).clone();
        names.retain(|name, _| self.find(kind, name).is_some());
        names
    }

    /// If the named scope `name` may not be set, then return the iterator that it was saved in.
    /// `maybe_unset` is the one from the [`ScopeContext`].
    fn unset_by<'a>(
        &self,
        name: &Text,
        maybe_unset: &'a TigerHashMap<usize, Token>,
    ) -> Option<&'a Token> {
        let (idx, _) = self.scopes.get(name)?;
        maybe_unset.get(idx).filter(|_| !self.links.contains_key(&set_place(name)))
    }
}

/// What the outcome of a trigger says about the existence of named scopes and local variables.
/// `None` means that the trigger never has that outcome.
#[derive(Clone, Debug)]
pub struct Check {
    if_true: Option<Findings>,
    if_false: Option<Findings>,
}

impl Default for Check {
    fn default() -> Self {
        Self { if_true: Some(Findings::default()), if_false: Some(Findings::default()) }
    }
}

impl Check {
    /// The check for a trigger that always has the given outcome.
    pub fn constant(outcome: bool) -> Self {
        let mut check = Self::default();
        if outcome {
            check.if_false = None;
        } else {
            check.if_true = None;
        }
        check
    }

    /// The check for a trigger that has no outcome. It's the starting point for [`Self::either()`].
    pub fn impossible() -> Self {
        Self { if_true: None, if_false: None }
    }

    /// The check for a trigger that has the same outcome as either `self` or `other`.
    #[must_use]
    pub fn either(self, other: Self) -> Self {
        Self {
            if_true: common_findings(self.if_true, other.if_true),
            if_false: common_findings(self.if_false, other.if_false),
        }
    }

    #[must_use]
    pub fn negate(self) -> Self {
        Self { if_true: self.if_false, if_false: self.if_true }
    }

    /// Forget what is known if the trigger is false.
    #[must_use]
    pub fn only_if_true(self) -> Self {
        Self { if_true: self.if_true, if_false: Some(Findings::default()) }
    }

    /// Add what is known because `condition` was true when this trigger was evaluated.
    #[must_use]
    pub fn given(self, condition: &Check) -> Self {
        Self {
            if_true: both_findings(self.if_true, condition.if_true.as_ref()),
            if_false: both_findings(self.if_false, condition.if_true.as_ref()),
        }
    }
}

/// The findings that hold if both `a` and `b` apply.
fn both_findings(a: Option<Findings>, b: Option<&Findings>) -> Option<Findings> {
    let mut findings = a?;
    let b = b?;
    for (key, &idx) in &b.exists {
        findings.exists.entry(key.clone()).or_insert(idx);
    }
    for (key, &idx) in &b.absent {
        findings.absent.entry(key.clone()).or_insert(idx);
    }
    for (place, &idx) in &b.links {
        findings.links.entry(place.clone()).or_insert(idx);
    }
    Some(findings)
}

/// The findings that hold if at least one of `a` and `b` applies.
fn common_findings(a: Option<Findings>, b: Option<Findings>) -> Option<Findings> {
    match (a, b) {
        (Some(mut a), Some(b)) => {
            a.exists.retain(|key, _| b.exists.contains_key(key));
            a.absent.retain(|key, _| b.absent.contains_key(key));
            a.links.retain(|place, _| b.links.contains_key(place));
            Some(a)
        }
        (a, b) => a.or(b),
    }
}

/// How the triggers in a block determine the outcome of the whole block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckLogic {
    /// Stops at the first trigger that is false, like `AND`
    All,
    /// Stops at the first trigger that is true, like `OR`
    Any,
    /// The outcome doesn't follow from any one trigger, as in `calc_true_if`
    Unknown,
}

/// Combines the [`Check`]s of the triggers in a block, in the order in which the game evaluates
/// them, and lets the [`ScopeContext`] know what each trigger can assume about the earlier ones.
pub struct CheckBuilder {
    logic: CheckLogic,
    /// What is known if evaluation didn't stop yet.
    passed: Option<Findings>,
    /// What is known if evaluation stopped at any of the triggers so far.
    stopped: Option<Findings>,
}

impl CheckBuilder {
    pub fn new(logic: CheckLogic) -> Self {
        Self { logic, passed: Some(Findings::default()), stopped: None }
    }

    pub fn add(&mut self, check: Check, sc: &mut ScopeContext) {
        let (pass, stop) = match self.logic {
            CheckLogic::All => (check.if_true, check.if_false),
            CheckLogic::Any => (check.if_false, check.if_true),
            CheckLogic::Unknown => return,
        };
        add_findings(&mut sc.known, pass.as_ref());
        let stop = both_findings(stop, self.passed.as_ref());
        self.stopped = common_findings(self.stopped.take(), stop);
        self.passed = both_findings(self.passed.take(), pass.as_ref());
    }

    pub fn finish(self) -> Check {
        match self.logic {
            CheckLogic::All => Check { if_true: self.passed, if_false: self.stopped },
            CheckLogic::Any => Check { if_true: self.stopped, if_false: self.passed },
            CheckLogic::Unknown => Check::default(),
        }
    }
}

/// An event or `on_action` that is fired by script. If that script is a scripted effect, then it is
/// validated when the scopes of the effect's caller are known.
#[derive(Clone, Debug)]
struct Fired {
    trace: ActionOrEvent,
    /// The places in it are still the ones from the script that fires it.
    sc: ScopeContext,
    /// The place in the script that fires it that will be its `root`
    root: Place,
}

/// Used to translate the places in a scripted effect to the ones in its caller.
struct PlaceTranslation<'a> {
    caller: &'a ScopeContext,
    callee: &'a ScopeContext,
    /// The places that were translated already. This way, an object that is unknown to the caller
    /// is the same object everywhere.
    done: BTreeMap<Place, Place>,
}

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

    /// Which object each level of `scope_stack` refers to.
    /// Invariant: `places` and `scope_stack` are the same length.
    places: Vec<Place>,

    /// How many [`Place::Unique`] have been handed out.
    unique_places: usize,

    /// Which object was saved in a `named` entry, for the entries where that is known.
    named_places: BTreeMap<usize, Place>,

    /// The places that are known to be the `owner` of another place.
    owners: BTreeMap<Place, Place>,

    /// root is always a `ScopeEntry::Scope`
    root: ScopeEntry,

    /// Names of named scopes and local variables; the values are indices into the `named` vector.
    known: KnownNames,
    /// Names of named lists; the values are indices into the `named` vector.
    scope_list_names: TigerHashMap<Text, (usize, Temporary)>,
    /// Names of local variable lists; the values are indices into the `named` vector.
    local_list_names: TigerHashMap<Text, usize>,

    /// Named scope values are `ScopeEntry::Scope` or `ScopeEntry::Named` or `ScopeEntry::Rootref`.
    /// Invariant: there are no cycles in the array via `ScopeEntry::Named` entries.
    /// Invariant: entries are only added, never removed or rearranged.
    /// This is because the indices are used by `ScopeEntry::Named` values throughout this `ScopeContext`.
    named: Vec<ScopeEntry>,

    /// Same indices as `named`, is a token iff the named scope is expected to be set on entry to the current scope context.
    /// Invariant: `named` and `is_input` are the same length.
    is_input: Vec<Option<Token>>,

    /// The named scopes and local variables that must be set on entry to the current scope context,
    /// even if the script saves something else in them later. The values are the indices of the
    /// `named` entries for the values they have on entry.
    inputs: Facts,

    /// Indices of the `named` entries that are only known because the script checked that they
    /// exist. They are available only where that check has passed.
    checked: TigerHashSet<usize>,

    /// What the most recently validated trigger says about the existence of names.
    check: Check,

    /// If this is the body of a scripted effect, the events and `on_actions` that it fires.
    fired: Vec<Fired>,

    /// If this is the body of a scripted effect, the objects that it uses or stores without checking
    /// that they are alive.
    needed_alive: Vec<AliveNeed>,

    /// Where the script saved a named scope, set a local variable, or added to a local variable list,
    /// by index into `named`. Entries that were supplied by the game engine or by the caller, or that
    /// are only known because the script checked them, are not here.
    saved_at: TigerHashMap<usize, Token>,

    /// The `named` entries that were saved by a scripted effect or trigger that was called from here,
    /// with what they replaced if that was something else that was saved here.
    callee_saves: TigerHashMap<usize, Option<Overwrite>>,

    /// The `named` entries that were only saved because the script found that the name did not exist.
    /// They never replace anything.
    saved_if_absent: TigerHashSet<usize>,

    /// The `named` entries that were saved in some branches but not in all of them.
    saved_in_some_branches: TigerHashSet<usize>,

    /// The named scopes that were saved inside an iterator that may not have matched anything, by index
    /// into `named`, with the key of that iterator. A check that such a scope is set is recorded as a
    /// link to its [`set_place()`].
    maybe_unset: TigerHashMap<usize, Token>,

    /// The `named` entries from this index on were made by the current block of script, and not by an
    /// earlier one such as the `immediate` of a journal entry.
    block_start: usize,

    /// The `named` entries that were saved by script that may not have been executed, such as the
    /// contents of a `random_` iterator. Normally they are treated as if they are set, but that is
    /// not enough for a [`Contract`](crate::contract::Contract).
    uncertain: TigerHashSet<usize>,

    /// For the `named` entries that replaced another one with the same name, which one that was.
    previous: TigerHashMap<usize, usize>,

    /// If this is the body of a scripted effect, scripted trigger or script value, the names that its
    /// contract requires, with the places that say so.
    required: Vec<((NameKind, Text), Token)>,

    /// For the `named` entries that stand for values saved in different branches, what each of those
    /// values can be.
    alternatives: TigerHashMap<usize, Vec<(Scopes, Reason)>>,

    /// The sets of mutually exclusive branches that are being validated, with the innermost one last.
    branch_points: Vec<BranchPoint>,

    /// How many iterators or `while` loops are we inside of, in this scope context?
    loop_depth: usize,

    /// Inputs that are also saved by this scope context, but in a different branch than the one
    /// that needs them. If the script runs in a loop, an earlier iteration may have saved them.
    sibling_inputs: TigerHashSet<(NameKind, Text)>,

    /// The names that the script checked the existence of before saving them itself. If this is the
    /// body of a scripted effect or trigger, then it knows that its caller may be using them.
    examined: TigerHashSet<(NameKind, Text)>,

    /// Named scopes that were reported as missing from a localization. They are not added to `known`,
    /// so that using them in script is still reported.
    missing_in_text: TigerHashSet<Text>,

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

    /// The first link in the scope chain being evaluated that may lead nowhere. It holds the later ones.
    null_link: Option<NullLink>,

    /// If this is the body of a scripted effect, scripted trigger or script value, the links that it
    /// uses without checking them. Its callers should make sure that they lead somewhere.
    needed_links: Vec<NullLink>,

    /// Does this script run in a situation that hides which links were already checked?
    unknown_guards: bool,

    /// Should this script be allowed to use countries such as `c:GBR` without checking them?
    ignore_country_tags: bool,

    /// A token indicating where this context was created and its named scopes were initialized.
    source: Token,

    /// A history of the actions and events that were triggered on the way from `source` to the
    /// current context.
    traceback: Vec<ActionOrEvent>,
}

/// A point where the script chooses at most one out of several branches, such as an `if`/`else` sequence.
#[derive(Clone, Debug)]
struct BranchPoint {
    /// The names that are known when entering the next branch.
    base: KnownNames,
    /// The names that were known at the end of each branch that has been validated.
    finished: Vec<KnownNames>,
    /// What is known because the conditions of the branches so far were false.
    failed: Option<Findings>,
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

/// How the script can deal with a link that may lead nowhere.
#[derive(Clone, Copy, Debug)]
pub enum NullRemedy<'a> {
    /// Use `?=` after the scope chain.
    QuestionMark,
    /// Check that the link exists before using `target`, which is an argument of the effect or trigger
    /// `key`. It can also be `key` itself.
    Check { key: &'a Token, target: &'a Token, is_trigger: bool },
}

impl NullRemedy<'_> {
    /// Return the fix for `link`, which is a part of the scope chain.
    fn fix(self, link: &Token) -> Option<Fix> {
        match self {
            NullRemedy::QuestionMark => Some(Fix::UseQuestionMark { link: link.to_string() }),
            NullRemedy::Check { key, target, is_trigger } => {
                let start = link.loc.column.checked_sub(target.loc.column)?;
                let start = usize::try_from(start).ok()?;
                let rest = target.as_str().get(start..)?.strip_prefix(link.as_str())?;
                // Check the whole chain if it ends at a variable, because that may not exist either
                let is_whole = rest.rsplit('.').next().is_some_and(is_variable_link);
                let checked = target.as_str().strip_suffix(rest).filter(|_| !is_whole);
                let checked = checked.unwrap_or(target.as_str());
                Some(Fix::Guard(Guard::new(key, target, checked, is_trigger)))
            }
        }
    }
}

/// A use of a link that may lead nowhere, without checking it first.
#[derive(Clone, Debug)]
struct NullLink {
    /// Where the link leads. It's always a [`Place::Link`].
    place: Place,
    /// The possible types of the scope that the link is used on
    from: Scopes,
    /// If the chain of links starts at a name that came from the caller, this is that name.
    name: Option<(NameKind, Text)>,
    /// Names that the script found not to exist before it used the link. If the caller does have one
    /// of them, then the link is not used.
    absent: Vec<(NameKind, Text)>,
    /// The link in the script
    token: Token,
    fix: Option<Fix>,
    /// Is the result only stored, for example in a variable? The game does not log an error for that.
    is_stored: bool,
    /// Does the game log an error for this on the right-hand side of a comparison? That depends on the
    /// link and on the ones that follow it in the scope chain.
    is_needed_on_right: bool,
    /// Links that were followed from here and that may lead nowhere too. They only matter if this link
    /// turns out to lead somewhere.
    later: Vec<NullLink>,
}

impl NullLink {
    /// Add a link that comes after all the others in the scope chain.
    fn append(&mut self, link: NullLink) {
        match self.later.last_mut() {
            Some(later) => later.append(link),
            None => self.later.push(link),
        }
    }

    /// Call `f` on this link and then on all the later ones.
    fn update(&mut self, f: &mut dyn FnMut(&mut NullLink)) {
        f(self);
        for later in &mut self.later {
            later.update(f);
        }
    }

    /// Add this link to `links`, unless one of those is already needed whenever this one is. In that
    /// case only add the later links to that one.
    fn add_to(self, links: &mut Vec<NullLink>) {
        let covering = links.iter_mut().find(|needed| {
            needed.place == self.place
                && needed.is_stored == self.is_stored
                && needed.absent.iter().all(|name| self.absent.contains(name))
        });
        if let Some(covering) = covering {
            for later in self.later {
                later.add_to(&mut covering.later);
            }
        } else {
            links.push(self);
        }
    }
}

/// A place where a scripted effect uses an object that its caller may have annexed or killed.
#[derive(Clone, Debug)]
struct AliveNeed {
    place: Place,
    /// If the place starts at a name that came from the caller, this is that name.
    name: Option<(NameKind, Text)>,
    /// Names that the script found not to exist before it used the object. If the caller does have
    /// one of them, then the object is not used.
    absent: Vec<(NameKind, Text)>,
    /// The effect that is used on the object, or the target that is stored
    token: Token,
    is_stored: bool,
}

/// A named scope or local variable that was replaced by a scripted effect or trigger.
#[derive(Clone, Debug)]
struct Overwrite {
    /// Where the caller saved it
    saved: Token,
    /// Where the callee saved something else
    replaced: Token,
    call: Token,
}

/// Information about a temporarily suspended scope-building operation.
/// This is used in constructs like `squared_distance(prev.capital_province)`,
/// where the builder scope opened by `squared_distance` needs to be preserved
/// while `prev.capital_province` is evaluated in the original scope.
pub struct StashedBuilder {
    this: ScopeEntry,
    place: Place,
    null_link: Option<NullLink>,
}

/// The essential characteristics of a `ScopeContext` for the purpose of deciding whether an event
/// has already been evaluated with a similar-enough `ScopeContext`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Signature {
    /// Where the chain of events started, and where the latest one was fired. These are included so
    /// that a problem is reported for every caller, and not just for the first one to be validated.
    origin: Loc,
    fired_at: Option<Loc>,
    root: Scopes,
    // these are all sorted
    scope_names: Vec<(Text, Scopes)>,
    scope_list_names: Vec<(Text, Scopes)>,
    local_names: Vec<(Text, Scopes)>,
    local_list_names: Vec<(Text, Scopes)>,
    /// The links that the caller checked, and whether there may be others
    links: Vec<String>,
    /// The objects that were annexed or killed
    dead: Vec<String>,
    /// The named scopes that may not be set
    unset: Vec<Text>,
    unknown_guards: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Temporary {
    No,
    Yes,
    Wiped,
    /// The script cleared the scope or removed the local variable.
    Cleared,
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
            places: vec![Place::Root],
            unique_places: 0,
            named_places: BTreeMap::default(),
            owners: BTreeMap::default(),
            root: ScopeEntry::Scope(root, Reason::Builtin(token.clone())),
            known: KnownNames::default(),
            scope_list_names: TigerHashMap::default(),
            local_list_names: TigerHashMap::default(),
            named: Vec::new(),
            is_input: Vec::new(),
            saved_at: TigerHashMap::default(),
            alternatives: TigerHashMap::default(),
            branch_points: Vec::new(),
            loop_depth: 0,
            inputs: Facts::default(),
            checked: TigerHashSet::default(),
            check: Check::default(),
            fired: Vec::new(),
            sibling_inputs: TigerHashSet::default(),
            examined: TigerHashSet::default(),
            missing_in_text: TigerHashSet::default(),
            is_builder: false,
            is_unrooted: false,
            prev_levels: 0,
            strict_scopes: true,
            scripted_body: false,
            scripted_body_call: None,
            no_warn: false,
            null_link: None,
            needed_links: Vec::new(),
            needed_alive: Vec::new(),
            callee_saves: TigerHashMap::default(),
            saved_if_absent: TigerHashSet::default(),
            saved_in_some_branches: TigerHashSet::default(),
            maybe_unset: TigerHashMap::default(),
            block_start: 0,
            uncertain: TigerHashSet::default(),
            previous: TigerHashMap::default(),
            required: Vec::new(),
            unknown_guards: false,
            ignore_country_tags: false,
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
            places: vec![Place::Caller],
            unique_places: 0,
            named_places: BTreeMap::default(),
            owners: BTreeMap::default(),
            root: ScopeEntry::Scope(Scopes::all(), Reason::Token(token.clone())),
            needed_alive: Vec::new(),
            callee_saves: TigerHashMap::default(),
            saved_if_absent: TigerHashSet::default(),
            saved_in_some_branches: TigerHashSet::default(),
            maybe_unset: TigerHashMap::default(),
            block_start: 0,
            uncertain: TigerHashSet::default(),
            previous: TigerHashMap::default(),
            required: Vec::new(),
            known: KnownNames::default(),
            scope_list_names: TigerHashMap::default(),
            local_list_names: TigerHashMap::default(),
            named: Vec::new(),
            is_input: Vec::new(),
            saved_at: TigerHashMap::default(),
            alternatives: TigerHashMap::default(),
            branch_points: Vec::new(),
            loop_depth: 0,
            inputs: Facts::default(),
            checked: TigerHashSet::default(),
            check: Check::default(),
            fired: Vec::new(),
            sibling_inputs: TigerHashSet::default(),
            examined: TigerHashSet::default(),
            missing_in_text: TigerHashSet::default(),
            is_builder: false,
            is_unrooted: true,
            prev_levels: 0,
            strict_scopes: true,
            null_link: None,
            needed_links: Vec::new(),
            unknown_guards: false,
            ignore_country_tags: false,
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

    /// Helper function for [`Self::fire()`]. Return something that is fired from the current scope.
    fn root_for(&self, trace: ActionOrEvent, data: &Everything) -> Fired {
        let mut new_sc = self.clone();
        new_sc.unlink_root();
        let (scopes, reason) = new_sc.scopes_reason(data);
        new_sc.root = ScopeEntry::Scope(scopes, reason.clone());
        new_sc.reset_levels();
        new_sc.traceback.push(trace.clone());
        new_sc.wipe_temporaries();
        Fired { trace, sc: new_sc, root: self.this_place() }
    }

    /// Make the named scopes that refer to `root` independent of it.
    fn unlink_root(&mut self) {
        for named in &mut self.named {
            if matches!(named, ScopeEntry::Rootref) {
                *named = self.root.clone();
            }
        }
    }

    /// Prepare the places for `this` becoming the new `root`.
    fn rebase_places(&mut self, this: &Place) {
        let old_root = self.unique_place();
        for place in self.named_places.values_mut() {
            *place = place.rebase(this, &old_root);
        }
        if let Place::Named(idx) = this {
            self.named_places.insert(*idx, Place::Root);
        }
        let owners = std::mem::take(&mut self.owners);
        self.owners = owners
            .into_iter()
            .map(|(place, owner)| (place.rebase(this, &old_root), owner.rebase(this, &old_root)))
            .collect();
        let links = std::mem::take(&mut self.known.links);
        self.known.links =
            links.into_iter().map(|(place, idx)| (place.rebase(this, &old_root), idx)).collect();
        let cleared = std::mem::take(&mut self.known.cleared);
        self.known.cleared =
            cleared.into_iter().map(|place| place.rebase(this, &old_root)).collect();
        let dead = std::mem::take(&mut self.known.dead);
        self.known.dead =
            dead.into_iter().map(|(place, token)| (place.rebase(this, &old_root), token)).collect();
    }

    /// Go back to a single scope level that is the same as `root`, outside of any script.
    fn reset_levels(&mut self) {
        self.scope_stack = vec![ScopeEntry::Rootref];
        self.places = vec![Place::Root];
        self.prev_levels = 0;
        self.is_unrooted = false;
        self.scripted_body = false;
        self.branch_points.clear();
        self.loop_depth = 0;
        self.check = Check::default();
        self.fired.clear();
        self.needed_links.clear();
        self.needed_alive.clear();
        self.required.clear();
        self.block_start = self.named.len();
        self.ignore_country_tags = false;
    }

    /// Validate event `event_id` with this scope context, if that is useful.
    pub fn fire_event(&mut self, event_id: &Token, data: &Everything) {
        self.fire(ActionOrEvent::new_event(event_id.clone()), data);
    }

    /// Validate `on_action` `action` with this scope context, if that is useful.
    pub fn fire_action(&mut self, action: &Token, data: &Everything) {
        if self.source != *action {
            self.fire(ActionOrEvent::new_action(action.clone()), data);
        }
    }

    fn fire(&mut self, trace: ActionOrEvent, data: &Everything) {
        if self.no_warn || self.traceback.contains(&trace) {
            return;
        }
        if self.strict_scopes {
            self.root_for(trace, data).validate(data);
        } else if self.scripted_body {
            let fired = self.root_for(trace, data);
            self.fired.push(fired);
        }
    }

    /// Validate the events and `on_actions` fired by the scripted effect that was just called.
    ///
    /// Don't call this while holding a lock on the cache of a scripted effect, because the events
    /// may call the same effect.
    pub fn validate_fired(&mut self, data: &Everything) {
        if self.strict_scopes {
            for fired in std::mem::take(&mut self.fired) {
                fired.validate(data);
            }
        }
    }

    /// Take over the events and `on_actions` fired by the scripted effect with scope context `other`.
    fn adopt_fired(&mut self, other: &ScopeContext, data: &Everything) {
        if !self.strict_scopes && !self.scripted_body {
            return;
        }
        for Fired { trace, sc: other_sc, root } in &other.fired {
            if self.traceback.contains(trace) {
                continue;
            }
            let mut sc = self.clone();
            sc.unlink_root();
            sc.wipe_temporaries();
            let names = sc.adopt_names(other_sc, data);
            let root = sc.adopt_places(self, other_sc, &names, root, data);
            sc.unknown_guards |= other_sc.unknown_guards;
            sc.root = other_sc.root.clone();
            sc.reset_levels();
            sc.traceback.extend(other_sc.traceback.iter().cloned());
            self.fired.push(Fired { trace: trace.clone(), sc, root });
        }
    }

    /// Take over what is known about places from the scripted effect with scope context `callee`.
    /// `self` starts out as a copy of `caller`, and `names` is the result of
    /// [`Self::adopt_names()`]. Return the equivalent of the place `root` in the effect.
    fn adopt_places(
        &mut self,
        caller: &ScopeContext,
        callee: &ScopeContext,
        names: &[(usize, usize)],
        root: &Place,
        data: &Everything,
    ) -> Place {
        let done = names.iter().map(|&(oidx, idx)| (Place::Named(oidx), Place::Named(idx)));
        let mut translation = PlaceTranslation { caller, callee, done: done.collect() };
        for (place, owner) in &callee.owners {
            let place = self.translate_place(place, &mut translation, data);
            let owner = self.translate_place(owner, &mut translation, data);
            self.owners.insert(place, owner);
        }
        for &(oidx, idx) in names {
            if let Some(place) = callee.named_places.get(&oidx) {
                let place = self.translate_place(place, &mut translation, data);
                self.named_places.insert(idx, place);
            }
        }
        for place in &callee.known.cleared {
            let is_found_by_callee = matches!(place.base(), Place::Unique(_) | Place::Outside(_));
            let place = self.translate_place(place, &mut translation, data);
            if is_found_by_callee {
                // Its scope type is not known anymore, so anything could be the same object
                self.clear_exact_place(place);
            } else {
                self.clear_place(place, data);
            }
        }
        for (place, &oidx) in &callee.known.links {
            let place = self.translate_place(place, &mut translation, data);
            let (_, reason) = callee.resolve_named(oidx, data);
            if !callee.checked.contains(&oidx) {
                self.forget_dead(&place);
            }
            let idx = self.link_index(&place, reason.token());
            self.known.links.insert(place, idx);
        }
        for (place, token) in &callee.known.dead {
            let place = self.translate_place(place, &mut translation, data);
            self.known.dead.insert(place, token.clone());
        }
        self.translate_place(root, &mut translation, data)
    }

    /// Return our equivalent of a `place` in the callee. Unlike [`Self::adopt_place()`], this makes
    /// a new place for an object that the caller doesn't know.
    fn translate_place(
        &mut self,
        place: &Place,
        translation: &mut PlaceTranslation,
        data: &Everything,
    ) -> Place {
        if let Some(ours) = translation.done.get(place) {
            return ours.clone();
        }
        let ours = match place {
            Place::Root | Place::Global => place.clone(),
            Place::Caller => translation.caller.this_place(),
            Place::Unique(_) | Place::Outside(_) => self.unique_place(),
            Place::Named(oidx) => {
                let ours = translation.caller.place_of_input(translation.callee, *oidx);
                ours.unwrap_or_else(|| self.unique_place())
            }
            Place::Link(link) => {
                let base = self.translate_place(&link.0, translation, data);
                // The callee may not have known that this is a country, which is its own owner
                if link.1.as_str() == "owner" && self.place_scopes(&base, data) == Scopes::Country {
                    base
                } else {
                    self.follow_link(base, &link.1)
                }
            }
        };
        translation.done.insert(place.clone(), ours.clone());
        ours
    }

    /// If the entry at `oidx` in the scope context of `callee` is a name that came from us, then
    /// return its place here.
    fn place_of_input(&self, callee: &ScopeContext, oidx: usize) -> Option<Place> {
        let input = callee.inputs.iter().find(|(_, idx)| **idx == oidx).map(|(key, _)| key.clone());
        let (kind, name) = input.or_else(|| callee.name_from_caller(&Place::Named(oidx)))?;
        let (idx, temp) = self.known.find(kind, &name)?;
        (temp != Temporary::Wiped).then(|| self.named_place(idx))
    }

    /// Take over the names from `other` that it didn't get from its caller. Return the indices of
    /// their `named` entries in `other` and here.
    #[allow(clippy::indexing_slicing)] // invariant guarantees no panic
    fn adopt_names(&mut self, other: &ScopeContext, data: &Everything) -> Vec<(usize, usize)> {
        let mut adopted = Vec::new();
        for kind in [NameKind::Scope, NameKind::Local] {
            for (name, &(oidx, temp)) in other.known.get(kind) {
                let checked = other.checked.contains(&oidx);
                if other.is_input[oidx].is_some()
                    || (checked && self.known.find(kind, name).is_some())
                {
                    continue;
                }
                let (scopes, reason) = other.resolve_named(oidx, data);
                let entry = ScopeEntry::Scope(scopes, reason.clone());
                let saved_at = other.saved_at.get(&oidx).cloned();
                let is_unset = self.is_left_unset_by(other, kind, name, oidx);
                let idx = self.bind_name(kind, name.clone(), entry, temp, saved_at);
                if let Some(iterator) = is_unset {
                    self.mark_unset(name, idx, iterator);
                }
                if other.uncertain.contains(&oidx) {
                    self.mark_uncertain(idx, idx);
                }
                adopted.push((oidx, idx));
                if checked {
                    self.checked.insert(idx);
                }
            }
        }
        for (name, &(oidx, temp)) in &other.scope_list_names {
            if other.is_input[oidx].is_none() {
                let (scopes, reason) = other.resolve_named(oidx, data);
                self.scope_list_names.insert(name.clone(), (self.named.len(), temp));
                self.named.push(ScopeEntry::Scope(scopes, reason.clone()));
                self.is_input.push(None);
            }
        }
        for (name, &oidx) in &other.local_list_names {
            if other.is_input[oidx].is_none() {
                let (scopes, reason) = other.resolve_named(oidx, data);
                self.local_list_names.insert(name.clone(), self.named.len());
                self.named.push(ScopeEntry::Scope(scopes, reason.clone()));
                self.is_input.push(None);
            }
        }
        adopted
    }

    pub fn wipe_temporaries(&mut self) {
        for (_, t) in self.known.scopes.values_mut() {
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

    /// Make a name refer to a new entry in `named`, and return the index of that entry.
    ///
    /// The previous entry, if any, is left alone because other branches may still refer to it.
    /// `saved_at` is the place in the script where the scope was saved, if it was saved by script.
    #[doc(hidden)]
    fn bind_name(
        &mut self,
        kind: NameKind,
        name: Text,
        entry: ScopeEntry,
        temp: Temporary,
        saved_at: Option<Token>,
    ) -> usize {
        let idx = self.named.len();
        if self.known.absent.remove(&(kind, name.clone())).is_some() {
            self.saved_if_absent.insert(idx);
        }
        if let Some(&(old, old_temp)) = self.known.get(kind).get(&name)
            && old_temp != Temporary::Cleared
        {
            self.previous.insert(idx, old);
        }
        self.known.get_mut(kind).insert(name, (idx, temp));
        self.named.push(entry);
        self.is_input.push(None);
        if let Some(token) = saved_at {
            self.saved_at.insert(idx, token);
        }
        idx
    }

    /// Make a name known that the script uses without having saved it. `token` is where it's used.
    #[doc(hidden)]
    fn bind_input(&mut self, kind: NameKind, name: &Text, token: &Token) -> usize {
        let entry = ScopeEntry::Scope(Scopes::all(), Reason::Token(token.clone()));
        let is_sibling = self.saved_in_other_branch(kind, name).is_some();
        let idx = self.bind_name(kind, name.clone(), entry, Temporary::No, None);
        self.is_input[idx] = Some(token.clone());
        self.inputs.entry((kind, name.clone())).or_insert(idx);
        if is_sibling {
            self.sibling_inputs.insert((kind, name.clone()));
        }
        idx
    }

    /// Declare that this `ScopeContext` contains a named scope of the given name and type,
    /// supplied by the game engine.
    ///
    /// The associated `token` will be used in error reports related to this named scope.
    pub fn define_name<N: Into<Text>, T: Into<Token>>(
        &mut self,
        name: N,
        scopes: Scopes,
        token: T,
    ) {
        let entry = ScopeEntry::Scope(scopes, Reason::Builtin(token.into()));
        self.bind_name(NameKind::Scope, name.into(), entry, Temporary::No, None);
    }

    /// Declare that this `ScopeContext` contains a named scope of the given name and type,
    /// *not* supplied by the game engine but deduced from script.
    ///
    /// The associated `token` will be used in error reports related to this named scope.
    /// The token should reflect why we think the named scope has the scope type it has.
    pub fn define_name_token<N: Into<Text>, T: Into<Token>>(
        &mut self,
        name: N,
        scopes: Scopes,
        token: T,
        temp: Temporary,
    ) {
        let token = token.into();
        let entry = ScopeEntry::Scope(scopes, Reason::Token(token.clone()));
        self.bind_name(NameKind::Scope, name.into(), entry, temp, Some(token));
    }

    /// Start validating a set of mutually exclusive branches, and enter the first one.
    ///
    /// Call [`Self::next_branch()`] between branches and [`Self::finish_branches()`] at the end.
    pub fn start_branches(&mut self) {
        self.branch_points.push(BranchPoint {
            base: self.known.clone(),
            finished: Vec::new(),
            failed: Some(Findings::default()),
            in_loop: self.loop_depth > 0,
        });
        self.check = Check::default();
    }

    /// Declare that the condition of the current branch has been validated and its body comes next.
    ///
    /// The names that are saved in the condition are also available in the later branches, but the
    /// names that it only checked are not. If `in_order` is true, then the later branches are tried
    /// only if this condition is false.
    pub fn branch_condition_done(&mut self, in_order: bool) {
        let check = self.take_check();
        let Some(point) = self.branch_points.last_mut() else {
            return;
        };
        let mut base = self.known.clone();
        for kind in [NameKind::Scope, NameKind::Local] {
            let old = point.base.get(kind);
            base.get_mut(kind).retain(|name, (idx, _)| {
                !self.checked.contains(idx) || old.get(name).is_some_and(|(old, _)| old == idx)
            });
        }
        base.absent.retain(|key, _| point.base.absent.contains_key(key));
        base.links.clone_from(&point.base.links);
        if in_order {
            add_findings(&mut base, check.if_false.as_ref());
            point.failed = both_findings(point.failed.take(), check.if_false.as_ref());
        }
        point.base = base;
    }

    /// Return a check that is true if the conditions of the current set of branches so far are false.
    pub fn failed_conditions(&self) -> Check {
        let failed = self.branch_points.last().map_or_else(Default::default, |p| p.failed.clone());
        Check { if_true: failed, if_false: None }
    }

    /// Leave the current branch and enter the next one. The names that were saved in the body of the
    /// current branch will not be available there.
    pub fn next_branch(&mut self) {
        let point = self.branch_points.last_mut().expect("matching start_branches");
        let mut names = point.base.clone();
        for kind in [NameKind::Scope, NameKind::Local] {
            for (name, &(idx, temp)) in self.known.get(kind) {
                if temp != Temporary::Cleared
                    && !self.checked.contains(&idx)
                    && (point.in_loop || !self.saved_at.contains_key(&idx))
                {
                    names.get_mut(kind).entry(name.clone()).or_insert((idx, temp));
                }
            }
        }
        point.finished.push(std::mem::replace(&mut self.known, names));
        self.check = Check::default();
    }

    /// Leave the last branch. A name is considered to be available from here on if it is set at the
    /// end of any of the branches. If it was only checked, it must be available in all of them.
    ///
    /// `exhaustive` is true iff one of the branches is always executed.
    pub fn finish_branches(&mut self, exhaustive: bool, data: &Everything) {
        let point = self.branch_points.pop().expect("matching start_branches");
        let mut outcomes = point.finished;
        outcomes.push(std::mem::take(&mut self.known));
        if !exhaustive {
            outcomes.push(point.base);
        }
        let mut absent = outcomes.first().map(|names| names.absent.clone()).unwrap_or_default();
        absent.retain(|key, _| outcomes.iter().all(|names| names.absent.contains_key(key)));
        self.known.absent = absent;
        let mut links = outcomes.first().map(|names| names.links.clone()).unwrap_or_default();
        links.retain(|place, _| outcomes.iter().all(|names| names.links.contains_key(place)));
        self.known.links = links;
        self.known.cleared =
            outcomes.iter().flat_map(|names| names.cleared.iter().cloned()).collect();
        let mut dead = outcomes.first().map(|names| names.dead.clone()).unwrap_or_default();
        dead.retain(|place, _| outcomes.iter().all(|names| names.dead.contains_key(place)));
        self.known.dead = dead;
        for kind in [NameKind::Scope, NameKind::Local] {
            let mut bindings: TigerHashMap<Text, Vec<(usize, Temporary)>> = TigerHashMap::default();
            for (name, &binding) in outcomes.iter().flat_map(|names| names.get(kind)) {
                bindings.entry(name.clone()).or_default().push(binding);
            }
            for (name, bindings) in bindings {
                let is_scope = kind == NameKind::Scope;
                let is_tracked =
                    is_scope && bindings.iter().any(|(idx, _)| self.maybe_unset.contains_key(idx));
                let unset_by = outcomes
                    .iter()
                    .filter(|_| is_tracked)
                    .find_map(|names| names.unset_by(&name, &self.maybe_unset))
                    .cloned();
                if let Some((mut idx, temp)) = self.join_bindings(bindings, outcomes.len(), data) {
                    if let Some(iterator) = unset_by {
                        if !self.maybe_unset.contains_key(&idx) {
                            // The entry may also be in use where the name is certain to be set
                            idx = self.copy_named(idx);
                        }
                        self.mark_unset(&name, idx, iterator);
                    } else if self.maybe_unset.contains_key(&idx) {
                        // Each of the branches either saved it or checked it
                        let entry = self.named[idx].clone();
                        let set_idx = self.add_entry(entry);
                        self.known.links.insert(set_place(&name), set_idx);
                    }
                    self.known.get_mut(kind).insert(name, (idx, temp));
                }
            }
        }
        self.check = Check::default();
    }

    /// Return the binding for a name that had `bindings` at the end of some out of `outcomes`
    /// branches, or `None` if it should be considered unknown.
    #[doc(hidden)]
    fn join_bindings(
        &mut self,
        mut bindings: Vec<(usize, Temporary)>,
        outcomes: usize,
        data: &Everything,
    ) -> Option<(usize, Temporary)> {
        if bindings.iter().all(|(_, temp)| *temp == Temporary::Cleared) {
            return (bindings.len() == outcomes).then(|| bindings[0]);
        }
        bindings.retain(|(_, temp)| *temp != Temporary::Cleared);
        if bindings.len() < outcomes && bindings.iter().all(|(idx, _)| self.checked.contains(idx)) {
            return None;
        }
        if bindings.iter().any(|(_, temp)| *temp != Temporary::Wiped) {
            bindings.retain(|(_, temp)| *temp != Temporary::Wiped);
        }
        let temp = if bindings.iter().any(|(_, temp)| *temp == Temporary::No) {
            Temporary::No
        } else {
            bindings[0].1
        };
        let is_partial = bindings.len() < outcomes;
        let mut indices: Vec<usize> = bindings.into_iter().map(|(idx, _)| idx).collect();
        indices.sort_unstable();
        indices.dedup();
        let joined = self.join_named(&indices, data);
        if is_partial || indices.iter().any(|idx| self.saved_in_some_branches.contains(idx)) {
            self.saved_in_some_branches.insert(joined);
        }
        // In the branches where the name was only checked, it still has the value from the caller
        let is_absent = |idx: &usize| self.saved_if_absent.contains(idx);
        if indices.iter().any(is_absent)
            && indices.iter().all(|idx| is_absent(idx) || self.checked.contains(idx))
        {
            self.saved_if_absent.insert(joined);
        }
        if joined != indices[0] {
            self.previous.entry(joined).or_insert(indices[0]);
        }
        // If the name was saved where it was found to be absent, then it's set in the other branches
        let if_absent: Vec<_> =
            indices.iter().filter(|idx| self.saved_if_absent.contains(idx)).collect();
        let is_uncertain = if if_absent.is_empty() {
            is_partial || indices.iter().any(|&idx| self.may_be_unset(idx))
        } else {
            if_absent.iter().any(|idx| self.uncertain.contains(idx))
        };
        if is_uncertain {
            self.uncertain.insert(joined);
        }
        Some((joined, temp))
    }

    /// Make a new `named` entry that refers to the same object as the one at `idx`.
    #[doc(hidden)]
    fn copy_named(&mut self, idx: usize) -> usize {
        let copy = self.add_entry(ScopeEntry::Named(idx));
        self.named_places.insert(copy, self.named_place(idx));
        if let Some(token) = self.saved_at.get(&idx).cloned() {
            self.saved_at.insert(copy, token);
        }
        self.previous.insert(copy, idx);
        if self.may_be_unset(idx) {
            self.uncertain.insert(copy);
        }
        copy
    }
    /// Return the index of a `named` entry that can stand for any of the entries in `indices`.
    /// `indices` must not be empty.
    #[doc(hidden)]
    #[allow(clippy::indexing_slicing)]
    fn join_named(&mut self, indices: &[usize], data: &Everything) -> usize {
        let origin = self.named_origin(indices[0]);
        if indices.iter().all(|&idx| self.named_origin(idx) == origin) {
            // Prefer an entry that was set over one that was only checked.
            let set = indices.iter().copied().find(|idx| !self.checked.contains(idx));
            return set.unwrap_or(indices[0]);
        }

        let mut scopes = Scopes::empty();
        let mut alternatives = Vec::new();
        for &idx in indices {
            let (s, reason) = self.resolve_named(idx, data);
            scopes |= s;
            if let Some(earlier) = self.alternatives.get(&idx) {
                alternatives.extend(earlier.iter().cloned());
            } else if !self.checked.contains(&idx) {
                alternatives.push((s, reason.clone()));
            }
        }
        let last = indices[indices.len() - 1];
        let reason = self.resolve_named(last, data).1.clone();
        let saved_at = indices.iter().rev().find_map(|idx| self.saved_at.get(idx)).cloned();

        let joined = self.named.len();
        self.named.push(ScopeEntry::Scope(scopes, reason));
        self.is_input.push(None);
        self.alternatives.insert(joined, alternatives);
        if let Some(token) = saved_at {
            self.saved_at.insert(joined, token);
        }
        if indices.iter().all(|idx| self.checked.contains(idx)) {
            self.checked.insert(joined);
        }
        let callee_saves: Vec<_> =
            indices.iter().filter_map(|idx| self.callee_saves.get(idx)).cloned().collect();
        if !callee_saves.is_empty() {
            let overwrite = callee_saves.into_iter().flatten().next();
            self.callee_saves.insert(joined, overwrite);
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

    /// If a name was saved in a branch that excludes the current one, return the place where it was
    /// saved.
    #[doc(hidden)]
    fn saved_in_other_branch(&self, kind: NameKind, name: &Text) -> Option<&Token> {
        self.branch_points
            .iter()
            .rev()
            .flat_map(|point| &point.finished)
            .find_map(|names| names.find(kind, name).and_then(|(idx, _)| self.saved_at.get(&idx)))
    }

    /// Declare that the script being validated next may be executed repeatedly.
    pub fn enter_loop(&mut self) {
        self.loop_depth += 1;
    }

    /// Leave the loop entered with [`Self::enter_loop()`].
    pub fn exit_loop(&mut self) {
        self.loop_depth -= 1;
    }

    /// Return the result of the last trigger, and start over for the next one.
    pub fn take_check(&mut self) -> Check {
        std::mem::take(&mut self.check)
    }

    /// Set what is known from the trigger that was just validated.
    pub fn set_check(&mut self, check: Check) {
        self.check = check;
    }

    /// Continue on the assumption that the names that must exist for the trigger that was just
    /// validated to be true, do exist.
    pub fn assume_check(&mut self) {
        if let Some(findings) = &self.check.if_true {
            add_existing(&mut self.known, &findings.exists);
            add_links(&mut self.known, &findings.links);
        }
    }

    /// Continue on the assumption that the trigger that was just validated is true. Unlike
    /// [`Self::assume_check()`], this includes the names that must not exist for that.
    pub fn assume_true(&mut self) {
        add_findings(&mut self.known, self.check.if_true.as_ref());
    }

    /// Return a value to pass to [`Self::forget_checks()`].
    pub fn checkpoint(&self) -> usize {
        self.named.len()
    }

    /// Forget what is only known from checks since `checkpoint`.
    pub fn forget_checks(&mut self, checkpoint: usize) {
        if self.named.len() == checkpoint {
            // Every check adds an entry to `named`, so there were none
            return;
        }
        for kind in [NameKind::Scope, NameKind::Local] {
            let checked = &self.checked;
            self.known
                .get_mut(kind)
                .retain(|_, (idx, _)| *idx < checkpoint || !checked.contains(idx));
        }
        self.known.absent.retain(|_, idx| *idx < checkpoint);
        self.known.links.retain(|_, idx| *idx < checkpoint || !self.checked.contains(idx));
    }

    /// Take over what is known from the scripted trigger with scope context `other`.
    pub fn adopt_check(&mut self, other: &ScopeContext, data: &Everything) {
        let if_true = self.adopt_findings(other, other.check.if_true.as_ref(), data);
        let if_false = self.adopt_findings(other, other.check.if_false.as_ref(), data);
        self.check = Check { if_true, if_false };
    }

    #[doc(hidden)]
    fn adopt_findings(
        &mut self,
        other: &ScopeContext,
        findings: Option<&Findings>,
        data: &Everything,
    ) -> Option<Findings> {
        let findings = findings?;
        let mut ours = Findings::default();
        for ((kind, name), &oidx) in &findings.exists {
            if let Some((idx, _)) = self.known.find(*kind, name) {
                let (_, reason) = other.resolve_named(oidx, data);
                let mut places = vec![Self::is_set_place(idx)];
                if self.maybe_unset.contains_key(&idx) {
                    places.push(set_place(name));
                }
                for place in places {
                    let link = self.link_index(&place, reason.token());
                    ours.links.insert(place, link);
                }
            } else {
                let (scopes, reason) = other.resolve_named(oidx, data);
                let idx = self.add_entry(ScopeEntry::Scope(scopes, reason.clone()));
                self.checked.insert(idx);
                ours.exists.insert((*kind, name.clone()), idx);
            }
        }
        for (key, &oidx) in &findings.absent {
            let (scopes, reason) = other.resolve_named(oidx, data);
            let idx = self.add_entry(ScopeEntry::Scope(scopes, reason.clone()));
            ours.absent.insert(key.clone(), idx);
        }
        for (place, &oidx) in &findings.links {
            let adopt_name = |oidx: usize| self.adopt_checked_name(other, oidx, findings, &ours);
            if let Some(place) = self.adopt_place(place, &adopt_name, data)
                && matches!(place, Place::Link(_))
            {
                let (_, reason) = other.resolve_named(oidx, data);
                let idx = self.link_index(&place, reason.token());
                ours.links.insert(place, idx);
            }
        }
        Some(ours)
    }

    /// Return our equivalent of a `place` in a scripted effect, scripted trigger or script value
    /// that was called from here, if there is one. `adopt_name` does the same for the index of a
    /// name in the scope context of the callee.
    #[doc(hidden)]
    fn adopt_place(
        &self,
        place: &Place,
        adopt_name: &dyn Fn(usize) -> Option<Place>,
        data: &Everything,
    ) -> Option<Place> {
        match place {
            Place::Root | Place::Global => Some(place.clone()),
            Place::Caller => Some(self.this_place()),
            Place::Unique(_) | Place::Outside(_) => None,
            Place::Named(oidx) => adopt_name(*oidx),
            Place::Link(link) => {
                let (base, name) = &**link;
                let base = self.adopt_place(base, adopt_name, data)?;
                // The callee may not have known that this is a country, which is its own owner
                if name.as_str() == "owner" && self.place_scopes(&base, data) == Scopes::Country {
                    return Some(base);
                }
                Some(self.follow_link(base, name))
            }
        }
    }

    /// Return our equivalent of the name at index `oidx` in the scripted trigger with scope context
    /// `other`, if there is one. `findings` are from that trigger, and `ours` are the names adopted
    /// from them.
    #[doc(hidden)]
    fn adopt_checked_name(
        &self,
        other: &ScopeContext,
        oidx: usize,
        findings: &Findings,
        ours: &Findings,
    ) -> Option<Place> {
        let mut names = findings.exists.iter().chain(&other.inputs);
        let (key, _) = names.find(|(_, idx)| **idx == oidx)?;
        let (kind, name) = key;
        if other.known.get(*kind).get(name).is_some_and(|(idx, _)| *idx != oidx) {
            // The trigger saved something else under this name later
            return None;
        }
        let known = self.known.find(*kind, name).map(|(idx, _)| idx);
        known.or_else(|| ours.exists.get(key).copied()).map(|idx| self.named_place(idx))
    }

    /// Return the possible scope types of the object at `place`, or all of them if it's not known.
    #[doc(hidden)]
    fn place_scopes(&self, place: &Place, data: &Everything) -> Scopes {
        if let Some(level) = self.places.iter().rposition(|p| p == place) {
            return self.scopes_reason_backref(self.places.len() - level, data).0;
        }
        match place {
            Place::Root => self.resolve_root().0,
            Place::Named(idx) => self.resolve_named(*idx, data).0,
            _ => Scopes::all(),
        }
    }

    /// Add an entry to `named` that no name refers to yet, and return its index.
    #[doc(hidden)]
    fn add_entry(&mut self, entry: ScopeEntry) -> usize {
        self.named.push(entry);
        self.is_input.push(None);
        self.named.len() - 1
    }

    /// This is called when the trigger being validated is false only if `scope:name` is not set.
    pub fn false_if_no_scope(&mut self, name: &Token) {
        self.false_if_absent(NameKind::Scope, name);
    }

    /// This is called when the trigger being validated is false only if `local_var:name` is not set.
    pub fn false_if_no_local(&mut self, name: &Token) {
        self.false_if_absent(NameKind::Local, name);
    }

    #[doc(hidden)]
    fn false_if_absent(&mut self, kind: NameKind, name: &Token) {
        let idx = self.add_entry(ScopeEntry::Scope(Scopes::all(), Reason::Token(name.clone())));
        if let Some(findings) = &mut self.check.if_false {
            findings.absent.insert((kind, name.text().clone()), idx);
        }
    }

    /// If the script checked that a name does not exist here, return the place where it did.
    #[doc(hidden)]
    #[allow(clippy::indexing_slicing)] // invariant guarantees no panic
    fn absent_at(&self, kind: NameKind, name: &Text) -> Option<&Token> {
        match &self.named[*self.known.absent.get(&(kind, name.clone()))?] {
            ScopeEntry::Scope(_, reason) => Some(reason.token()),
            _ => None,
        }
    }

    /// This is called when the script does `clear_saved_scope = name`.
    pub fn clear_scope(&mut self, name: &Token) {
        self.clear_name(NameKind::Scope, name);
    }

    /// This is called when the script does `remove_local_variable = name`.
    pub fn clear_local(&mut self, name: &Token) {
        self.clear_name(NameKind::Local, name);
    }

    #[doc(hidden)]
    fn clear_name(&mut self, kind: NameKind, name: &Token) {
        let entry = ScopeEntry::Scope(Scopes::all(), Reason::Token(name.clone()));
        let saved_at = Some(name.clone());
        self.bind_name(kind, name.text().clone(), entry, Temporary::Cleared, saved_at);
    }

    /// If the script cleared a name, return the place where it did.
    #[doc(hidden)]
    fn cleared_at(&self, kind: NameKind, name: &str) -> Option<&Token> {
        match self.known.get(kind).get(name) {
            Some((idx, Temporary::Cleared)) => self.saved_at.get(idx),
            _ => None,
        }
    }

    /// Look up a named scope and return its scope types if it's known.
    ///
    /// Callers should probably check [`Self::is_strict()`] as well.
    pub fn is_name_defined<N: Into<Text>>(&mut self, name: N, data: &Everything) -> Option<Scopes> {
        if let Some((idx, temp)) = self.known.find(NameKind::Scope, &name.into()) {
            if temp == Temporary::Wiped {
                None
            } else {
                #[allow(clippy::indexing_slicing)] // invariant guarantees no panic
                Some(match &self.named[idx] {
                    ScopeEntry::Scope(s, _) => *s,
                    ScopeEntry::Backref(_) => unreachable!(),
                    ScopeEntry::Rootref => self.resolve_root().0,
                    ScopeEntry::Named(idx) => self.resolve_named(*idx, data).0,
                    ScopeEntry::Variable(var, _) => data.variables.scopes(var),
                })
            }
        } else {
            None
        }
    }

    /// This is called when the script does `exists = scope:name`, or uses `scope:name` in a way that
    /// does nothing if it does not exist.
    ///
    /// It records `name` as "known", but with no scope type information. Use
    /// [`Self::forget_checks()`] to end the part of the script that depends on the check.
    pub fn exists_scope<N: Into<Text>, T: Into<Token>>(&mut self, name: N, token: T) {
        self.exists_name(NameKind::Scope, name.into(), &token.into());
    }

    /// This is called when the script does `exists = local_var:name` or `has_local_variable = name`.
    /// It works like [`Self::exists_scope()`].
    pub fn exists_local<N: Into<Text>, T: Into<Token>>(&mut self, name: N, token: T) {
        self.exists_name(NameKind::Local, name.into(), &token.into());
    }

    #[doc(hidden)]
    fn exists_name(&mut self, kind: NameKind, name: Text, token: &Token) {
        let idx = if let Some((idx, _)) = self.known.find(kind, &name) {
            if self.maybe_unset.contains_key(&idx) {
                self.exists_place(&set_place(&name), token);
            }
            idx
        } else {
            let entry = ScopeEntry::Scope(Scopes::all(), Reason::Token(token.clone()));
            let idx = self.bind_name(kind, name.clone(), entry, Temporary::No, None);
            self.checked.insert(idx);
            self.examined.insert((kind, name.clone()));
            idx
        };
        if self.checked.contains(&idx)
            && let Some(findings) = &mut self.check.if_true
        {
            findings.exists.insert((kind, name), idx);
        }
        if self.uncertain.contains(&idx) {
            self.exists_place(&Self::is_set_place(idx), token);
        }
    }

    /// This is called when the script checks that `place` exists, or uses it in a way that does
    /// nothing if it does not exist. That means all the links leading to `place` exist too.
    ///
    /// Use [`Self::forget_checks()`] to end the part of the script that depends on the check.
    pub fn exists_place(&mut self, place: &Place, token: &Token) {
        for link in place.links() {
            let idx = self.link_index(link, token);
            self.known.links.insert(link.clone(), idx);
            if let Some(findings) = &mut self.check.if_true {
                findings.links.insert(link.clone(), idx);
            }
        }
    }

    /// Like [`Self::exists_place()`], for the chain of `links` from `base`.
    pub fn exists_links(&mut self, base: Place, links: &'static str, token: &Token) {
        let place = links.split('.').fold(base, |base, name| self.follow_link(base, &name.into()));
        self.exists_place(&place, token);
    }

    /// Declare that the script being validated next runs in a situation where some links may have
    /// been checked already, but it's not known which ones.
    pub fn set_unknown_guards(&mut self) {
        self.unknown_guards = true;
    }

    /// Declare that the link `name` from `this` leads somewhere from here on, because the script or
    /// the game engine made it so. `token` is the reason.
    pub fn set_link(&mut self, name: &'static str, token: &Token) {
        self.set_link_of(self.this_place(), &name.into(), token);
    }

    /// Like [`Self::set_link()`], but for the link `name` from the named scope `scope`.
    pub fn set_link_of_scope(&mut self, scope: &'static str, name: &'static str, token: &Token) {
        if let Some((idx, _)) = self.known.find(NameKind::Scope, &scope.into()) {
            self.set_link_of(self.named_place(idx), &name.into(), token);
        }
    }

    #[doc(hidden)]
    fn set_link_of(&mut self, base: Place, name: &Text, token: &Token) {
        let place = Place::link(base, name);
        let entry = ScopeEntry::Scope(Scopes::all(), Reason::Token(token.clone()));
        let idx = self.add_entry(entry);
        self.known.cleared.remove(&place);
        self.known.links.insert(place, idx);
    }

    /// Declare that the link `name` from `this` may lead nowhere from here on, even if the script
    /// checked it before.
    pub fn clear_link(&mut self, name: &'static str, data: &Everything) {
        self.clear_place(self.follow_link(self.this_place(), &name.into()), data);
    }

    /// Declare that the links called `name` that led to `this` may lead nowhere from here on.
    pub fn clear_link_to_this(&mut self, name: &'static str, data: &Everything) {
        let this = self.this_place();
        self.forget_links(|sc, _, link| {
            link.last_link().is_some_and(|last| last.as_str() == name)
                && sc.may_be_same(link, &this, data)
        });
        if this.last_link().is_some_and(|last| last.as_str() == name) {
            self.clear_exact_place(this);
        }
    }

    /// Declare that the country `tag`, such as `c:GBR`, may not exist from here on.
    pub fn clear_country_tag(&mut self, tag: &Token) {
        self.clear_exact_place(Place::link(Place::Global, tag.text()));
    }

    /// Declare that the country with this `tag`, such as `GBR`, exists from here on.
    pub fn set_country_tag(&mut self, tag: &Token) {
        self.set_link_of(Place::Global, &format!("c:{tag}").into(), tag);
    }

    /// Declare that `this` is now the country with this `tag`, such as `GBR`. If `this` was reached
    /// through its old tag, then that one does not exist anymore.
    pub fn change_country_tag(&mut self, tag: &Token) {
        let place = self.this_place();
        if matches!(&place, Place::Link(link) if is_country_tag(link.1.as_str())) {
            self.clear_exact_place(place);
        }
        self.set_country_tag(tag);
    }

    /// Take over from `other` which countries such as `c:GBR` exist. `token` is the reason.
    pub fn adopt_country_tags(&mut self, other: &ScopeContext, token: &Token) {
        self.unknown_guards |= other.unknown_guards;
        self.ignore_country_tags |= other.ignore_country_tags;
        for place in other.known.links.keys().filter(|place| *place.base() == Place::Global) {
            let entry = ScopeEntry::Scope(Scopes::all(), Reason::Token(token.clone()));
            let idx = self.add_entry(entry);
            self.known.links.insert(place.clone(), idx);
        }
    }

    /// Declare that the script being validated next may use countries such as `c:GBR` without
    /// checking them. This does not apply to the events that it fires.
    pub fn ignore_country_tags(&mut self) {
        self.ignore_country_tags = true;
    }

    /// If the scope chain `target` starts with a country such as `c:GBR`, then return that part.
    #[doc(hidden)]
    fn country_tag_in(target: &Token) -> Option<Token> {
        let first = target.split_once('.').map_or_else(|| target.clone(), |(first, _)| first);
        is_country_tag(first.as_str()).then_some(first)
    }

    /// This is called when the game logs an error if `target` starts with a country that does not
    /// exist. Warn if that can happen.
    pub fn need_country_tag(&mut self, target: &Token, remedy: NullRemedy) {
        if self.no_warn || self.unknown_guards || self.ignore_country_tags {
            return;
        }
        let Some(token) = Self::country_tag_in(target) else { return };
        let place = Place::link(Place::Global, token.text());
        if !self.known.links.contains_key(&place) {
            let absent = self.known.absent.keys().cloned().collect();
            let from = Scopes::all();
            let fix = remedy.fix(&token);
            let link = NullLink {
                place,
                from,
                name: None,
                absent,
                token,
                fix,
                is_stored: false,
                is_needed_on_right: true,
                later: Vec::new(),
            };
            self.need_link(link, None);
        }
    }

    /// This is called when the trigger being validated is only true if the country that `target`
    /// starts with exists.
    pub fn exists_country_tag(&mut self, target: &Token) {
        if let Some(token) = Self::country_tag_in(target) {
            self.exists_place(&Place::link(Place::Global, token.text()), &token);
        }
    }

    /// This is called when the script sets the variable `name` of `this`, or the global variable
    /// `name`.
    pub fn set_variable(&mut self, kind: VarKind, name: &Token, data: &Everything) {
        let place = self.variable_place(kind, name.as_str());
        // It may refer to another object now, so forget what was known about the old one.
        // If this is also the variable of an object at another place, then it's still set there.
        self.forget_links(|sc, known, link| {
            (link != known || *link == place) && sc.may_be_same_link(link, &place, data)
        });
        self.known.cleared.remove(&place);
        let entry = ScopeEntry::Scope(Scopes::all(), Reason::Token(name.clone()));
        let idx = self.add_entry(entry);
        self.known.links.insert(place, idx);
    }

    /// This is called when the script removes the variable `name` of `this`, or the global variable
    /// `name`.
    pub fn unset_variable(&mut self, kind: VarKind, name: &Token, data: &Everything) {
        self.clear_place(self.variable_place(kind, name.as_str()), data);
    }

    /// This is called when the trigger being validated is only true if the variable `name` of the
    /// object at `base`, or the global variable `name`, is set.
    pub fn exists_variable(&mut self, base: &Place, kind: VarKind, name: &Token) {
        if matches!(kind, VarKind::Variable | VarKind::GlobalVariable) {
            let base = if kind.is_global() { Place::Global } else { base.clone() };
            let place = Place::link(base, &format!("{}{name}", kind.prefix()).into());
            self.exists_place(&place, name);
        }
    }

    /// This is called when the game logs an error if the variable `name` is not set, because the effect
    /// `key` changes it. Warn if that can happen.
    pub fn need_variable(&mut self, kind: VarKind, name: &Token, key: &Token) {
        let place = self.variable_place(kind, name.as_str());
        let token = Token::new(&format!("{}{name}", kind.prefix()), name.loc);
        self.null_link = None;
        self.note_null_link(Scopes::all(), &place, &token);
        if let Some(link) = &mut self.null_link {
            let default = format!("{} = {{ name = {name} value = 0 }}", kind.creator());
            let guard = Guard::new(key, name, token.as_str(), false);
            link.fix = Some(Fix::Guard(Guard { default: Some(default), ..guard }));
        }
        if let Some(link) = self.null_link.take() {
            self.need_link(link, None);
        }
    }

    /// This is called when the trigger being validated is only true if the object at `base` has the
    /// modifier `name`.
    pub fn exists_modifier(&mut self, base: &Place, name: &Token) {
        let place = Place::link(base.clone(), &modifier_link(name.as_str()).into());
        self.exists_place(&place, name);
    }

    /// Declare that `this` has the modifier `name` from here on.
    pub fn set_modifier(&mut self, name: &Token) {
        self.set_link_of(self.this_place(), &modifier_link(name.as_str()).into(), name);
    }

    /// This is called when the game logs an error if `this` does not have the modifier `name`, because
    /// the effect `key` removes it in a tooltip. Warn if that can happen.
    pub fn need_modifier(&mut self, name: &Token, key: &Token) {
        let link = modifier_link(name.as_str());
        let token = Token::new(&link, name.loc);
        let place = self.link_place(false, &link.into());
        self.null_link = None;
        self.note_null_link(Scopes::all(), &place, &token);
        if let Some(mut link) = self.null_link.take() {
            let condition = format!("has_modifier = {name}");
            let guard = Guard::new(key, name, name.as_str(), false);
            link.fix = Some(Fix::Guard(Guard { condition, ..guard }));
            self.need_link(link, None);
        }
    }

    /// Forget that `place` exists, and everything that was reached from there. This includes the
    /// places that may be reached through the same link from the same object.
    #[doc(hidden)]
    fn clear_place(&mut self, place: Place, data: &Everything) {
        self.forget_links(|sc, _, link| sc.may_be_same_link(link, &place, data));
        self.clear_exact_place(place);
    }

    /// Like [`Self::clear_place()`], but only for `place` itself and what was reached from there.
    #[doc(hidden)]
    fn clear_exact_place(&mut self, place: Place) {
        if matches!(place, Place::Link(_)) {
            self.forget_links(|_, _, link| *link == place);
            self.known.cleared.insert(place);
        }
    }

    /// Forget that places exist or are dead, if `is_changed` is true for any of the links leading to
    /// them. Its arguments are `self`, the place, and the link.
    #[doc(hidden)]
    fn forget_links(&mut self, is_changed: impl Fn(&Self, &Place, &Place) -> bool) {
        let mut links = std::mem::take(&mut self.known.links);
        links.retain(|place, _| !place.links().any(|link| is_changed(self, place, link)));
        self.known.links = links;
        let mut dead = std::mem::take(&mut self.known.dead);
        dead.retain(|place, _| !place.links().any(|link| is_changed(self, place, link)));
        self.known.dead = dead;
    }

    /// Return true unless `a` and `b` are certain to be different links, or the same link from
    /// different objects.
    #[doc(hidden)]
    fn may_be_same_link(&self, a: &Place, b: &Place, data: &Everything) -> bool {
        match (a, b) {
            (Place::Link(a), Place::Link(b)) => a.1 == b.1 && self.may_be_same(&a.0, &b.0, data),
            _ => false,
        }
    }

    /// Return true unless `a` and `b` are certain to be different objects.
    #[doc(hidden)]
    fn may_be_same(&self, a: &Place, b: &Place, data: &Everything) -> bool {
        if a == b {
            return true;
        }
        // `Place::Global` is not an object
        if *a == Place::Global || *b == Place::Global {
            return false;
        }
        let is_tag = |place: &Place| place.last_link().is_some_and(|l| is_country_tag(l.as_str()));
        if is_tag(a) && is_tag(b) {
            return false;
        }
        self.object_scopes(a, data).intersects(self.object_scopes(b, data))
    }

    /// Like [`Self::place_scopes()`], but also look at saved scopes and at what links lead to.
    #[doc(hidden)]
    fn object_scopes(&self, place: &Place, data: &Everything) -> Scopes {
        let scopes = self.place_scopes(place, data);
        if scopes != Scopes::all() {
            return scopes;
        }
        if let Some((&idx, _)) = self.named_places.iter().find(|(_, named)| *named == place) {
            return self.resolve_named(idx, data).0;
        }
        match place.last_link() {
            Some(link) if is_country_tag(link.as_str()) => Scopes::Country,
            Some(link) => scope_to_scope(link.as_str()).map_or(scopes, |(_, to)| to),
            None => scopes,
        }
    }

    /// Forget that the object at `place` is dead, and the ones that were reached from there, because
    /// `place` may refer to another object now.
    #[doc(hidden)]
    fn forget_dead(&mut self, place: &Place) {
        self.known.dead.retain(|dead, _| dead.links().all(|link| link != place));
    }
    #[doc(hidden)]
    fn is_set_place(idx: usize) -> Place {
        Place::link(Place::Named(idx), &IS_SET.into())
    }

    /// Is the `named` entry at `idx` one that may not have been saved, and that the script did not
    /// check?
    #[doc(hidden)]
    fn may_be_unset(&self, idx: usize) -> bool {
        self.uncertain.contains(&idx) && !self.known.links.contains_key(&Self::is_set_place(idx))
    }

    /// Declare that the script that saved the entry `idx` may not have been executed. That script
    /// started at `checkpoint`. If the name was already set before that, then it still is.
    #[doc(hidden)]
    fn mark_uncertain(&mut self, idx: usize, checkpoint: usize) {
        let mut earlier = idx;
        while earlier >= checkpoint {
            let Some(&previous) = self.previous.get(&earlier) else {
                self.uncertain.insert(idx);
                return;
            };
            earlier = previous;
        }
        if self.may_be_unset(earlier) {
            self.uncertain.insert(idx);
        }
    }

    /// Declare that it's not certain that the script since `checkpoint` was executed, so the names
    /// that it saved may not be set.
    pub fn forget_certainty(&mut self, checkpoint: usize) {
        if self.named.len() == checkpoint {
            return;
        }
        let is_new = |(idx, temp): &(usize, Temporary)| {
            *idx >= checkpoint && *temp != Temporary::Cleared && self.saved_at.contains_key(idx)
        };
        let names = self.known.scopes.values().chain(self.known.locals.values());
        let new: Vec<usize> = names.copied().filter(is_new).map(|(idx, _)| idx).collect();
        for idx in new {
            self.mark_uncertain(idx, checkpoint);
        }
    }

    /// If the scope chain `target` starts with a named scope or local variable, then return its name.
    #[doc(hidden)]
    fn name_in(target: &Token) -> Option<(NameKind, Text)> {
        let first = target.split_once('.').map_or_else(|| target.clone(), |(first, _)| first);
        let (prefix, name) = first.split_once(':')?;
        if prefix.lowercase_is("scope") {
            Some((NameKind::Scope, name.text().clone()))
        } else if prefix.lowercase_is("local_var") {
            Some((NameKind::Local, name.text().clone()))
        } else {
            None
        }
    }

    /// The contract of the script being validated says that its callers make sure that `target`
    /// exists. Check that as far as the callers are known, and rely on it from here on.
    pub fn require_target(&mut self, target: &Token, data: &Everything) {
        if self.no_warn {
            return;
        }
        if let Some((kind, name)) = Self::name_in(target) {
            if self.scripted_body {
                self.required.push(((kind, name), target.clone()));
            } else if self.strict_scopes
                && let Some((idx, _)) = self.known.find(kind, &name)
                && self.may_be_unset(idx)
            {
                let msg = format!(
                    "`{}` is required here, but it may not be set",
                    report_name(kind, &name)
                );
                let builder = warn(ErrorKey::Contract).msg(msg).loc(target);
                let builder = self.add_saved_at(builder, idx);
                self.log_traceback(builder).push();
                self.exists_place(&Self::is_set_place(idx), target);
                // It was reported already
                self.maybe_unset.remove(&idx);
            }
        }
        self.open_builder();
        if validate_scope_chain(target, data, self, false) {
            if let Some(link) = self.null_link.take() {
                if self.strict_scopes {
                    let msg = format!("`{}` is required here, but it may not exist", link.token);
                    let builder = warn(ErrorKey::Contract).msg(msg).loc(target);
                    self.log_traceback(builder).push();
                } else {
                    self.need_link(link, None);
                }
            }
            self.exists_place(&self.this_place(), target);
        }
        self.close();
        // The requirement is not something that a trigger found out
        self.check = Check::default();
    }

    /// Warn about the names that the contract of the callee with scope context `other` requires, if
    /// they may not be set here. This must be done after [`Self::expect_inputs()`].
    #[doc(hidden)]
    fn check_required(&mut self, other: &ScopeContext, key: &Token) {
        for ((kind, name), token) in &other.required {
            let Some((idx, _)) = self.known.find(*kind, name) else { continue };
            if self.may_be_unset(idx) {
                let msg = format!(
                    "`{key}` requires `{}`, but it may not be set here",
                    report_name(*kind, name)
                );
                let builder =
                    warn(ErrorKey::Contract).msg(msg).loc(key).loc_msg(token, "required here");
                self.add_saved_at(builder, idx).push();
                // Don't report its later uses too
                self.maybe_unset.remove(&idx);
            } else if self.scripted_body && self.is_input.get(idx).is_some_and(Option::is_some) {
                // Our own callers must provide it
                let required = ((*kind, name.clone()), token.clone());
                if !self.required.contains(&required) {
                    self.required.push(required);
                }
            }
        }
    }

    #[doc(hidden)]
    fn add_saved_at(&self, builder: ReportBuilderFull, idx: usize) -> ReportBuilderFull {
        let msg = "saved here, but this may not have been executed";
        builder.opt_loc_msg(self.saved_at.get(&idx), msg)
    }

    /// The contract of the scripted effect that was just validated says that `target` exists after it.
    /// Check that, and let the callers rely on it.
    pub fn ensure_target(&mut self, target: &Token, data: &Everything) {
        if self.no_warn {
            return;
        }
        if let Some((kind, name)) = Self::name_in(target) {
            let idx = self.known.find(kind, &name).map(|(idx, _)| idx);
            if idx.is_none_or(|idx| self.may_be_unset(idx)) {
                let msg =
                    format!("`{}` may not be set after this effect", report_name(kind, &name));
                let mut builder = warn(ErrorKey::Contract).msg(msg).loc(target);
                if let Some(idx) = idx {
                    builder = self.add_saved_at(builder, idx);
                }
                builder.push();
            }
            let Some(idx) = idx else { return };
            self.uncertain.remove(&idx);
            self.maybe_unset.remove(&idx);
            if !target.as_str().contains('.') {
                return;
            }
        }
        self.open_builder();
        if validate_scope_chain(target, data, self, false) {
            if let Some(link) = self.null_link.take() {
                let msg = format!("`{}` may not exist after this effect", link.token);
                warn(ErrorKey::Contract).msg(msg).loc(target).push();
            }
            for link in self.this_place().links() {
                let entry = ScopeEntry::Scope(Scopes::all(), Reason::Token(target.clone()));
                let idx = self.add_entry(entry);
                self.known.cleared.remove(link);
                self.known.links.insert(link.clone(), idx);
            }
        }
        self.close();
    }
    /// This is called when the effect `token` annexes or kills the object at `place`.
    pub fn mark_dead(&mut self, place: Place, token: &Token) {
        let is_kept = place.last_link().is_none_or(|link| is_variable_link(link.as_str()));
        let place = if is_kept {
            place
        } else {
            // A link such as `ruler` leads to another object now, but names that were saved before
            // still refer to the dead one.
            let dead = self.unique_place();
            for p in self.places.iter_mut().chain(self.named_places.values_mut()) {
                *p = p.moved(&place, &dead);
            }
            let links = std::mem::take(&mut self.known.links);
            self.known.links = links
                .into_iter()
                .map(|(p, idx)| (if p == place { p } else { p.moved(&place, &dead) }, idx))
                .collect();
            let deaths = std::mem::take(&mut self.known.dead);
            self.known.dead =
                deaths.into_iter().map(|(p, token)| (p.moved(&place, &dead), token)).collect();
            dead
        };
        let alive = Place::link(place.clone(), &ALIVE.into());
        self.known.links.remove(&alive);
        self.known.dead.insert(place, token.clone());
    }

    /// If the object at `place` was annexed or killed, and the script did not check since then that it
    /// is alive, then return the effect that did it.
    #[doc(hidden)]
    fn killer(&self, place: &Place) -> Option<&Token> {
        let killer = self.known.dead.get(place)?;
        let alive = Place::link(place.clone(), &ALIVE.into());
        (!self.known.links.contains_key(&alive)).then_some(killer)
    }

    /// Return a value to pass to [`Self::forget_deaths()`].
    pub fn deaths(&self) -> BTreeMap<Place, Token> {
        self.known.dead.clone()
    }

    /// Forget which objects died since `before`, because it's not certain that the script that did
    /// it was executed. If `keep_this` is true, then still remember it about `this`.
    pub fn forget_deaths(&mut self, before: &BTreeMap<Place, Token>, keep_this: bool) {
        let this = self.this_place();
        self.known
            .dead
            .retain(|place, _| before.contains_key(place) || (keep_this && *place == this));
    }

    /// Warn if the effect `key` is used on a dead `this`.
    pub fn warn_dead_this(&mut self, key: &Token) {
        self.need_alive(self.this_place(), key, false);
    }

    /// Warn if the target `token`, which leads to `place`, is stored while it's dead.
    pub fn warn_dead_store(&mut self, place: &Place, token: &Token) {
        self.need_alive(place.clone(), token, true);
    }

    /// Warn if the object at `place` is dead. In a scripted effect, also remember that its callers
    /// should not have annexed or killed it.
    #[doc(hidden)]
    fn need_alive(&mut self, place: Place, token: &Token, is_stored: bool) {
        let name = self.name_from_caller(&place);
        let absent = self.known.absent.keys().cloned().collect();
        let need = AliveNeed { place, name, absent, token: token.clone(), is_stored };
        self.resolve_alive_need(need, None);
    }

    /// Deal with an object that is used or stored. `call` is the key of the scripted effect that does
    /// it, if it's not done directly.
    #[doc(hidden)]
    fn resolve_alive_need(&mut self, need: AliveNeed, call: Option<&Token>) {
        if self.no_warn {
            return;
        }
        if let Some(killer) = self.killer(&need.place) {
            let token = &need.token;
            let msg = if need.is_stored {
                format!("`{token}` is already dead when it is stored here")
            } else {
                format!("`{token}` is used on something that is already dead")
            };
            let info = "the game removes it some days later, and until then `exists` is true for it. Check it with `is_country_alive` or `is_character_alive`";
            let mut builder = warn(ErrorKey::DeadObject).msg(msg).info(info).loc(token);
            if let Some(key) = call {
                builder = builder.loc_msg(key, "when called from here");
            }
            builder.loc_msg(killer, "annexed or killed here").push();
        } else if self.scripted_body && self.may_be_dead_in_caller(&need.place) {
            let is_covered = |other: &AliveNeed| {
                other.place == need.place
                    && other.is_stored == need.is_stored
                    && other.absent.iter().all(|name| need.absent.contains(name))
            };
            if !self.needed_alive.iter().any(is_covered) {
                self.needed_alive.push(need);
            }
        }
    }

    /// Can the object at `place` be one that the caller of this scripted effect annexed or killed?
    #[doc(hidden)]
    fn may_be_dead_in_caller(&self, place: &Place) -> bool {
        // The script set this link itself, so it does not lead to the caller's object
        let is_set = |link: &Place| {
            self.known.links.get(link).is_some_and(|idx| !self.checked.contains(idx))
        };
        let alive = Place::link(place.clone(), &ALIVE.into());
        !matches!(place.base(), Place::Unique(_) | Place::Outside(_))
            && !self.known.links.contains_key(&alive)
            && !place.links().any(is_set)
    }

    /// Return the objects that the callee with scope context `other` needs to be alive, as they are
    /// known here.
    #[doc(hidden)]
    fn adopt_alive_needs(&self, other: &ScopeContext, data: &Everything) -> Vec<AliveNeed> {
        let is_present = |(kind, name): &(NameKind, Text)| {
            self.known.find(*kind, name).is_some_and(|(_, temp)| temp != Temporary::Wiped)
        };
        let mut needs = Vec::new();
        for need in &other.needed_alive {
            if need.absent.iter().any(is_present) {
                continue;
            }
            let adopt_name = |_: usize| {
                let (kind, name) = need.name.as_ref()?;
                let (idx, temp) = self.known.find(*kind, name)?;
                (temp != Temporary::Wiped).then(|| self.named_place(idx))
            };
            if let Some(place) = self.adopt_place(&need.place, &adopt_name, data) {
                let name = self.name_from_caller(&place);
                needs.push(AliveNeed { place, name, ..need.clone() });
            }
        }
        needs
    }

    /// This is called when the game logs an error if the scope chain being evaluated leads nowhere.
    /// Warn if that can happen. `remedy` is what the script can do about it, if that's known.
    pub fn warn_null_link(&mut self, remedy: Option<NullRemedy>) {
        if let Some(mut link) = self.null_link.take() {
            link.update(&mut |link| link.fix = remedy.and_then(|remedy| remedy.fix(&link.token)));
            self.need_link(link, None);
        }
    }

    /// Like [`Self::warn_null_link()`], for the right-hand side of a comparison or a part of a script
    /// value. There, the game only logs an error for some links.
    pub fn warn_null_target(&mut self, remedy: Option<NullRemedy>) {
        if let Some(link) = self.null_link.as_mut().filter(|link| link.is_needed_on_right) {
            link.update(&mut |link| link.later.retain(|later| later.is_needed_on_right));
            self.warn_null_link(remedy);
        }
    }

    /// Like [`Self::warn_null_link()`], for a scope chain whose result is stored in a variable, list
    /// or map. The game stores a null value without logging an error, and the problem only shows up
    /// where the value is used.
    pub fn warn_null_store(&mut self, remedy: NullRemedy) {
        if let Some(mut link) = self.null_link.take() {
            link.update(&mut |link| {
                link.fix = remedy.fix(&link.token);
                link.is_stored = true;
            });
            self.need_link(link, None);
        }
    }

    /// Deal with a link that was used without checking it. `call` is the key of the scripted effect,
    /// scripted trigger or script value that uses it, if it's not used directly.
    #[doc(hidden)]
    fn need_link(&mut self, link: NullLink, call: Option<&Token>) {
        let NullLink { from, ref place, ref token, ref absent, ref fix, is_stored, .. } = link;
        // The caller of a scripted effect can't check the objects that the effect finds by itself.
        // But if the link is only used when a name is absent, then the caller may have that name.
        let is_ours =
            self.scripted_body && matches!(place.base(), Place::Unique(_)) && absent.is_empty();
        // If the link was cleared here, then it doesn't matter what the caller checked.
        let is_cleared = self.known.cleared.contains(place);
        if !self.strict_scopes && !is_ours && !is_cleared {
            link.add_to(&mut self.needed_links);
        } else if link_can_be_null(from, token.as_str()) {
            let modifier = modifier_in_link(token.as_str());
            let info = if modifier.is_some() {
                "the game logs an error when it shows this in a tooltip and the modifier isn't there. Check it with `has_modifier` first, or put it in a `hidden_effect`"
            } else if is_stored {
                "the game stores an empty value without logging an error. `has_variable` is true for a variable with an empty value. Check the link with `exists = ` first"
            } else if is_variable_link(token.as_str()) {
                "the game logs an error if it isn't set. Check it with `has_variable` or `exists = ` first. On the left-hand side you can also use `?=`"
            } else if is_country_tag(token.as_str()) {
                "the game logs an error if it doesn't. Check it with `exists = ` first. On the left-hand side you can also use `?=`"
            } else {
                "the game logs an error if it doesn't. Check it with `exists = ` first, or use `?=` instead of `=`"
            };
            let (error_key, msg) = if let Some(name) = modifier {
                (ErrorKey::MissingModifier, format!("modifier `{name}` might not be present here"))
            } else if is_stored {
                (ErrorKey::NullStored, format!("`{token}` might not exist when it is stored here"))
            } else {
                (ErrorKey::NullScope, format!("`{token}` might not exist here"))
            };
            // The pseudo-link for a modifier is longer than what is in the script
            let shown = modifier.map_or_else(|| token.clone(), |name| Token::new(name, token.loc));
            let builder = warn(error_key).msg(msg).info(info).loc(shown).opt_fix(fix.clone());
            if let Some(key) = call {
                // Only one of the calls is shown for each `token`
                builder.loc_msg(key, "when called from here").push();
            } else {
                builder.push();
            }
        } else {
            for later in link.later {
                self.need_link(later, call);
            }
        }
    }

    /// Return the links that the callee with scope context `other` needs, and that were not checked
    /// here either.
    #[doc(hidden)]
    fn unchecked_links(&self, other: &ScopeContext, data: &Everything) -> Vec<NullLink> {
        if self.unknown_guards {
            return Vec::new();
        }
        self.unchecked_among(&other.needed_links, data)
    }

    /// Return the links among `links` that were not checked here. If a link was checked, then look at
    /// the later ones instead.
    #[doc(hidden)]
    fn unchecked_among(&self, links: &[NullLink], data: &Everything) -> Vec<NullLink> {
        let mut unchecked = Vec::new();
        for needed in links {
            let is_present = |(kind, name): &(NameKind, Text)| {
                self.known.find(*kind, name).is_some_and(|(_, temp)| temp != Temporary::Wiped)
            };
            if needed.absent.iter().any(is_present) {
                continue;
            }
            let adopt_name = |_: usize| {
                let (kind, name) = needed.name.as_ref()?;
                let (idx, temp) = self.known.find(*kind, name)?;
                (temp != Temporary::Wiped).then(|| self.named_place(idx))
            };
            let Some(place) = self.adopt_place(&needed.place, &adopt_name, data) else { continue };
            let later = self.unchecked_among(&needed.later, data);
            let from = match &place {
                Place::Link(link) => needed.from & self.place_scopes(&link.0, data),
                _ => Scopes::empty(),
            };
            let is_ignored = self.ignore_country_tags && is_country_tag(needed.token.as_str());
            if !is_ignored
                && link_may_be_null(from, needed.token.as_str())
                && !self.known.links.contains_key(&place)
            {
                let name = self.name_from_caller(&place);
                unchecked.push(NullLink { place, from, name, later, ..needed.clone() });
            } else {
                unchecked.extend(later);
            }
        }
        unchecked
    }

    /// If the chain of links to `place` starts at a name that must come from the caller, or that the
    /// script checked, then return that name.
    #[doc(hidden)]
    fn name_from_caller(&self, place: &Place) -> Option<(NameKind, Text)> {
        let Place::Named(idx) = place.base() else { return None };
        let is_input = self.is_input.get(*idx).is_some_and(Option::is_some);
        if !is_input && !self.checked.contains(idx) {
            return None;
        }
        [NameKind::Scope, NameKind::Local].into_iter().find_map(|kind| {
            let mut names = self.known.get(kind).iter();
            names.find(|(_, (i, _))| i == idx).map(|(name, _)| (kind, name.clone()))
        })
    }

    /// Return the index of the `named` entry for the fact that the link to `place` exists, or make
    /// one with `token` as the reason.
    #[doc(hidden)]
    fn link_index(&mut self, place: &Place, token: &Token) -> usize {
        if let Some(&idx) = self.known.links.get(place) {
            idx
        } else {
            let entry = ScopeEntry::Scope(Scopes::all(), Reason::Token(token.clone()));
            let idx = self.add_entry(entry);
            self.checked.insert(idx);
            idx
        }
    }

    /// This is called when the script does `has_local_variable_list = name`.
    ///
    /// It records `name` as "known", but with no scope type information, and records that the
    /// caller is expected to provide this local variable list.
    pub fn exists_local_list(&mut self, name: &Token) {
        if !self.local_list_names.contains_key(name.as_str()) {
            self.local_list_names.insert(name.text().clone(), self.named.len());
            self.named.push(ScopeEntry::Scope(Scopes::all(), Reason::Token(name.clone())));
            self.is_input.push(None);
        }
    }

    #[doc(hidden)]
    fn define_list_internal(
        &mut self,
        name: Text,
        scopes: Scopes,
        reason: Reason,
        temp: Temporary,
    ) {
        if let Some(&(idx, _)) = self.scope_list_names.get(&name) {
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
    pub fn define_list<N: Into<Text>, T: Into<Token>>(
        &mut self,
        name: N,
        scopes: Scopes,
        token: T,
    ) {
        let reason = Reason::Builtin(token.into());
        self.define_list_internal(name.into(), scopes, reason, Temporary::No);
    }

    /// This is like [`Self::define_name_token()`], but `scope:name` is declared equal to the current `this`.
    pub fn save_current_scope(&mut self, name: &Token, temp: Temporary) {
        let saved_at = name.clone();
        let name = name.text();
        if let Some((idx, _)) = self.known.find(NameKind::Scope, name) {
            // Guard against `scope:foo = { save_scope_as = foo }`
            if let ScopeEntry::Named(i) = self.resolve_backrefs(THIS)
                && *i == idx
            {
                // Leave the scope as its original value
                self.known.scopes.insert(name.clone(), (idx, temp));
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
        self.bind_name(NameKind::Scope, name.clone(), entry, temp, Some(saved_at));
        self.named_places.insert(new_idx, self.this_place());
    }

    /// Sets a local variable to the provided scope type
    pub fn set_local_variable(&mut self, name: &Token, scope: Scopes) {
        let entry = ScopeEntry::Scope(scope, Reason::Token(name.clone()));
        let saved_at = Some(name.clone());
        self.bind_name(NameKind::Local, name.text().clone(), entry, Temporary::No, saved_at);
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
            self.scope_list_names.insert(name.text().clone(), (self.named.len(), temp));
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
            self.scope_list_names.insert(name.text().clone(), (self.named.len(), temp));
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
            self.local_list_names.insert(name.text().clone(), self.named.len());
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
        let idx = self.local_index(name.text(), name);
        self.expect_named(idx, scope, &Reason::Token(name.clone()), data);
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
    /// `prev` will refer to the previous scope level.
    pub fn open_scope(&mut self, scopes: Scopes, token: Token) {
        self.scope_stack.push(ScopeEntry::Scope(scopes, Reason::Token(token)));
        let place = self.unique_place();
        self.places.push(place);
    }

    /// Open a new scope level for the items of the iterator `token`, which are of type `scopes`.
    pub fn open_iterator(&mut self, scopes: Scopes, token: &Token, data: &Everything) {
        // Without the `every_` or other prefix
        let name = token.split_once('_').map(|(_, name)| name);
        // The items of a scripted list are some of the items of its base iterator
        let base = name.as_ref().map(|name| data.scripted_lists.base(name).unwrap_or(name));
        let base = base.map_or("", Token::as_str);
        let is_owned = iterator_items_are_owned(base) && self.scopes(data) == Scopes::Country;
        let parent = self.this_place();
        self.open_scope(scopes, token.clone());
        if is_owned {
            self.owners.insert(self.this_place(), parent);
        }
        if let Some(link) = link_implied_by_iterator(base) {
            self.exists_links(self.this_place(), link, token);
        }
    }

    /// Exit a scope level that was opened with [`Self::open_iterator()`] in an effect.
    ///
    /// If the script saved the item under a name, then that name can only refer to an item that
    /// passed the `limit`. So the links from the item that are known to exist at the end of the
    /// iterator are not forgotten by [`Self::forget_checks()`]. Without such a name, the item can't be
    /// reached anymore and remembering them does no harm.
    pub fn close_iterator(&mut self) {
        let item = self.this_place();
        for (place, idx) in &self.known.links {
            if *place.base() == item {
                self.checked.remove(idx);
            }
        }
        self.close();
    }

    /// Is this named scope certain to be set, as far as we know?
    #[doc(hidden)]
    fn is_set(&self, name: &Text) -> bool {
        let known = self.known.find(NameKind::Scope, name);
        known.is_some_and(|(_, temp)| temp != Temporary::Wiped)
            && self.known.unset_by(name, &self.maybe_unset).is_none()
    }

    /// Return a value to pass to [`Self::unset_since()`].
    pub fn set_names(&self) -> (usize, TigerHashSet<Text>) {
        let names = self.known.scopes.keys().filter(|name| self.is_set(name)).cloned();
        (self.named.len(), names.collect())
    }

    /// Declare that the named scopes that were saved since `before` may not be set, because they were
    /// saved in `iterator` and it may not have matched anything.
    pub fn unset_since(&mut self, before: &(usize, TigerHashSet<Text>), iterator: &Token) {
        let (checkpoint, names) = before;
        let is_new = |name: &Text, idx: usize| {
            idx >= *checkpoint
                && self.saved_at.contains_key(&idx)
                && !names.contains(name)
                && !self.maybe_unset.contains_key(&idx)
        };
        let scopes = self.known.scopes.iter();
        let new: Vec<_> = scopes
            .filter(|(name, (idx, temp))| *temp != Temporary::Cleared && is_new(name, *idx))
            .map(|(name, (idx, _))| (name.clone(), *idx))
            .collect();
        for (name, idx) in new {
            self.mark_unset(&name, idx, iterator.clone());
        }
    }

    #[doc(hidden)]
    fn mark_unset(&mut self, name: &Text, idx: usize, iterator: Token) {
        self.known.links.remove(&set_place(name));
        self.maybe_unset.insert(idx, iterator);
    }

    /// If the callee with scope context `other` saves its entry `oidx` under `name` in an iterator that
    /// may not match anything, and `name` is not set here either, then return that iterator.
    #[doc(hidden)]
    fn is_left_unset_by(
        &self,
        other: &ScopeContext,
        kind: NameKind,
        name: &Text,
        oidx: usize,
    ) -> Option<Token> {
        let iterator = other.maybe_unset.get(&oidx)?;
        let is_unset = kind == NameKind::Scope && !other.is_set(name) && !self.is_set(name);
        is_unset.then(|| iterator.clone())
    }

    /// Warn if the named scope `name` with index `idx` may not be set where `token` uses it. `call` is
    /// the key of the scripted effect or trigger that uses it, if it's not used directly.
    #[doc(hidden)]
    fn warn_unset(&mut self, name: &Text, idx: usize, token: &Token, call: Option<&Token>) {
        if self.no_warn || self.unknown_guards || self.is_set(name) {
            return;
        }
        // Only the first use is reported
        let Some(iterator) = self.maybe_unset.remove(&idx) else { return };
        let msg = format!("`scope:{name}` might not be set here");
        let info = format!(
            "it is only saved if something matches the `limit` of `{iterator}`. If another match will do, add `alternative_limit` blocks as fallbacks, with `alternative_limit = {{ always = yes }}` as the last one. Otherwise, check it with `exists = scope:{name}` first"
        );
        let mut builder = warn(ErrorKey::UnsetScope).msg(msg).info(info).loc(token);
        if let Some(key) = call {
            builder = builder.loc_msg(key, "when called from here");
        }
        builder.loc_msg(iterator, "saved in this iterator").push();
    }

    /// This is called when the trigger being validated is only true if the iterator `name` finds an
    /// item that matches `block`. `name` is without its `any_` prefix.
    pub fn exists_item(&mut self, name: &Token, block: &Block) {
        let conditions: Vec<_> = block.iter_items().map(describe_item).collect();
        let link = format!("{}{}", found_prefix(name), conditions.join(CONDITION_SEPARATOR));
        let place = Place::link(self.this_place(), &link.into());
        self.exists_place(&place, name);
    }

    /// Return true iff the iterator `name` with this `block` is not known to match something. That is
    /// the case if it has a `limit`, unless there is a fallback without conditions or the script
    /// checked that there is a match. `name` is without its `random_` or other prefix.
    pub fn may_match_nothing(&self, name: &Token, block: &Block) -> bool {
        let mut limits = block.get_field_blocks("limit");
        if limits.is_empty() {
            return false;
        }
        limits.extend(block.get_field_blocks("alternative_limit"));
        let is_selector = |item: &&BlockItem| {
            item.get_field().is_some_and(|Field(key, _, _)| {
                ITERATOR_SELECTORS.iter().any(|selector| key.lowercase_is(selector))
            })
        };
        let selectors: Vec<_> = block.iter_items().filter(is_selector).map(describe_item).collect();
        let prefix = found_prefix(name);
        let parent = self.this_place();
        let found: Vec<Vec<&str>> = self
            .known
            .links
            .keys()
            .filter_map(|place| match place {
                Place::Link(link) if link.0 == parent => link.1.as_str().strip_prefix(&prefix),
                _ => None,
            })
            .map(|conditions| conditions.split(CONDITION_SEPARATOR).collect())
            .collect();
        !limits.iter().any(|limit| {
            let mut needed: Vec<_> = limit.iter_items().map(describe_item).collect();
            needed.retain(|condition| condition != "always=yes");
            if needed.is_empty() {
                return true;
            }
            needed.extend(selectors.iter().cloned());
            found.iter().any(|found| needed.iter().all(|c| found.contains(&c.as_str())))
        })
    }

    /// Open a new, temporary scope level. Initially it will have its `this` the same as the
    /// previous level's `this`.
    ///
    /// The purpose is to handle scope chains like `root.liege.primary_title`. Call the `replace_`
    /// functions to update the value of `this`, and at the end either confirm the new scope level
    /// with [`Self::finalize_builder()`] or discard it with [`Self::close()`].
    pub fn open_builder(&mut self) {
        self.places.push(self.this_place());
        self.scope_stack.push(ScopeEntry::Backref(THIS));
        self.is_builder = true;
        self.null_link = None;
    }

    pub fn stash_builder(&mut self) -> StashedBuilder {
        let stash = StashedBuilder {
            this: self.scope_stack.pop().unwrap(),
            place: self.places.pop().unwrap(),
            null_link: self.null_link.take(),
        };
        self.is_builder = false;
        stash
    }

    pub fn unstash_builder(&mut self, stash: StashedBuilder) {
        self.scope_stack.push(stash.this);
        self.places.push(stash.place);
        self.null_link = stash.null_link;
        self.is_builder = true;
    }

    /// Declare that the temporary scope level opened with [`Self::open_builder()`] is a real scope level.
    pub fn finalize_builder(&mut self) {
        self.is_builder = false;
    }

    /// Exit a scope level and return to the previous level.
    pub fn close(&mut self) {
        self.scope_stack.pop().expect("matching open and close scopes");
        self.places.pop();
        self.is_builder = false;
    }

    /// Return an object that captures the essentials of this `ScopeContext`, to be used for
    /// hashing.
    pub fn signature(&self, data: &Everything) -> Signature {
        fn process_scope_names(
            sc: &ScopeContext,
            names: &NameMap,
            data: &Everything,
        ) -> Vec<(Text, Scopes)> {
            let mut names: Vec<_> = names
                .iter()
                .filter(|(_, (_, temp))| !matches!(temp, Temporary::Wiped | Temporary::Cleared))
                .map(|(name, (i, _))| (name.clone(), sc.resolve_named(*i, data).0))
                .collect();
            names.sort_by(|(a, _), (b, _)| a.cmp(b));
            names
        }

        fn process_local_names(
            sc: &ScopeContext,
            names: &TigerHashMap<Text, usize>,
            data: &Everything,
        ) -> Vec<(Text, Scopes)> {
            let mut names: Vec<_> = names
                .iter()
                .map(|(name, &i)| (name.clone(), sc.resolve_named(i, data).0))
                .collect();
            names.sort_by(|(a, _), (b, _)| a.cmp(b));
            names
        }

        let root = self.resolve_root().0;

        let is_unset = |name: &&Text| self.known.unset_by(name, &self.maybe_unset).is_some();
        let mut unset: Vec<_> = self.known.scopes.keys().filter(is_unset).cloned().collect();
        unset.sort_unstable();
        Signature {
            origin: self.source.loc,
            fired_at: self.traceback.last().map(|trace| trace.token().loc),
            root,
            scope_names: process_scope_names(self, &self.known.present(NameKind::Scope), data),
            scope_list_names: process_scope_names(self, &self.scope_list_names, data),
            local_names: process_scope_names(self, &self.known.present(NameKind::Local), data),
            local_list_names: process_local_names(self, &self.local_list_names, data),
            links: self.describe_links(),
            dead: self.describe_places(self.known.dead.keys()),
            unset,
            unknown_guards: self.unknown_guards,
        }
    }

    /// Return the links that are known to exist, in a form that can be compared to those of other
    /// scope contexts. Links that can't be reached from `root` or from a name are left out.
    fn describe_links(&self) -> Vec<String> {
        self.describe_places(self.known.links.keys())
    }

    /// Helper function for [`Self::describe_links()`], for any `places`.
    #[doc(hidden)]
    fn describe_places<'a>(&self, places: impl ExactSizeIterator<Item = &'a Place>) -> Vec<String> {
        fn describe(place: &Place, names: &BTreeMap<Place, String>) -> Option<String> {
            match place {
                Place::Root => Some("root".to_owned()),
                Place::Global => Some(String::new()),
                Place::Link(link) if !names.contains_key(place) => {
                    Some(format!("{}.{}", describe(&link.0, names)?, link.1))
                }
                _ => names.get(place).cloned(),
            }
        }

        if places.len() == 0 {
            return Vec::new();
        }
        let mut names: BTreeMap<Place, String> = BTreeMap::new();
        for kind in [NameKind::Scope, NameKind::Local] {
            for (name, &(idx, _)) in self.known.get(kind) {
                let name = report_name(kind, name);
                let entry = names.entry(self.named_place(idx)).or_insert_with(|| name.clone());
                if name < *entry {
                    *entry = name;
                }
            }
        }
        if let Some(owner) = self.owners.get(&Place::Root) {
            names.entry(owner.clone()).or_insert_with(|| "root.owner".to_owned());
        }
        let mut described: Vec<_> = places.filter_map(|place| describe(place, &names)).collect();
        described.sort_unstable();
        described
    }

    /// Replace the `this` in a temporary scope level with the given `scopes` type and record
    /// `token` as the reason for this type.
    ///
    /// This is used when a scope chain starts with something absolute like `faith:catholic`.
    pub fn replace(&mut self, scopes: Scopes, token: Token) {
        let place = self.unique_place();
        self.replace_entry(ScopeEntry::Scope(scopes, Reason::Token(token)), place);
    }

    /// Replace the `this` in a temporary scope level with the result of following the link `name`
    /// from it. `inscopes` are the scope types that the link can be used on, and `outscopes` are
    /// the ones that it can lead to. `token` is recorded as the reason for this type.
    pub fn replace_link(
        &mut self,
        inscopes: Scopes,
        outscopes: Scopes,
        name: &Text,
        token: &Token,
        data: &Everything,
    ) {
        // The owner of a country is the country itself
        let is_same = name.eq_ignore_ascii_case("owner") && self.scopes(data) == Scopes::Country;
        if is_same && !self.no_warn {
            let msg = "`owner` used on a country";
            let info = "a country is its own owner, so this does nothing. Did you mean to use it on something else?";
            untidy(ErrorKey::Unneeded).msg(msg).info(info).loc(token).push();
        }
        let place = if is_same {
            self.this_place()
        } else {
            self.link_place(inscopes == Scopes::None, name)
        };
        let from = self.scopes(data);
        // The items of some iterators are known to have an owner
        let is_owned =
            name.eq_ignore_ascii_case("owner") && self.owners.contains_key(&self.this_place());
        if !is_owned {
            self.note_null_link(from, &place, token);
        }
        if is_needed_on_right(name)
            && let Some(link) = &mut self.null_link
        {
            link.update(&mut |link| link.is_needed_on_right = true);
        }
        self.replace_entry(ScopeEntry::Scope(outscopes, Reason::Token(token.clone())), place);
    }

    /// Remember the link `token` from a scope of type `from` to `place`, if it may lead nowhere and
    /// the script did not check it.
    #[doc(hidden)]
    fn note_null_link(&mut self, from: Scopes, place: &Place, token: &Token) {
        let is_ignored = self.no_warn
            || self.unknown_guards
            || (self.ignore_country_tags && is_country_tag(token.as_str()));
        if !is_ignored
            && link_may_be_null(from, token.as_str())
            && (!self.strict_scopes || link_can_be_null(from, token.as_str()))
            && !self.known.links.contains_key(place)
        {
            let name = self.name_from_caller(place);
            let absent = self.known.absent.keys().cloned().collect();
            let token = token.clone();
            let place = place.clone();
            let link = NullLink {
                place,
                from,
                name,
                absent,
                is_needed_on_right: is_needed_on_right(token.as_str()),
                token,
                fix: None,
                is_stored: false,
                later: Vec::new(),
            };
            match &mut self.null_link {
                Some(first) => first.append(link),
                None => self.null_link = Some(link),
            }
        }
    }

    /// Replace the `this` in a temporary scope level.
    #[doc(hidden)]
    fn replace_entry(&mut self, entry: ScopeEntry, place: Place) {
        *self.scope_stack.last_mut().unwrap() = entry;
        *self.places.last_mut().unwrap() = place;
    }

    /// Return which object `this` refers to.
    pub fn this_place(&self) -> Place {
        self.places.last().unwrap().clone()
    }

    /// Return which object the link `name` leads to from `this`, or from anywhere if `is_global`.
    #[doc(hidden)]
    fn link_place(&self, is_global: bool, name: &Text) -> Place {
        let base = if is_global { Place::Global } else { self.this_place() };
        self.follow_link(base, name)
    }

    /// Return which object the link `name` leads to from `base`.
    #[doc(hidden)]
    fn follow_link(&self, base: Place, name: &Text) -> Place {
        if name.eq_ignore_ascii_case("owner")
            && let Some(owner) = self.owners.get(&base)
        {
            return owner.clone();
        }
        Place::link(base, name)
    }

    /// Return which object is in the variable `name` of `this`, or in the global variable `name`.
    pub fn variable_place(&self, kind: VarKind, name: &str) -> Place {
        self.link_place(kind.is_global(), &format!("{}{name}", kind.prefix()).into())
    }

    /// Return which object the `named` entry at `idx` refers to.
    #[doc(hidden)]
    fn named_place(&self, idx: usize) -> Place {
        self.named_places.get(&idx).cloned().unwrap_or(Place::Named(idx))
    }

    /// Return a place for an object that is different from all the others.
    #[doc(hidden)]
    fn unique_place(&mut self) -> Place {
        self.unique_places += 1;
        Place::Unique(self.unique_places)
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
        self.replace_entry(ScopeEntry::Rootref, Place::Root);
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
            self.unique_places += 1;
            let place = Place::Outside(self.unique_places);
            self.places.insert(0, place);
            self.prev_levels += 1;
        }
        let place = self.places[self.places.len() - 1 - PREV].clone();
        *self.places.last_mut().unwrap() = place;
    }

    /// Replace the `this` in a temporary scope level with a reference to the real level below it.
    ///
    /// This is usually a no-op, used when scope chains start with `this`. If a scope chain has
    /// `this` in the middle of the chain (which itself will trigger a warning) then it resets the
    /// temporary scope level to the way it started.
    pub fn replace_this(&mut self) {
        let place = self.places[self.places.len() - 1 - THIS].clone();
        self.replace_entry(ScopeEntry::Backref(THIS), place);
    }

    /// Replace the `this` in a temporary scope level with a reference to the named scope `name`.
    ///
    /// This is used when a scope chain starts with `scope:name`. The `token` is expected to be the
    /// `scope:name` token.
    pub fn replace_named_scope(&mut self, name: &Text, token: &Token) {
        let idx = self.named_index(name, token);
        self.replace_entry(ScopeEntry::Named(idx), self.named_place(idx));
    }

    /// Replace the `this` in a temporary scope level with a reference to the local variable `name`.
    ///
    /// This is used when a scope chain starts with `local_var:name`. The `token` is expected to be the
    /// `local_var:name` token.
    pub fn replace_local_variable(&mut self, name: &Text, token: &Token) {
        let idx = self.local_index(name, token);
        self.replace_entry(ScopeEntry::Named(idx), self.named_place(idx));
    }

    /// Replace the `this` in a temporary scope level with a reference to the variable `var`, or to
    /// the entries of `var` if it's a variable list.
    ///
    /// The `token` is the one that refers to the variable, such as `var:name`.
    pub fn replace_variable(&mut self, var: VarRef, token: &Token) {
        let reason = Reason::VariableReference(token.clone(), var.kind.prefix());
        let place = match var.kind {
            VarKind::Variable | VarKind::GlobalVariable => {
                let place = self.variable_place(var.kind, var.name.as_str());
                self.note_null_link(Scopes::all(), &place, token);
                place
            }
            // The `limit` of the iterator may already have checked this object
            _ => self.this_place(),
        };
        self.replace_entry(ScopeEntry::Variable(var, reason), place);
    }

    /// Replace the `this` in a temporary scope level with a reference to the scope type of the
    /// list `name`.
    pub fn replace_list_entry(&mut self, name: &Token) {
        let entry = ScopeEntry::Named(self.named_list_index(name));
        // The `limit` of the iterator may already have checked this object
        self.replace_entry(entry, self.this_place());
    }

    /// Replace the `this` in a temporary scope level with a reference to the scope type of the
    /// local variable list `name`.
    pub fn replace_local_list_entry(&mut self, name: &Token) {
        let entry = ScopeEntry::Named(self.local_list_index(name));
        // The `limit` of the iterator may already have checked this object
        self.replace_entry(entry, self.this_place());
    }

    /// Get the internal index of named scope `name`, either its existing index or a newly created one.
    ///
    /// If a new index has to be created, and `strict_scopes` is on, then a warning will be emitted.
    #[doc(hidden)]
    fn named_index(&mut self, name: &Text, token: &Token) -> usize {
        if let Some((idx, t)) = self.known.find(NameKind::Scope, name) {
            if t == Temporary::Wiped && !self.no_warn {
                let msg = format!("`scope:{name}` was temporary and is no longer available here");
                self.log_traceback(err(ErrorKey::TemporaryScope).weak().msg(msg).loc(token)).push();
            }
            self.warn_overwritten(NameKind::Scope, name, idx, token);
            self.warn_unset(name, idx, token, None);
            idx
        } else {
            self.unknown_name(NameKind::Scope, name, token)
        }
    }

    /// Expect `scope:name` to be available to a localization that uses it, and (with strict scopes)
    /// warn if it isn't.
    #[allow(clippy::indexing_slicing)] // invariant guarantees no panic
    pub fn expect_scope_in_text(&mut self, token: &Token) {
        let name = token.text();
        if self.missing_in_text.contains(name)
            || self.known.find(NameKind::Scope, name).is_some_and(|(_, t)| t != Temporary::Wiped)
        {
            return;
        }
        let known = self.known.clone();
        let idx = self.named_index(name, token);
        if self.is_input[idx].is_none() {
            self.missing_in_text.insert(name.clone());
            self.known = known;
        }
    }

    /// Get the internal index of local variable `name`, either its existing index or a newly created one.
    ///
    /// If a new index has to be created, and `strict_scopes` is on, then a warning will be emitted.
    #[doc(hidden)]
    fn local_index(&mut self, name: &Text, token: &Token) -> usize {
        if let Some((idx, _)) = self.known.find(NameKind::Local, name) {
            self.warn_overwritten(NameKind::Local, name, idx, token);
            idx
        } else {
            self.unknown_name(NameKind::Local, name, token)
        }
    }

    /// If the script saved something under `name`, and a scripted effect or trigger replaced it since
    /// then, warn that `token` does not refer to what was saved. `idx` is the current entry.
    #[doc(hidden)]
    fn warn_overwritten(&mut self, kind: NameKind, name: &Text, idx: usize, token: &Token) {
        // Only the first use is reported
        let Some(overwrite) = self.callee_saves.get_mut(&idx).and_then(Option::take) else {
            return;
        };
        if !self.no_warn {
            let Overwrite { saved, replaced, call } = overwrite;
            let msg = format!("`{}` was overwritten by `{call}`", report_name(kind, name));
            let info = "scripted effects and triggers share these names with their caller. Use a different name in one of them";
            warn(ErrorKey::OverwrittenName)
                .msg(msg)
                .info(info)
                .loc(token)
                .loc_msg(saved, "saved here")
                .loc_msg(replaced, "overwritten here")
                .loc_msg(call, "when called from here")
                .push();
        }
    }

    /// Declare that a separate block of script starts here, if we are not inside of one. What was
    /// saved in earlier blocks is meant to be updated by later ones.
    pub fn start_block(&mut self) {
        if self.scope_stack.len() == 1 {
            self.block_start = self.named.len();
        }
    }

    /// The callee with scope context `other` saves its entry `oidx` under `name`. Return what that
    /// replaces, if it is something else that was saved here.
    #[doc(hidden)]
    fn overwrite_by_callee(
        &self,
        other: &ScopeContext,
        kind: NameKind,
        name: &Text,
        oidx: usize,
        call: &Token,
        data: &Everything,
    ) -> Option<Overwrite> {
        let (idx, temp) = self.known.find(kind, name)?;
        // If the callee uses the old value, then it's meant to update it. If it checks whether there is
        // one, then it replaces it on purpose, or restores it afterwards.
        let key = (kind, name.clone());
        let is_update = other.inputs.contains_key(&key) || other.examined.contains(&key);
        // A local variable that the callee only sets sometimes has a default value from the caller
        let is_default = kind == NameKind::Local && other.saved_in_some_branches.contains(&oidx);
        if temp == Temporary::Wiped
            || idx < self.block_start
            || is_update
            || is_default
            || other.saved_if_absent.contains(&oidx)
        {
            return None;
        }
        if let Some(earlier) = self.callee_saves.get(&idx) {
            return earlier.clone();
        }
        let saved = self.saved_at.get(&idx)?.clone();
        let replaced = other.saved_at.get(&oidx)?.clone();
        let adopt_name = |oidx: usize| self.place_of_input(other, oidx);
        let place = self.adopt_place(&other.named_place(oidx), &adopt_name, data);
        let is_same = place.is_some_and(|place| place == self.named_place(idx));
        (!is_same).then(|| Overwrite { saved, replaced, call: call.clone() })
    }

    /// Create an index for a name that is used but not known, and warn about it if it can't come
    /// from the caller.
    #[doc(hidden)]
    fn unknown_name(&mut self, kind: NameKind, name: &Text, token: &Token) -> usize {
        let cleared_at = self.cleared_at(kind, name);
        let absent_at = self.absent_at(kind, name);
        if !self.strict_scopes && cleared_at.is_none() && absent_at.is_none() {
            return self.bind_input(kind, name, token);
        }
        if !self.no_warn {
            let prefix = match kind {
                NameKind::Scope => "scope",
                NameKind::Local => "local_var",
            };
            let builder = if let Some(absent_at) = absent_at {
                let msg = format!("`{prefix}:{name}` is not set here");
                let info = "this script only runs if the check for it found that it does not exist";
                let builder = err(ErrorKey::StrictScopes).msg(msg).info(info).loc(token);
                builder.loc_msg(absent_at, "checked here")
            } else if let Some(cleared_at) = cleared_at {
                let msg = format!("`{prefix}:{name}` is no longer set here");
                let builder = err(ErrorKey::StrictScopes).msg(msg).loc(token);
                builder.loc_msg(cleared_at, "cleared here")
            } else if let Some(saved_at) = self.saved_in_other_branch(kind, name) {
                let msg = format!("`{prefix}:{name}` is not available in this branch");
                let info = "it is only saved in another branch, and at most one of those branches is executed";
                let builder = err(ErrorKey::StrictScopes).msg(msg).info(info).loc(token);
                builder.loc_msg(saved_at, "saved here")
            } else {
                let msg = format!("{prefix}:{name} might not be available here");
                let mut builder = err(ErrorKey::StrictScopes).weak().msg(msg);
                let mut names: Vec<_> = self
                    .known
                    .get(kind)
                    .iter()
                    .filter(|(name, _)| self.known.find(kind, name).is_some())
                    .map(|(name, _)| name.as_str())
                    .collect();
                if names.len() <= MAX_SCOPE_NAME_LIST && !names.is_empty() {
                    names.sort_unstable();
                    let info = format!("available names are {}", stringify_choices(&names));
                    builder = builder.info(info);
                }
                builder.loc(token)
            };
            self.log_traceback(builder).push();
        }
        // Don't treat it as an input, because we already warned about it
        let entry = ScopeEntry::Scope(Scopes::all(), Reason::Token(token.clone()));
        self.bind_name(kind, name.clone(), entry, Temporary::No, None)
    }

    /// Same as [`Self::named_index()`], but for lists. No warning is emitted if a new list is created.
    /// Do warn if a temporary list was used after it was wiped.
    #[doc(hidden)]
    fn named_list_index(&mut self, name: &Token) -> usize {
        if let Some(&(idx, t)) = self.scope_list_names.get(name.as_str()) {
            if t == Temporary::Wiped {
                let msg = format!("list `{name}` was temporary and is no longer available here");
                self.log_traceback(err(ErrorKey::TemporaryScope).weak().msg(msg).loc(name)).push();
            }
            idx
        } else {
            let idx = self.named.len();
            self.scope_list_names.insert(name.text().clone(), (idx, Temporary::No));
            self.named.push(ScopeEntry::Scope(Scopes::all(), Reason::Token(name.clone())));
            self.is_input.push(Some(name.clone()));
            idx
        }
    }

    /// Same as [`Self::named_index()`], but for local variable lists.
    /// No warning is emitted if a new list is created.
    #[doc(hidden)]
    fn local_list_index(&mut self, name: &Token) -> usize {
        if let Some(&idx) = self.local_list_names.get(name.as_str()) {
            idx
        } else {
            let idx = self.named.len();
            self.local_list_names.insert(name.text().clone(), idx);
            self.named.push(ScopeEntry::Scope(Scopes::all(), Reason::Token(name.clone())));
            self.is_input.push(Some(name.clone()));
            idx
        }
    }

    /// Return true iff it's possible that `this` is the same type as one of the `scopes` types.
    pub fn can_be(&self, scopes: Scopes, data: &Everything) -> bool {
        self.scopes(data).intersects(scopes)
    }

    /// Record the scope types of `this` in `block`, to show them in an editor. Do this after
    /// validating the block, because that can narrow them down.
    pub fn record_hint(&self, block: &Block, data: &Everything) {
        if !self.no_warn && data.scope_hints.wants(block.loc) {
            data.scope_hints.add(block.loc, self.scopes(data));
        }
    }

    /// Record what `block` consists of, and the scope types of `this` in it, for completion in an
    /// editor. Do this after validating the block.
    pub fn record_block(&self, block: &Block, kind: BlockKind, data: &Everything) {
        if data.script_blocks.wants(block.loc) {
            data.script_blocks.add(block.loc, kind, self.scopes(data));
        }
    }

    /// Return the possible scope types of this scope level.
    // TODO: maybe specialize this function for performance?
    pub fn scopes(&self, data: &Everything) -> Scopes {
        self.scopes_reason(data).0
    }

    /// Return the possible scope types of this local variable.
    #[cfg(test)]
    pub fn local_variable_scopes(&self, name: &'static str, data: &Everything) -> Scopes {
        if let Some((idx, _)) = self.known.find(NameKind::Local, &name.into()) {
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
        sc.places = vec![Place::Root];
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
            ScopeEntry::Variable(ref var, ref reason) => (data.variables.scopes(var), reason),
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
            ScopeEntry::Variable(var, reason) => (data.variables.scopes(var), reason),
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
            ScopeEntry::Variable(var, _) => data.variables.expect(var, reason.token(), scopes),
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
            ScopeEntry::Variable(var, _) => data.variables.expect(var, reason.token(), scopes),
            _ => unreachable!(),
        }
    }

    /// Warn if the named scope at `idx` was saved in a branch as something other than `scopes`.
    #[doc(hidden)]
    #[allow(clippy::indexing_slicing)]
    fn expect_alternatives(&mut self, idx: usize, scopes: Scopes, token: &Token) {
        let ScopeEntry::Scope(s, _) = self.named[idx] else { return };
        if !s.intersects(scopes) {
            return; // the caller reports this
        }
        let Some(alternatives) = self.alternatives.get_mut(&idx) else { return };
        if let Some(i) = alternatives.iter().position(|(s, _)| !s.intersects(scopes)) {
            let (s, reason) = alternatives.swap_remove(i);
            let msg = format!("`{token}` is for {scopes} but scope may be {s}");
            let msg2 = format!("in one of the branches, scope was {}", reason.msg());
            warn(ErrorKey::Scopes).weak().msg(msg).loc(token).loc_msg(reason.token(), msg2).push();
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
                    self.expect_alternatives(idx, scopes, reason.token());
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
                    self.expect_alternatives(idx, scopes, key);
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
                ScopeEntry::Variable(var, _) => return Some(var.clone()),
                _ => return None,
            }
        }
    }

    /// Return a reference to the variable `name` on the current `this`.
    pub fn variable_ref(&self, kind: VarKind, name: &Token, data: &Everything) -> VarRef {
        VarRef::new(kind, name.text().clone(), self.variable_owner(data))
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
            data.variables.scopes_from_sets(&var)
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

        // Compare restrictions on named scopes and local variables
        self.expect_inputs(other, key, data);
        self.check_required(other, key);
        for (kind, name) in &other.examined {
            if self.known.find(*kind, name).is_none() {
                self.examined.insert((*kind, name.clone()));
            }
        }
        // This must be done before their names become our names
        for link in self.unchecked_links(other, data) {
            self.need_link(link, Some(key));
        }
        for need in self.adopt_alive_needs(other, data) {
            self.resolve_alive_need(need, Some(key));
        }
        self.adopt_fired(other, data);
        for place in &other.known.cleared {
            let adopt_name = |oidx: usize| self.place_of_input(other, oidx);
            if let Some(place) = self.adopt_place(place, &adopt_name, data) {
                self.clear_place(place, data);
            }
        }
        // Take over the links that they set. The ones that they only checked are not included.
        for (place, oidx) in &other.known.links {
            if other.checked.contains(oidx) {
                continue;
            }
            let adopt_name = |oidx: usize| self.place_of_input(other, oidx);
            if let Some(place) = self.adopt_place(place, &adopt_name, data)
                && matches!(place, Place::Link(_))
            {
                let entry = ScopeEntry::Scope(Scopes::all(), Reason::Token(key.clone()));
                let idx = self.add_entry(entry);
                self.known.cleared.remove(&place);
                self.forget_dead(&place);
                self.known.links.insert(place, idx);
            }
        }
        // This must be done after forgetting the deaths of objects that they replaced
        for place in other.known.dead.keys() {
            let adopt_name = |oidx: usize| self.place_of_input(other, oidx);
            if let Some(place) = self.adopt_place(place, &adopt_name, data) {
                self.mark_dead(place, key);
            }
        }
        for kind in [NameKind::Scope, NameKind::Local] {
            for (name, &(oidx, otemp)) in other.known.get(kind) {
                let (s, reason) = other.resolve_named(oidx, data);
                if other.saved_at.contains_key(&oidx) {
                    // Their names now become our names.
                    let entry = ScopeEntry::Scope(s, reason.clone());
                    let overwrite = self.overwrite_by_callee(other, kind, name, oidx, key, data);
                    let is_unset = self.is_left_unset_by(other, kind, name, oidx);
                    let idx = self.bind_name(kind, name.clone(), entry, otemp, Some(key.clone()));
                    if let Some(iterator) = is_unset {
                        self.mark_unset(name, idx, iterator);
                    }
                    self.callee_saves.insert(idx, overwrite);
                    if other.uncertain.contains(&oidx) {
                        self.mark_uncertain(idx, idx);
                    }
                    if other.saved_if_absent.contains(&oidx) {
                        self.saved_if_absent.insert(idx);
                    }
                    if other.saved_in_some_branches.contains(&oidx) {
                        self.saved_in_some_branches.insert(idx);
                    }
                } else if other.is_input[oidx].is_none()
                    && let Some((idx, t)) = self.known.find(kind, name)
                    && t != Temporary::Wiped
                {
                    // They only checked whether it exists, so it is still ours.
                    self.expect_named3(idx, s, reason, key, &report_name(kind, name), data);
                }
            }
        }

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
                self.scope_list_names.insert(name.clone(), (self.named.len(), otemp));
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
                self.local_list_names.insert(name.clone(), self.named.len());
                self.named.push(ScopeEntry::Scope(s, reason.clone()));
                self.is_input.push(other.is_input[oidx].clone());
            }
        }
    }

    /// Compare the names that `other` must get from its caller to the names that are known here.
    #[allow(clippy::indexing_slicing)] // invariant guarantees no panic
    fn expect_inputs(&mut self, other: &ScopeContext, key: &Token, data: &Everything) {
        for ((kind, name), &oidx) in &other.inputs {
            let kind = *kind;
            let report = report_name(kind, name);
            let (s, reason) = other.resolve_named(oidx, data);
            if let Some((idx, t)) = self.known.find(kind, name) {
                if t == Temporary::Wiped {
                    let msg = format!(
                        "`{key}` expects {report} to be set but {report} was temporary and is no longer available here"
                    );
                    err(ErrorKey::TemporaryScope).weak().msg(msg).loc(key).push();
                }
                // If the contract requires it, then `check_required()` reports it
                let is_required = other.required.iter().any(|((k, n), _)| *k == kind && n == name);
                if kind == NameKind::Scope
                    && !(is_required && self.may_be_unset(idx))
                    && let Some(token) = &other.is_input[oidx]
                {
                    self.warn_unset(name, idx, token, Some(key));
                }
                self.expect_named3(idx, s, reason, key, &report, data);
                continue;
            }
            // An earlier iteration of our loop may have saved the name for them.
            let is_sibling = other.sibling_inputs.contains(&(kind, name.clone()));
            if self.loop_depth > 0 && is_sibling {
                continue;
            }
            let Some(token) = &other.is_input[oidx] else { continue };
            let cleared_at = self.cleared_at(kind, name);
            let absent_at = self.absent_at(kind, name);
            if self.strict_scopes || cleared_at.is_some() || absent_at.is_some() {
                let msg = format!("`{key}` expects {report} to be set");
                let mut builder =
                    warn(ErrorKey::StrictScopes).msg(msg).loc(key).loc_msg(token, "here");
                if let Some(absent_at) = absent_at {
                    builder = builder.loc_msg(absent_at, "checked here that it does not exist");
                } else if let Some(cleared_at) = cleared_at {
                    builder = builder.loc_msg(cleared_at, "cleared here");
                } else if let Some(saved_at) = self.saved_in_other_branch(kind, name) {
                    builder = builder.loc_msg(saved_at, "only saved in another branch, here");
                }
                self.log_traceback(builder).push();
            } else {
                let idx = self.bind_input(kind, name, token);
                self.named[idx] = ScopeEntry::Scope(s, reason.clone());
                if is_sibling {
                    self.sibling_inputs.insert((kind, name.clone()));
                }
            }
        }
    }
}

impl Fired {
    /// Return the `ScopeContext` to validate it with.
    fn into_scope_context(self) -> ScopeContext {
        let mut sc = self.sc;
        sc.rebase_places(&self.root);
        sc.strict_scopes = true;
        sc
    }

    fn validate(self, data: &Everything) {
        let trace = self.trace.clone();
        let mut sc = self.into_scope_context();
        match &trace {
            ActionOrEvent::Event(token, _, _) => data.event_validate_call(token, &mut sc),
            ActionOrEvent::Action(token) => {
                data.on_actions.validate_call(token, data, &mut sc);
            }
        }
    }
}

fn report_name(kind: NameKind, name: &str) -> String {
    match kind {
        NameKind::Scope => format!("scope:{name}"),
        NameKind::Local => format!("local_var:{name}"),
    }
}

/// Separates the conditions in the pseudo-links made by [`ScopeContext::exists_item()`].
const CONDITION_SEPARATOR: &str = "\u{1f}";

/// The fields of iterators that determine which items they go through, apart from the `limit`.
const ITERATOR_SELECTORS: &[&str] =
    &["list", "variable", "global_variable", "local_variable", "type", "parent"];

/// This is not a real place. A link to it that is known to exist stands for the fact that the named
/// scope `name` is set.
fn set_place(name: &Text) -> Place {
    Place::link(Place::Global, &format!("<set>:{name}").into())
}

/// The start of the pseudo-links that stand for the fact that the iterator `name` finds an item.
fn found_prefix(name: &Token) -> String {
    format!("<found>:{}:", name.as_str().to_ascii_lowercase())
}

/// Return the script of `item` in a form that can be compared to that of other items.
fn describe_item(item: &BlockItem) -> String {
    fn describe_block(block: &Block) -> String {
        let items: Vec<_> = block.iter_items().map(describe_item).collect();
        format!("{{{}}}", items.join(" "))
    }

    match item {
        BlockItem::Value(token) => token.as_str().to_ascii_lowercase(),
        BlockItem::Block(block) => describe_block(block),
        BlockItem::Field(Field(key, cmp, bv)) => {
            // If it's true with `?=`, then it's also true with `=`
            let cmp = cmp.to_string().replace("?=", "=");
            let value = match bv {
                BV::Value(token) => token.as_str().to_ascii_lowercase(),
                BV::Block(block) => describe_block(block),
            };
            format!("{}{cmp}{value}", key.as_str().to_ascii_lowercase())
        }
    }
}

/// Make the names in `facts` known, unless they already are.
fn add_existing(known: &mut KnownNames, facts: &Facts) {
    for (key, &idx) in facts {
        known.absent.remove(key);
        let (kind, name) = key;
        if known.find(*kind, name).is_none() {
            known.get_mut(*kind).insert(name.clone(), (idx, Temporary::No));
        }
    }
}

/// Make the links in `facts` known, unless they already are.
fn add_links(known: &mut KnownNames, facts: &LinkFacts) {
    for (place, &idx) in facts {
        known.links.entry(place.clone()).or_insert(idx);
    }
}
/// Apply `findings` to the names in `known`.
fn add_findings(known: &mut KnownNames, findings: Option<&Findings>) {
    if let Some(findings) = findings {
        add_existing(known, &findings.exists);
        add_links(known, &findings.links);
        for (key, &idx) in &findings.absent {
            known.absent.entry(key.clone()).or_insert(idx);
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

    /// Return true iff field `key` is another branch of the sequence in progress.
    pub fn continues(&self, key: &Token) -> bool {
        self.open
            && !self.exhaustive
            && (key.lowercase_is(self.key_else) || key.lowercase_is(self.key_elseif))
    }

    /// Return true iff there is a sequence in progress in which possibly no branch is executed.
    pub fn may_skip_all(&self) -> bool {
        self.open && !self.exhaustive
    }

    /// Return true iff there is a sequence in progress.
    pub fn is_open(&self) -> bool {
        self.open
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
    use std::path::Path;

    use super::*;
    use crate::effect::validate_effect;
    use crate::fileset::FileKind;
    use crate::on_action::on_action_scopecontext;
    use crate::parse::pdxfile::parse_pdx_internal;
    use crate::tooltipped::Tooltipped;
    use crate::trigger::validate_trigger;
    use crate::validate::validate_scope_chain;

    fn token(s: &str) -> Token {
        Token::new(s, Loc::for_file(Path::new("test"), FileKind::Mod, Path::new("test")))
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
        assert!(!sc.known.scopes.contains_key("x"));
        assert!(sc.saved_in_other_branch(NameKind::Scope, &"x".into()).is_some());
    }

    #[test]
    fn resaved_scope_has_original_binding_in_other_branch() {
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.define_name("x", Scopes::State, token("x"));
        let original = sc.known.scopes["x"];
        enter_second_branch(&mut sc);
        assert_eq!(sc.known.scopes["x"], original);
    }

    #[test]
    fn scope_saved_in_condition_reaches_other_branch() {
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.start_branches();
        sc.save_current_scope(&token("x"), Temporary::Yes);
        sc.branch_condition_done(true);
        sc.next_branch();
        assert!(sc.known.scopes.contains_key("x"));
    }

    #[test]
    fn loop_carries_saved_scope_to_other_branch() {
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.enter_loop();
        enter_second_branch(&mut sc);
        assert!(sc.known.scopes.contains_key("x"));
    }

    /// Validate `exists = scope:x` or its negation as the condition of the first of two branches.
    fn check_in_condition(sc: &mut ScopeContext, negated: bool) {
        let checkpoint = sc.checkpoint();
        sc.start_branches();
        sc.exists_scope("x", token("scope:x"));
        let check = sc.take_check();
        sc.forget_checks(checkpoint);
        sc.set_check(if negated { check.negate() } else { check });
        sc.assume_check();
        sc.branch_condition_done(true);
    }

    #[test]
    fn checked_scope_is_known_only_where_the_check_passed() {
        for negated in [false, true] {
            let data = no_data();
            let mut sc = ScopeContext::new(Scopes::Country, token("root"));
            check_in_condition(&mut sc, negated);
            assert_eq!(sc.known.scopes.contains_key("x"), !negated);
            sc.next_branch();
            assert_eq!(sc.known.scopes.contains_key("x"), negated);
            sc.finish_branches(true, &data);
            assert!(!sc.known.scopes.contains_key("x"));
        }
    }

    #[test]
    fn scope_saved_if_missing_is_known_afterwards() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        check_in_condition(&mut sc, true);
        sc.save_current_scope(&token("x"), Temporary::No);
        sc.finish_branches(false, &data);
        assert!(sc.known.scopes.contains_key("x"));
    }

    #[test]
    fn scope_is_absent_only_where_the_check_failed() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.define_name("x", Scopes::State, token("x"));
        sc.start_branches();
        sc.exists_scope("x", token("scope:x"));
        sc.false_if_no_scope(&token("x"));
        sc.branch_condition_done(true);
        assert!(sc.known.find(NameKind::Scope, &"x".into()).is_some());
        sc.next_branch();
        assert!(sc.known.find(NameKind::Scope, &"x".into()).is_none());
        sc.finish_branches(true, &data);
        assert_eq!(sc.is_name_defined("x", &data), Some(Scopes::State));
    }

    #[test]
    fn scope_saved_as_other_type_in_a_branch_is_reported_once() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.define_name("x", Scopes::Country, token("x"));
        sc.start_branches();
        sc.define_name("x", Scopes::State, token("x"));
        sc.finish_branches(false, &data);
        let idx = sc.named_index(&"x".into(), &token("scope:x"));
        assert_eq!(sc.alternatives[&idx].len(), 2);
        sc.expect_named(idx, Scopes::Country, &Reason::Token(token("t")), &data);
        assert_eq!(sc.alternatives[&idx].len(), 1);
        assert_eq!(sc.alternatives[&idx][0].0, Scopes::Country);
    }

    #[test]
    fn any_logic_assumes_earlier_triggers_are_false() {
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        let checkpoint = sc.checkpoint();
        sc.exists_scope("x", token("scope:x"));
        let missing = sc.take_check().negate();
        sc.forget_checks(checkpoint);
        let mut builder = CheckBuilder::new(CheckLogic::Any);
        builder.add(missing, &mut sc);
        assert!(sc.known.scopes.contains_key("x"));
        let check = builder.finish();
        assert!(check.if_true.unwrap().exists.is_empty());
        assert_eq!(check.if_false.unwrap().exists.len(), 1);
    }

    #[test]
    fn input_keeps_its_type_when_overwritten() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.define_name("x", Scopes::Country, token("x"));
        let mut callee = callee();
        let idx = callee.named_index(&"x".into(), &token("scope:x"));
        callee.expect_named(idx, Scopes::Country, &Reason::Token(token("t")), &data);
        callee.define_name_token("x", Scopes::State, token("x"), Temporary::No);
        assert_eq!(
            callee.resolve_named(callee.inputs[&(NameKind::Scope, "x".into())], &data).0,
            Scopes::Country
        );
        sc.expect_compatibility(&callee, &token("callee"), &data);
        assert_eq!(sc.is_name_defined("x", &data), Some(Scopes::State));
    }

    #[test]
    fn scope_cleared_in_callee_is_cleared_in_caller() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.define_name("x", Scopes::State, token("x"));
        let mut callee = callee();
        callee.clear_scope(&token("x"));
        sc.expect_compatibility(&callee, &token("callee"), &data);
        assert_eq!(sc.is_name_defined("x", &data), None);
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
    fn scope_missing_from_text_is_still_missing_from_script() {
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.expect_scope_in_text(&token("x"));
        assert!(sc.missing_in_text.contains("x"));
        assert!(!sc.known.scopes.contains_key("x"));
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
        callee.exists_local_list(&token("l"));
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

    /// Validate `script` as a trigger, and continue on the assumption that it is true.
    fn assume(sc: &mut ScopeContext, script: &'static str, data: &Everything) {
        let block = parse_pdx_internal(script, "test");
        validate_trigger(&block, data, sc, Tooltipped::No);
    }

    /// Is it known that the last link in `chain` exists?
    fn exists(sc: &mut ScopeContext, chain: &str, data: &Everything) -> bool {
        sc.open_builder();
        assert!(validate_scope_chain(&token(chain), data, sc, false));
        let place = sc.this_place();
        sc.close();
        sc.known.links.contains_key(&place)
    }

    /// Is it known that `chain` exists if `script` is true?
    fn proves(script: &'static str, chain: &str) -> bool {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        assume(&mut sc, script, &data);
        exists(&mut sc, chain, &data)
    }

    #[test]
    fn check_proves_every_link_in_the_chain() {
        for script in [
            "exists = overlord.power_bloc",
            "overlord.power_bloc ?= { always = yes }",
            "overlord.power_bloc = { always = yes }",
            "overlord = { exists = power_bloc }",
        ] {
            assert!(proves(script, "overlord"), "{script}");
            assert!(proves(script, "root.overlord.power_bloc"), "{script}");
            assert!(!proves(script, "power_bloc"), "{script}");
        }
    }

    #[test]
    fn link_check_follows_logic() {
        assert!(!proves("NOT = { exists = heir }", "heir"));
        assert!(!proves("NOT = { heir = { always = no } }", "heir"));
        assert!(!proves("NOT = { heir ?= { always = no } }", "heir"));
        assert!(proves("NOT = { NOT = { exists = heir } }", "heir"));
        assert!(!proves("OR = { exists = heir exists = power_bloc }", "heir"));
        assert!(proves(
            "OR = { exists = heir AND = { exists = power_bloc exists = heir } }",
            "heir"
        ));
    }

    #[test]
    fn comparison_proves_link_if_true() {
        assert!(proves("overlord ?= root", "overlord"));
        assert!(proves("overlord = root", "overlord"));
        assert!(proves("overlord.gdp > 5", "overlord"));
        assert!(!proves("overlord != root", "overlord"));
        assert!(!proves("NOT = { overlord ?= root }", "overlord"));
    }

    /// Would using `chain` be reported after a check that `script` is true?
    fn warns(script: &'static str, chain: &str) -> bool {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        assume(&mut sc, script, &data);
        may_be_null(&mut sc, chain, &data)
    }

    fn may_be_null(sc: &mut ScopeContext, chain: &str, data: &Everything) -> bool {
        sc.open_builder();
        assert!(validate_scope_chain(&token(chain), data, sc, false));
        let result = sc.null_link.take().is_some();
        sc.close();
        result
    }

    #[test]
    fn unchecked_nullable_link_is_reported() {
        assert!(warns("always = yes", "power_bloc"));
        assert!(warns("always = yes", "capital.owner.heir"));
        assert!(!warns("always = yes", "capital"));
        assert!(!warns("exists = power_bloc", "power_bloc"));
        assert!(!warns("exists = power_bloc", "root.power_bloc.power_bloc_leader"));
    }

    #[test]
    fn triggers_and_iterators_imply_links() {
        assert!(!warns("is_in_power_bloc = yes", "power_bloc"));
        assert!(!warns("NOT = { is_in_power_bloc = no }", "power_bloc"));
        assert!(warns("is_in_power_bloc = no", "power_bloc"));
        assert!(warns("NOT = { is_in_power_bloc = yes }", "power_bloc"));
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::PowerBloc, token("root"));
        sc.open_iterator(Scopes::Country, &token("every_power_bloc_member"), &data);
        assert!(!may_be_null(&mut sc, "power_bloc", &data));
        assert!(may_be_null(&mut sc, "heir", &data));
        sc.close();
    }

    #[test]
    fn characters_can_lack_owner_and_interest_group() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Character, token("root"));
        assert!(may_be_null(&mut sc, "owner", &data));
        assert!(may_be_null(&mut sc, "interest_group", &data));
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.open_iterator(Scopes::Character, &token("every_scope_character"), &data);
        assert!(!may_be_null(&mut sc, "owner", &data));
        assert!(may_be_null(&mut sc, "interest_group", &data));
        sc.close();
    }

    /// Would using `chain` on the right-hand side be reported, with a character as `root`?
    fn warns_on_right(chain: &str) -> bool {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Character, token("root"));
        sc.open_builder();
        assert!(validate_scope_chain(&token(chain), &data, &mut sc, false));
        let result = sc.null_link.take().is_some_and(|link| link.is_needed_on_right);
        sc.close();
        result
    }

    #[test]
    fn some_links_are_needed_on_right() {
        assert!(!warns_on_right("interest_group"));
        assert!(!warns_on_right("interest_group.owner"));
        assert!(!warns_on_right("owner.ruler.interest_group"));
        assert!(warns_on_right("political_movement"));
        assert!(warns_on_right("interest_group.type"));
        assert!(warns_on_right("interest_group.leader.home_country"));
        assert!(warns_on_right("owner.ruler.interest_group.type"));
    }

    #[test]
    fn owner_can_be_the_country_itself() {
        assert!(!warns("enacting_any_law = yes", "owner.currently_enacting_law"));
        assert!(!warns("any_scope_character = { is_heir_of_own_country = yes }", "heir"));
        assert!(warns(
            "any_country = { any_scope_character = { is_heir_of_own_country = yes } }",
            "heir"
        ));
        assert!(warns("capital = { owner = { exists = heir } }", "heir"));
    }

    #[test]
    fn checks_on_owner_apply_in_fired_script() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.open_iterator(Scopes::Character, &token("every_scope_character"), &data);
        assume(&mut sc, "owner = { exists = heir }", &data);
        let fired = sc.root_for(ActionOrEvent::new_event(token("ev.1")), &data);
        let mut fired = fired.into_scope_context();
        sc.close();
        assert!(!may_be_null(&mut fired, "owner.heir", &data));
        assert!(may_be_null(&mut fired, "owner.power_bloc", &data));
        assert_eq!(fired.describe_links(), ["root.owner.heir"]);
    }

    #[test]
    fn link_that_was_set_outlasts_checks() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        let checkpoint = sc.checkpoint();
        assume(&mut sc, "exists = heir", &data);
        sc.set_link("power_bloc", &token("create_power_bloc"));
        sc.forget_checks(checkpoint);
        assert!(may_be_null(&mut sc, "heir", &data));
        assert!(!may_be_null(&mut sc, "power_bloc", &data));
    }

    #[test]
    fn on_action_can_imply_link_of_named_scope() {
        let data = no_data();
        let mut sc = on_action_scopecontext(&token("on_revolution_start")).unwrap();
        assert!(!may_be_null(&mut sc, "scope:target.civil_war_origin_country", &data));
        assert!(may_be_null(&mut sc, "civil_war_origin_country", &data));
    }

    /// For comparing with the result of [`unchecked()`]
    const NO_LINKS: [&str; 0] = [];

    /// Return the links that a scripted trigger consisting of `script` needs, and that are still
    /// unchecked if it's called after a check that `guard` is true.
    fn unchecked(guard: &'static str, script: &'static str) -> Vec<String> {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.define_name("x", Scopes::Country, token("x"));
        assume(&mut sc, guard, &data);
        let mut callee = callee();
        assume(&mut callee, script, &data);
        sc.expect_inputs(&callee, &token("callee"), &data);
        let links = sc.unchecked_links(&callee, &data);
        links.iter().map(|link| link.token.to_string()).collect()
    }

    #[test]
    fn callee_needs_links_from_caller() {
        let script = "power_bloc = { always = yes }";
        assert_eq!(unchecked("always = yes", script), ["power_bloc"]);
        assert_eq!(unchecked("exists = power_bloc", script), NO_LINKS);
        assert_eq!(unchecked("exists = scope:x.power_bloc", script), ["power_bloc"]);
        assert_eq!(unchecked("always = yes", "power_bloc ?= { always = yes }"), NO_LINKS);
        let script = "scope:x.power_bloc = { always = yes }";
        assert_eq!(unchecked("exists = power_bloc", script), ["power_bloc"]);
        assert_eq!(unchecked("exists = scope:x.power_bloc", script), NO_LINKS);
    }

    #[test]
    fn callee_needs_later_links_if_first_one_exists() {
        let script = "owner.power_bloc = { always = yes }";
        // The owner of a country is the country itself
        assert_eq!(unchecked("always = yes", script), ["power_bloc"]);
        assert_eq!(unchecked("exists = power_bloc", script), NO_LINKS);
        let data = no_data();
        let mut callee = callee();
        assume(&mut callee, script, &data);
        let mut sc = ScopeContext::new(Scopes::Character, token("root"));
        let links = sc.unchecked_links(&callee, &data);
        assert_eq!(links.len(), 1);
        assert!(links[0].token.is("owner"));
        assume(&mut sc, "exists = owner", &data);
        let links = sc.unchecked_links(&callee, &data);
        assert_eq!(links.len(), 1);
        assert!(links[0].token.is("power_bloc"));
    }

    #[test]
    fn callee_needs_links_of_name_that_it_checked() {
        let script = "exists = scope:x scope:x.power_bloc = { always = yes }";
        assert_eq!(unchecked("always = yes", script), ["power_bloc"]);
        assert_eq!(unchecked("exists = scope:x.power_bloc", script), NO_LINKS);
        let script = "exists = scope:y scope:y.power_bloc = { always = yes }";
        assert_eq!(unchecked("always = yes", script), NO_LINKS);
    }

    #[test]
    fn callee_only_needs_link_if_name_is_absent() {
        // The caller has `scope:x` but not `scope:y`
        let script =
            "trigger_if = { limit = { NOT = { exists = scope:x } } power_bloc = { always = yes } }";
        assert_eq!(unchecked("always = yes", script), NO_LINKS);
        let script =
            "trigger_if = { limit = { NOT = { exists = scope:y } } power_bloc = { always = yes } }";
        assert_eq!(unchecked("always = yes", script), ["power_bloc"]);
    }

    #[test]
    fn caller_decides_scope_type_for_callee() {
        // Only political movements can be without a culture
        let data = no_data();
        for (scopes, count) in [(Scopes::PoliticalMovement, 1), (Scopes::Character, 0)] {
            let sc = ScopeContext::new(scopes, token("root"));
            let mut callee = callee();
            assume(&mut callee, "culture = { always = yes }", &data);
            assert_eq!(callee.needed_links.len(), 1);
            assert_eq!(sc.unchecked_links(&callee, &data).len(), count);
        }
    }

    #[test]
    fn needed_links_are_passed_on_to_outer_caller() {
        let data = no_data();
        let mut inner = callee();
        assume(&mut inner, "scope:x.power_bloc = { always = yes }", &data);
        let mut outer = callee();
        outer.expect_compatibility(&inner, &token("inner"), &data);
        assert_eq!(outer.needed_links.len(), 1);
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.define_name("x", Scopes::Country, token("x"));
        assert_eq!(sc.unchecked_links(&outer, &data).len(), 1);
        assume(&mut sc, "exists = scope:x.power_bloc", &data);
        assert!(sc.unchecked_links(&outer, &data).is_empty());
    }

    #[test]
    fn callee_does_not_pass_on_its_own_objects() {
        let data = no_data();
        let mut callee = callee();
        callee.set_scripted_body(None);
        assume(&mut callee, "any_country = { power_bloc = { always = yes } }", &data);
        assert!(callee.needed_links.is_empty());
        // This depends on whether the caller has `scope:x`
        let script = "any_country = { trigger_if = { limit = { NOT = { exists = scope:x } } power_bloc = { always = yes } } }";
        assume(&mut callee, script, &data);
        assert_eq!(callee.needed_links.len(), 1);
    }

    #[test]
    fn checks_apply_in_fired_script() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.save_current_scope(&token("x"), Temporary::No);
        assume(&mut sc, "exists = heir", &data);
        sc.open_scope(Scopes::Country, token("other"));
        sc.save_current_scope(&token("y"), Temporary::No);
        assume(&mut sc, "exists = power_bloc", &data);
        let fired = sc.root_for(ActionOrEvent::new_event(token("ev.1")), &data);
        let mut fired = fired.into_scope_context();
        sc.close();
        assert!(!may_be_null(&mut fired, "power_bloc", &data));
        assert!(!may_be_null(&mut fired, "scope:y.power_bloc", &data));
        assert!(!may_be_null(&mut fired, "scope:x.heir", &data));
        assert!(may_be_null(&mut fired, "heir", &data));
        assert!(may_be_null(&mut fired, "scope:x.power_bloc", &data));
        assert_eq!(fired.describe_links(), ["root.power_bloc", "scope:x.heir"]);
    }

    /// Return a scope context for the body of a scripted effect.
    fn effect_body() -> ScopeContext {
        let mut callee = callee();
        callee.set_scripted_body(None);
        callee
    }

    /// Return the scope context of the event that `callee` fires, if it's called from `sc`.
    fn fired_by_callee(
        sc: &mut ScopeContext,
        callee: &ScopeContext,
        data: &Everything,
    ) -> ScopeContext {
        sc.expect_compatibility(callee, &token("callee"), data);
        sc.fired.pop().unwrap().into_scope_context()
    }

    #[test]
    fn checks_apply_in_script_fired_by_callee() {
        let data = no_data();
        let mut callee = effect_body();
        assume(&mut callee, "exists = heir", &data);
        callee.save_current_scope(&token("y"), Temporary::No);
        callee.fire_event(&token("ev.1"), &data);
        let mut outer = effect_body();
        assume(&mut outer, "exists = flagship", &data);
        outer.expect_compatibility(&callee, &token("callee"), &data);
        for callee in [callee, outer] {
            let mut sc = ScopeContext::new(Scopes::Country, token("root"));
            assume(&mut sc, "exists = power_bloc", &data);
            let mut fired = fired_by_callee(&mut sc, &callee, &data);
            assert!(!may_be_null(&mut fired, "heir", &data));
            assert!(!may_be_null(&mut fired, "power_bloc", &data));
            assert!(!may_be_null(&mut fired, "scope:y.heir", &data));
            assert!(!may_be_null(&mut fired, "scope:y.power_bloc", &data));
            assert!(may_be_null(&mut fired, "currently_enacting_law", &data));
        }
    }

    #[test]
    fn callee_can_fire_script_for_another_object() {
        let data = no_data();
        let mut callee = effect_body();
        callee.open_scope(Scopes::Country, token("other"));
        assume(&mut callee, "exists = heir", &data);
        callee.fire_event(&token("ev.1"), &data);
        callee.close();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.save_current_scope(&token("x"), Temporary::No);
        assume(&mut sc, "exists = power_bloc", &data);
        let mut fired = fired_by_callee(&mut sc, &callee, &data);
        assert!(!may_be_null(&mut fired, "heir", &data));
        assert!(may_be_null(&mut fired, "power_bloc", &data));
        assert!(!may_be_null(&mut fired, "scope:x.power_bloc", &data));
        assert!(may_be_null(&mut fired, "scope:x.heir", &data));
    }

    /// Validate `script` as effects.
    fn run(sc: &mut ScopeContext, script: &'static str, data: &Everything) {
        let block = parse_pdx_internal(script, "test");
        validate_effect(&block, data, sc, Tooltipped::No);
    }

    /// Can `chain` be null after `script`, if it was checked before?
    fn null_after(script: &'static str, chain: &str) -> bool {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.exists_links(Place::Root, "currently_enacting_law", &token("check"));
        sc.exists_links(Place::Root, "power_bloc.power_struggle_contender", &token("check"));
        run(&mut sc, script, &data);
        may_be_null(&mut sc, chain, &data)
    }

    #[test]
    fn effect_can_clear_link() {
        assert!(!null_after("", "currently_enacting_law"));
        assert!(null_after("cancel_enactment = yes", "currently_enacting_law"));
        assert!(!null_after("cancel_enactment = no", "currently_enacting_law"));
        assert!(!null_after("cancel_enactment = yes", "power_bloc"));
        assert!(null_after("leave_power_bloc = yes", "power_bloc.power_struggle_contender"));
        assert!(null_after("power_bloc = { destroy_power_bloc = yes }", "power_bloc"));
    }

    #[test]
    fn link_is_cleared_only_in_and_after_branch() {
        let script = "if = { limit = { is_player = yes } cancel_enactment = yes }";
        assert!(null_after(script, "currently_enacting_law"));
        let data = no_data();
        let mut sc = effect_body();
        let script = "if = { limit = { is_player = yes } cancel_enactment = yes } \
            else = { currently_enacting_law = { save_scope_as = law } }";
        run(&mut sc, script, &data);
        // The use in the `else` still depends on the caller
        assert_eq!(sc.needed_links.len(), 1);
    }

    #[test]
    fn callee_can_clear_link() {
        let data = no_data();
        let mut callee = effect_body();
        run(&mut callee, "cancel_enactment = yes", &data);
        callee.fire_event(&token("ev.1"), &data);
        run(&mut callee, "currently_enacting_law = { save_scope_as = law }", &data);
        // No caller can prevent this
        assert!(callee.needed_links.is_empty());
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        assume(&mut sc, "exists = currently_enacting_law exists = heir", &data);
        let mut fired = fired_by_callee(&mut sc, &callee, &data);
        for sc in [&mut sc, &mut fired] {
            assert!(may_be_null(sc, "currently_enacting_law", &data));
            assert!(!may_be_null(sc, "heir", &data));
        }
    }

    #[test]
    fn link_that_callee_set_again_is_not_cleared() {
        let data = no_data();
        let mut callee = effect_body();
        callee.clear_link("currently_enacting_law", &data);
        callee.set_link("currently_enacting_law", &token("start_enactment"));
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        assume(&mut sc, "exists = currently_enacting_law", &data);
        sc.expect_compatibility(&callee, &token("callee"), &data);
        assert!(!may_be_null(&mut sc, "currently_enacting_law", &data));
    }

    #[test]
    fn link_is_cleared_on_objects_that_may_be_the_same() {
        assert!(null_after("every_country = { leave_power_bloc = yes }", "power_bloc"));
        assert!(null_after(
            "every_country = { leave_power_bloc = yes }",
            "power_bloc.power_struggle_contender"
        ));
        assert!(!null_after("every_country = { cancel_enactment = yes }", "power_bloc"));
        assert!(null_after("every_power_bloc = { destroy_power_bloc = yes }", "power_bloc"));
    }

    #[test]
    fn different_countries_have_different_links() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        let script = "exists = c:GER.power_bloc exists = c:FRA.power_bloc";
        assume(&mut sc, script, &data);
        run(&mut sc, "c:GER = { leave_power_bloc = yes }", &data);
        assert!(may_be_null(&mut sc, "c:GER.power_bloc", &data));
        assert!(!may_be_null(&mut sc, "c:FRA.power_bloc", &data));
    }

    #[test]
    fn variable_is_cleared_on_objects_of_the_same_type() {
        let data = no_data();
        for (script, is_cleared) in [
            ("every_country = { remove_variable = a }", true),
            ("capital = { remove_variable = a }", false),
            ("every_country = { set_variable = a }", false),
        ] {
            let mut sc = ScopeContext::new(Scopes::Country, token("root"));
            assume(&mut sc, "has_variable = a", &data);
            run(&mut sc, script, &data);
            assert_eq!(may_be_null(&mut sc, "var:a", &data), is_cleared, "{script}");
        }
    }

    /// Return the links that a scripted effect consisting of `script` needs from its caller.
    fn needed_by(script: &'static str) -> Vec<String> {
        let mut sc = effect_body();
        run(&mut sc, script, &no_data());
        sc.needed_links.iter().map(|link| link.token.to_string()).collect()
    }

    #[test]
    fn country_tag_must_be_checked() {
        assert_eq!(needed_by("c:GER = { save_scope_as = x }"), ["c:GER"]);
        assert_eq!(needed_by("c:GER ?= { save_scope_as = x }"), NO_LINKS);
        assert_eq!(needed_by("if = { limit = { this = c:GER } }"), ["c:GER"]);
        assert_eq!(needed_by("if = { limit = { this ?= c:GER } }"), ["c:GER"]);
        assert_eq!(needed_by("if = { limit = { exists = c:GER this = c:GER } }"), NO_LINKS);
    }

    #[test]
    fn country_tag_in_argument_depends_on_effect() {
        assert_eq!(needed_by("end_truce = c:GER"), ["c:GER"]);
        assert_eq!(needed_by("annex = c:GER"), NO_LINKS);
        assert_eq!(needed_by("if = { limit = { is_subject_of = c:GER } }"), ["c:GER"]);
        assert_eq!(needed_by("if = { limit = { has_war_with = c:GER } }"), NO_LINKS);
        let script = "if = { limit = { has_war_with = c:GER } end_truce = c:GER }";
        assert_eq!(needed_by(script), NO_LINKS);
    }

    #[test]
    fn stored_link_must_be_checked() {
        for script in [
            "set_variable = { name = a value = heir }",
            "set_global_variable = { name = a value = heir }",
            "set_local_variable = { name = a value = heir }",
            "add_to_variable_list = { name = a target = heir }",
            "add_to_local_variable_list = { name = a target = heir }",
            "add_to_list = { name = a value = heir }",
            "add_to_variable_map = { name = a key = heir value = 1 }",
            "add_to_variable_map = { name = a key = 1 value = heir }",
        ] {
            let mut sc = effect_body();
            run(&mut sc, script, &no_data());
            assert_eq!(sc.needed_links.len(), 1, "{script}");
            assert!(sc.needed_links[0].is_stored, "{script}");
        }
        let script = "if = { limit = { exists = heir } set_variable = { name = a value = heir } }";
        assert_eq!(needed_by(script), NO_LINKS);
        assert_eq!(needed_by("set_variable = { name = a value = capital }"), NO_LINKS);
        assert_eq!(needed_by("remove_list_variable = { name = a target = heir }"), NO_LINKS);
    }

    #[test]
    fn limit_of_iterator_applies_to_saved_item() {
        let data = no_data();
        let null_after = |script| {
            let mut sc = ScopeContext::new(Scopes::Country, token("root"));
            run(&mut sc, script, &data);
            may_be_null(&mut sc, "scope:x.var:a", &data)
        };
        assert!(!null_after("random_country = { limit = { exists = var:a } save_scope_as = x }"));
        assert!(!null_after(
            "random_in_list = { variable = l limit = { exists = var:a } save_scope_as = x }"
        ));
        assert!(null_after("random_country = { save_scope_as = x }"));
        // This was only checked in a part of the iterator
        assert!(null_after(
            "random_country = { save_scope_as = x var:a ?= { save_scope_as = y } }"
        ));
        assert!(null_after(
            "random_country = { limit = { exists = var:a } save_scope_as = x remove_variable = a }"
        ));
    }

    /// Does `script` leave `scope:x` dead?
    fn is_dead_after(script: &'static str) -> bool {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        run(&mut sc, script, &data);
        let (idx, _) = sc.known.find(NameKind::Scope, &"x".into()).unwrap();
        sc.known.dead.contains_key(&sc.named_place(idx))
    }

    #[test]
    fn saved_object_can_be_dead() {
        assert!(is_dead_after("ruler = { save_scope_as = x kill_character = yes }"));
        assert!(is_dead_after("ruler = { save_scope_as = x } scope:x = { kill_character = yes }"));
        assert!(is_dead_after("c:GER ?= { save_scope_as = x } annex = c:GER"));
        assert!(is_dead_after("c:GER ?= { save_scope_as = x } annex = scope:x"));
        assert!(!is_dead_after("ruler = { kill_character = yes } ruler = { save_scope_as = x }"));
        assert!(!is_dead_after("ruler = { save_scope_as = x } heir ?= { kill_character = yes }"));
    }

    #[test]
    fn object_is_only_dead_if_effect_is_certain() {
        assert!(!is_dead_after(
            "ruler = { save_scope_as = x random = { chance = 5 kill_character = yes } }"
        ));
        assert!(!is_dead_after(
            "ruler = { save_scope_as = x if = { limit = { is_character_alive = yes } kill_character = yes } }"
        ));
        assert!(!is_dead_after(
            "ruler = { save_scope_as = x } show_as_tooltip = { scope:x = { kill_character = yes } }"
        ));
        assert!(!is_dead_after(
            "ruler = { save_scope_as = x } every_country = { scope:x = { kill_character = yes } }"
        ));
    }

    #[test]
    fn callee_can_kill_object_of_caller() {
        let data = no_data();
        let mut callee = effect_body();
        run(&mut callee, "kill_character = yes", &data);
        let mut sc = ScopeContext::new(Scopes::Character, token("root"));
        sc.expect_compatibility(&callee, &token("callee"), &data);
        assert!(sc.known.dead.contains_key(&Place::Root));
    }

    #[test]
    fn alive_check_applies_until_forgotten() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Character, token("root"));
        run(&mut sc, "kill_character = yes", &data);
        assert!(sc.killer(&Place::Root).is_some());
        let checkpoint = sc.checkpoint();
        assume(&mut sc, "is_character_alive = no", &data);
        assert!(sc.killer(&Place::Root).is_some());
        assume(&mut sc, "is_character_alive = yes", &data);
        assert!(sc.killer(&Place::Root).is_none());
        sc.forget_checks(checkpoint);
        assert!(sc.killer(&Place::Root).is_some());
    }

    #[test]
    fn dead_object_is_dead_in_fired_script() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        run(&mut sc, "ruler = { save_scope_as = x kill_character = yes }", &data);
        let fired = sc.root_for(ActionOrEvent::new_event(token("ev.1")), &data);
        let fired = fired.into_scope_context();
        assert_eq!(fired.signature(&data).dead, ["scope:x"]);

        let mut callee = effect_body();
        run(&mut callee, "scope:x = { kill_character = yes }", &data);
        callee.fire_event(&token("ev.1"), &data);
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        run(&mut sc, "ruler = { save_scope_as = x }", &data);
        let fired = fired_by_callee(&mut sc, &callee, &data);
        assert_eq!(fired.signature(&data).dead, ["scope:x"]);
    }

    /// How many uses of dead objects are there in a scripted effect consisting of `script`, if it's
    /// called after `before`?
    fn dead_uses(before: &'static str, script: &'static str) -> usize {
        let data = no_data();
        let mut callee = effect_body();
        run(&mut callee, script, &data);
        let mut outer = effect_body();
        outer.expect_compatibility(&callee, &token("callee"), &data);
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        run(&mut sc, before, &data);
        let count = |callee: &ScopeContext| {
            let needs = sc.adopt_alive_needs(callee, &data);
            needs.iter().filter(|need| sc.killer(&need.place).is_some()).count()
        };
        assert_eq!(count(&callee), count(&outer));
        count(&callee)
    }

    #[test]
    fn callee_can_use_dead_object_of_caller() {
        let kill = "c:GER ?= { save_scope_as = x } annex = scope:x";
        assert_eq!(dead_uses(kill, "scope:x = { add_treasury = 1 }"), 1);
        assert_eq!(dead_uses(kill, "set_variable = { name = a value = scope:x }"), 1);
        assert_eq!(dead_uses(kill, "add_treasury = 1"), 0);
        assert_eq!(
            dead_uses("c:GER ?= { save_scope_as = x }", "scope:x = { add_treasury = 1 }"),
            0
        );
        let script = "if = { limit = { scope:x = { is_country_alive = yes } } scope:x = { add_treasury = 1 } }";
        assert_eq!(dead_uses(kill, script), 0);
        let script = "c:FRA ?= { save_scope_as = x } scope:x = { add_treasury = 1 }";
        assert_eq!(dead_uses(kill, script), 0);
    }

    #[test]
    fn callee_can_replace_dead_object() {
        let kill = "set_variable = { name = v value = c:GER } annex = var:v";
        assert_eq!(dead_uses(kill, "var:v = { add_treasury = 1 }"), 1);
        let script = "set_variable = { name = v value = c:FRA } var:v = { add_treasury = 1 }";
        assert_eq!(dead_uses(kill, script), 0);
        let data = no_data();
        let mut callee = effect_body();
        run(&mut callee, script, &data);
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        run(&mut sc, kill, &data);
        assert_eq!(sc.known.dead.len(), 1);
        sc.expect_compatibility(&callee, &token("callee"), &data);
        assert!(sc.known.dead.is_empty());
    }

    /// Does a scripted effect consisting of `script` overwrite the `name` that was saved by `before`?
    fn overwrites(before: &'static str, script: &'static str, kind: NameKind) -> bool {
        let data = no_data();
        let mut callee = effect_body();
        run(&mut callee, script, &data);
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        run(&mut sc, before, &data);
        sc.expect_compatibility(&callee, &token("callee"), &data);
        let (idx, _) = sc.known.find(kind, &"x".into()).unwrap();
        sc.callee_saves.get(&idx).is_some_and(Option::is_some)
    }

    #[test]
    fn callee_can_overwrite_name() {
        let other = "capital = { save_scope_as = x }";
        assert!(overwrites("save_scope_as = x", other, NameKind::Scope));
        let temporary = "capital = { save_temporary_scope_as = x }";
        assert!(overwrites("save_scope_as = x", temporary, NameKind::Scope));
        // It's the same object
        assert!(!overwrites("save_scope_as = x", "save_scope_as = x", NameKind::Scope));
        // It's a result of the scripted effect
        assert!(!overwrites("", other, NameKind::Scope));
        let local = "set_local_variable = { name = x value = 1 }";
        assert!(overwrites(local, "set_local_variable = { name = x value = 2 }", NameKind::Local));
        // It's meant to update the value
        let update = "set_local_variable = { name = x value = { value = local_var:x add = 1 } }";
        assert!(!overwrites(local, update, NameKind::Local));
        // The value from the caller is a default
        let script =
            "if = { limit = { is_player = yes } set_local_variable = { name = x value = 2 } }";
        assert!(!overwrites(local, script, NameKind::Local));
        let script = "if = { limit = { is_player = yes } capital = { save_scope_as = x } }";
        assert!(overwrites("save_scope_as = x", script, NameKind::Scope));
        // It's only saved if the caller doesn't have it
        let script = "if = { limit = { NOT = { exists = scope:x } } random_country = { save_scope_as = x } }";
        assert!(!overwrites("save_scope_as = x", script, NameKind::Scope));
    }

    #[test]
    fn callee_can_replace_name_that_it_checked() {
        let replace = "if = { limit = { exists = scope:x } capital = { save_scope_as = x } }";
        assert!(!overwrites("save_scope_as = x", replace, NameKind::Scope));
        let restore = "if = { limit = { exists = scope:x } scope:x = { save_scope_as = y } } capital = { save_scope_as = x } scope:y ?= { save_scope_as = x }";
        assert!(!overwrites("save_scope_as = x", restore, NameKind::Scope));
        // This only checks what it saved itself
        let script = "capital = { save_scope_as = x } if = { limit = { exists = scope:x } add_treasury = 1 }";
        assert!(overwrites("save_scope_as = x", script, NameKind::Scope));
        // This checks another name
        let script = "if = { limit = { exists = scope:y } capital = { save_scope_as = x } }";
        assert!(overwrites("save_scope_as = x", script, NameKind::Scope));
    }

    #[test]
    fn nested_callee_can_replace_name_that_it_checked() {
        let data = no_data();
        let mut inner = effect_body();
        let script = "if = { limit = { exists = scope:x } capital = { save_scope_as = x } }";
        run(&mut inner, script, &data);
        let mut outer = effect_body();
        outer.expect_compatibility(&inner, &token("inner"), &data);
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        run(&mut sc, "save_scope_as = x", &data);
        sc.expect_compatibility(&outer, &token("outer"), &data);
        assert!(sc.callee_saves.values().all(Option::is_none));
    }

    #[test]
    fn callee_can_update_name_from_earlier_block() {
        let data = no_data();
        let mut callee = effect_body();
        run(&mut callee, "capital = { save_scope_as = x }", &data);
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        run(&mut sc, "save_scope_as = x", &data);
        run(&mut sc, "add_treasury = 1", &data);
        sc.expect_compatibility(&callee, &token("callee"), &data);
        assert!(sc.callee_saves.values().all(Option::is_none));
    }

    /// Run `before` and return whether `scope:x` is good enough for a contract after it.
    fn is_certain_after(before: &'static str) -> bool {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        run(&mut sc, before, &data);
        let (idx, _) = sc.known.find(NameKind::Scope, &"x".into()).unwrap();
        !sc.may_be_unset(idx)
    }

    #[test]
    fn saved_name_can_be_uncertain() {
        assert!(is_certain_after("capital = { save_scope_as = x }"));
        assert!(!is_certain_after("random_country = { save_scope_as = x }"));
        assert!(!is_certain_after("heir ?= { save_scope_as = x }"));
        assert!(!is_certain_after("if = { limit = { is_player = yes } save_scope_as = x }"));
        assert!(is_certain_after(
            "if = { limit = { is_player = yes } save_scope_as = x } else = { capital = { save_scope_as = x } }"
        ));
        // There was already a value before
        assert!(is_certain_after("save_scope_as = x random_country = { save_scope_as = x }"));
        assert!(is_certain_after(
            "save_scope_as = x every_country = { if = { limit = { is_player = yes } save_scope_as = x } }"
        ));
        // This sets it if it was not found
        assert!(is_certain_after(
            "random_country = { save_scope_as = x } if = { limit = { NOT = { exists = scope:x } } save_scope_as = x }"
        ));
    }

    #[test]
    fn check_makes_name_certain() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        run(&mut sc, "random_country = { save_scope_as = x }", &data);
        let (idx, _) = sc.known.find(NameKind::Scope, &"x".into()).unwrap();
        let checkpoint = sc.checkpoint();
        assume(&mut sc, "exists = scope:x", &data);
        assert!(!sc.may_be_unset(idx));
        sc.forget_checks(checkpoint);
        assert!(sc.may_be_unset(idx));
    }

    #[test]
    fn required_target_is_provided_by_caller() {
        let data = no_data();
        let mut callee = effect_body();
        callee.require_target(&token("scope:x.var:a"), &data);
        assert!(!may_be_null(&mut callee, "scope:x.var:a", &data));
        // The requirement is passed on
        let mut outer = effect_body();
        outer.expect_compatibility(&callee, &token("callee"), &data);
        assert_eq!(outer.required.len(), 1);
        for callee in [callee, outer] {
            let mut sc = ScopeContext::new(Scopes::Country, token("root"));
            sc.define_name("x", Scopes::Country, token("x"));
            assert_eq!(sc.unchecked_links(&callee, &data).len(), 1);
            assume(&mut sc, "exists = scope:x.var:a", &data);
            assert!(sc.unchecked_links(&callee, &data).is_empty());
        }
    }

    #[test]
    fn caller_can_rely_on_ensured_target() {
        let data = no_data();
        let mut callee = effect_body();
        run(&mut callee, "random_country = { save_scope_as = x }", &data);
        for (is_ensured, target) in [(false, "var:a"), (true, "var:a")] {
            if is_ensured {
                callee.ensure_target(&token(target), &data);
                callee.ensure_target(&token("scope:x"), &data);
            }
            let mut sc = ScopeContext::new(Scopes::Country, token("root"));
            sc.expect_compatibility(&callee, &token("callee"), &data);
            let (idx, _) = sc.known.find(NameKind::Scope, &"x".into()).unwrap();
            assert_eq!(sc.may_be_unset(idx), !is_ensured);
            assert_eq!(may_be_null(&mut sc, target, &data), !is_ensured);
        }
    }

    #[test]
    fn result_of_callee_can_be_replaced_by_another() {
        let data = no_data();
        let mut callee = effect_body();
        run(&mut callee, "capital = { save_scope_as = x }", &data);
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.expect_compatibility(&callee, &token("callee"), &data);
        sc.expect_compatibility(&callee, &token("callee"), &data);
        assert!(sc.callee_saves.values().all(Option::is_none));
    }

    #[test]
    fn effects_change_which_countries_exist() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        assert!(may_be_null(&mut sc, "c:GER", &data));
        run(&mut sc, "create_country = { tag = GER }", &data);
        assert!(!may_be_null(&mut sc, "c:GER", &data));
        run(&mut sc, "annex = c:GER", &data);
        assert!(may_be_null(&mut sc, "c:GER", &data));
        sc.ignore_country_tags();
        assert!(!may_be_null(&mut sc, "c:GER", &data));
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        run(&mut sc, "c:LUX ?= { change_tag = GER }", &data);
        assert!(!may_be_null(&mut sc, "c:GER", &data));
        assert!(may_be_null(&mut sc, "c:LUX", &data));
    }

    #[test]
    fn variable_must_be_checked() {
        assert_eq!(needed_by("var:x = { save_scope_as = y }"), ["var:x"]);
        assert_eq!(needed_by("var:x ?= { save_scope_as = y }"), NO_LINKS);
        assert_eq!(needed_by("if = { limit = { this ?= var:x } }"), ["var:x"]);
        assert_eq!(needed_by("if = { limit = { has_variable = x this = var:x } }"), NO_LINKS);
        assert_eq!(needed_by("if = { limit = { exists = var:x var:x = 1 } }"), NO_LINKS);
        assert_eq!(needed_by("if = { limit = { has_global_variable = x var:x = 1 } }"), ["var:x"]);
        assert_eq!(needed_by("change_variable = { name = x add = 1 }"), ["var:x"]);
        assert_eq!(needed_by("set_variable = { name = y value = var:x }"), ["var:x"]);
    }

    #[test]
    fn effects_set_and_remove_variables() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        let script = "if = { limit = { NOT = { has_variable = x } } set_variable = x }";
        run(&mut sc, script, &data);
        assert!(!may_be_null(&mut sc, "var:x", &data));
        run(&mut sc, "remove_variable = x", &data);
        assert!(may_be_null(&mut sc, "var:x", &data));
        let mut callee = effect_body();
        run(&mut callee, "set_variable = { name = x value = 1 }", &data);
        sc.expect_compatibility(&callee, &token("callee"), &data);
        assert!(!may_be_null(&mut sc, "var:x", &data));
        assert!(may_be_null(&mut sc, "capital.var:x", &data));
    }

    /// Is `scope:x` certain to be set by `script`, if `guard` was true before it and `check` after it?
    fn sets_x(guard: &'static str, script: &'static str, check: &'static str) -> bool {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        assume(&mut sc, guard, &data);
        run(&mut sc, script, &data);
        assume(&mut sc, check, &data);
        sc.is_set(&"x".into())
    }

    #[test]
    fn iterator_may_not_match_anything() {
        let limited =
            "random_interest_group = { limit = { is_in_government = yes } save_scope_as = x }";
        assert!(!sets_x("", limited, ""));
        assert!(sets_x("", limited, "exists = scope:x"));
        assert!(sets_x("", "random_interest_group = { save_scope_as = x }", ""));
        assert!(sets_x("any_interest_group = { is_in_government = yes }", limited, ""));
        assert!(!sets_x("any_interest_group = { is_in_government = no }", limited, ""));
        assert!(!sets_x("NOT = { any_interest_group = { is_in_government = yes } }", limited, ""));
    }

    #[test]
    fn iterator_or_script_can_have_fallback() {
        let script = "random_interest_group = { limit = { is_in_government = yes } \
            alternative_limit = { always = yes } save_scope_as = x }";
        assert!(sets_x("", script, ""));
        let script = "random_interest_group = { limit = { is_in_government = yes } \
            alternative_limit = { is_in_government = no } save_scope_as = x }";
        assert!(!sets_x("", script, ""));
        let script = "save_scope_as = x \
            random_interest_group = { limit = { is_in_government = yes } save_scope_as = x }";
        assert!(sets_x("", script, ""));
        let script = "random_interest_group = { limit = { is_in_government = yes } save_scope_as = x } \
            if = { limit = { NOT = { exists = scope:x } } random_interest_group = { save_scope_as = x } }";
        assert!(sets_x("", script, ""));
    }

    #[test]
    fn callee_can_leave_scope_unset() {
        let data = no_data();
        let mut callee = effect_body();
        let script =
            "random_interest_group = { limit = { is_in_government = yes } save_scope_as = x }";
        run(&mut callee, script, &data);
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.expect_compatibility(&callee, &token("callee"), &data);
        assert!(!sc.is_set(&"x".into()));
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        run(&mut sc, "save_scope_as = x", &data);
        sc.expect_compatibility(&callee, &token("callee"), &data);
        assert!(sc.is_set(&"x".into()));
    }

    /// Return the names of the modifiers that a scripted effect consisting of `script` needs its
    /// caller to check.
    fn needed_modifiers(script: &'static str, tooltipped: Tooltipped) -> Vec<String> {
        let mut sc = effect_body();
        let block = parse_pdx_internal(script, "test");
        validate_effect(&block, &no_data(), &mut sc, tooltipped);
        let links = sc.needed_links.iter();
        links.filter_map(|link| modifier_in_link(link.token.as_str())).map(str::to_owned).collect()
    }

    #[test]
    fn removing_modifier_in_tooltip_needs_check() {
        let shown = |script| needed_modifiers(script, Tooltipped::Yes);
        assert_eq!(shown("remove_modifier = m"), ["m"]);
        assert_eq!(needed_modifiers("remove_modifier = m", Tooltipped::No), NO_LINKS);
        assert_eq!(shown("hidden_effect = { remove_modifier = m }"), NO_LINKS);
        assert_eq!(shown("if = { limit = { has_modifier = m } remove_modifier = m }"), NO_LINKS);
        assert_eq!(shown("if = { limit = { has_modifier = n } remove_modifier = m }"), ["m"]);
        let script = "if = { limit = { NOT = { has_modifier = m } } add_treasury = 1 } \
            else = { remove_modifier = m }";
        assert_eq!(shown(script), NO_LINKS);
        // The tooltip does not execute the first effect
        assert_eq!(shown("add_modifier = { name = m } remove_modifier = m"), ["m"]);
    }

    #[test]
    fn setting_variable_forgets_links_of_old_value() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        assume(&mut sc, "exists = var:x.capital.var:y", &data);
        assert!(!may_be_null(&mut sc, "var:x.capital.var:y", &data));
        run(&mut sc, "set_variable = { name = x value = this }", &data);
        assert!(!may_be_null(&mut sc, "var:x", &data));
        assert!(may_be_null(&mut sc, "var:x.capital.var:y", &data));
    }

    #[test]
    fn link_check_in_iterator_is_about_another_object() {
        assert!(!proves("any_country = { exists = heir }", "heir"));
        assert!(proves("any_country = { prev = { exists = heir } }", "heir"));
    }

    #[test]
    fn link_check_applies_to_absolute_scopes_and_variables() {
        assert!(proves("exists = c:GBR.heir", "c:GBR.heir"));
        assert!(!proves("exists = c:GBR.heir", "c:FRA.heir"));
        assert!(proves("exists = var:x", "root.var:x"));
    }

    #[test]
    fn link_check_applies_to_the_saved_object() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.save_current_scope(&token("x"), Temporary::No);
        assume(&mut sc, "exists = heir", &data);
        assert!(exists(&mut sc, "scope:x.heir", &data));
        sc.open_scope(Scopes::Country, token("other"));
        sc.save_current_scope(&token("x"), Temporary::No);
        assert!(!exists(&mut sc, "scope:x.heir", &data));
        assert!(!exists(&mut sc, "heir", &data));
        sc.close();
        assert!(exists(&mut sc, "heir", &data));
    }

    #[test]
    fn link_is_known_only_where_the_check_passed() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.start_branches();
        assume(&mut sc, "NOT = { exists = heir }", &data);
        sc.branch_condition_done(true);
        assert!(!exists(&mut sc, "heir", &data));
        sc.next_branch();
        assert!(exists(&mut sc, "heir", &data));
        sc.finish_branches(true, &data);
        assert!(!exists(&mut sc, "heir", &data));
    }

    #[test]
    fn link_check_in_scripted_trigger_applies_to_caller() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.define_name("x", Scopes::Country, token("x"));
        let mut callee = callee();
        assume(&mut callee, "exists = heir scope:x = { exists = power_bloc }", &data);
        sc.adopt_check(&callee, &data);
        sc.assume_check();
        assert!(exists(&mut sc, "heir", &data));
        assert!(exists(&mut sc, "scope:x.power_bloc", &data));
        assert!(!exists(&mut sc, "power_bloc", &data));
    }

    #[test]
    fn link_check_in_scripted_trigger_is_dropped_if_it_saves_the_name_again() {
        let data = no_data();
        let mut sc = ScopeContext::new(Scopes::Country, token("root"));
        sc.define_name("x", Scopes::Country, token("x"));
        let mut callee = callee();
        let script = "scope:x = { exists = heir } save_temporary_scope_as = x";
        assume(&mut callee, script, &data);
        sc.adopt_check(&callee, &data);
        sc.assume_check();
        assert!(!exists(&mut sc, "scope:x.heir", &data));
    }
}
