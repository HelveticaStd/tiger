//! The core [`Scopes`] type which tracks our knowledge about the types of in-game values.

use std::fmt::{Display, Formatter};

use bitflags::bitflags;

use crate::context::ScopeContext;
use crate::everything::Everything;
use crate::helpers::{camel_case_to_separated_words, display_choices, snake_case_to_camel_case};
use crate::item::Item;
use crate::lowercase::Lowercase;
use crate::report::{ErrorKey, err};
use crate::token::Token;
use crate::vic3::tables::renames::{RENAMED_ITERATORS, RENAMED_TARGETS, rename};

/// vic3 needs more than 64 bits.
type ScopesBits = u128;

bitflags! {
    /// This type represents our knowledge about the set of scope types that a script value can
    /// have. In most cases it's narrowed down to a single scope type, but not always.
    ///
    /// The available scope types depend on the game.
    /// They are listed in `event_scopes.log` from the game data dumps.
    // LAST UPDATED VIC3 VERSION 1.8.1
    //
    // Each scope type gets one bitflag.
    #[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
    #[rustfmt::skip]
    pub struct Scopes: ScopesBits {
        // Generic scope types
        const None = 1<<0;
        const Value = 1<<1;
        const Bool = 1<<2;
        const Flag = 1<<3;

        // Vic3 scope types
        const Color = 1<<4;
        const Country = 1<<5;
        const Character = 1<<6;
        const Culture = 1<<7;
        const Province = 1<<8;
        const Pop = 1<<9;
        const Party = 1<<10;
        const Religion = 1<<11;
        const State = 1<<12;
        const War = 1<<13;
        const StrategicRegion = 1<<14;
        const Decision = 1<<15;

        const Battle = 1<<16;
        const BattleSide = 1<<17;
        const Building = 1<<18;
        const BuildingType = 1<<19;
        const CharacterRole = 1<<20;
        const CivilWar = 1<<21;
        const CulturalCommunity = 1<<22;
        const NewCombatUnit = 1<<23;
        const CommanderOrderType = 1<<24;
        const CountryCreation = 1<<25;
        const CountryDefinition = 1<<26;
        const CountryFormation = 1<<27;
        const Decree = 1<<28;
        const DiplomaticAction = 1<<29;
        const DiplomaticPact = 1<<30;
        const DiplomaticPlay = 1<<31;
        const DiplomaticRelations = 1<<32;
        const Front = 1<<33;
        const Goods = 1<<34;
        const Hq = 1<<35;
        const Ideology = 1<<36;
        const Institution = 1<<37;
        const InstitutionType = 1<<38;
        const InterestMarker = 1<<39;
        const InterestGroup = 1<<40;
        const InterestGroupTrait = 1<<41;
        const InterestGroupType = 1<<42;
        const JournalEntry = 1<<43;
        const Law = 1<<44;
        const LawType = 1<<45;
        const Market = 1<<46;
        const MarketGoods = 1<<47;
        const Objective = 1<<48;
        const PoliticalMovement = 1<<49;
        const PopType = 1<<50;
        const ShippingLanes = 1<<51;
        const StateRegion = 1<<52;
        const StateTrait = 1<<53;
        const Technology = 1<<54;
        const TechnologyStatus = 1<<55;
        const Theater = 1<<56;
        const CombatUnitType = 1<<57;
        const MilitaryFormation = 1<<58;
        const Sway = 1<<59;
        const StateGoods = 1<<60;
        const DiplomaticDemand = 1<<61;
        const Company = 1<<62;
        const CompanyType = 1<<63;
        const TravelNode = 1<<64;
        const TravelNodeDefinition = 1<<65;
        const TravelConnection = 1<<66;
        const TravelConnectionDefinition = 1<<67;
        const Invasion = 1<<68;
        const MobilizationOption = 1<<69;
        const PowerBlocPrincipleGroup = 1<<70;
        const DiplomaticPlayType = 1<<71;
        const DiplomaticCatalyst = 1<<72;
        const DiplomaticCatalystType = 1<<73;
        const DiplomaticCatalystCategory = 1<<74;
        const PoliticalLobby = 1<<75;
        const PoliticalLobbyType = 1<<76;
        const PoliticalLobbyAppeasement = 1<<77;
        const PowerBloc = 1<<78;
        const PowerBlocIdentity = 1<<79;
        const PowerBlocPrinciple = 1<<80;
        const HarvestCondition = 1<<81;
        const PoliticalMovementType = 1<<82;
        const HarvestConditionType = 1<<83;
        const TreatyArticle = 1<<84;
        const TreatyOptions = 1<<85;
        const TreatyArticleOptions = 1<<86;
        const Treaty = 1<<87;
        const BuildingGroup = 1<<88;
        const Amendment = 1<<89;
        const AmendmentType = 1<<90;
        const GeographicRegion = 1<<91;
        const WarGoal = 1<<92;
        const WarGoalType = 1<<93;
        const InterestTierType = 1<<94;
        const NavalBattle = 1<<95;
        const NavalMission = 1<<96;
        const NavalMissionType = 1<<97;
        const Ship = 1<<98;
        const ShipGroup = 1<<99;
        const ShipModificationType = 1<<100;
        const ShipType = 1<<101;
        const Strait = 1<<102;
        const StraitType = 1<<103;
        const Container = 1<<104;
        const AiRegionalObjective = 1<<105;
        const AiRegionalObjectiveType = 1<<106;
        const AiStrategicRegionStanceType = 1<<107;



        // These two "combined" ones represent the odd scopes created for events.
    }
}

// These have to be expressed a bit awkwardly because the binary operators are not `const`.
// TODO: Scopes::all() returns a too-large set if multiple features are enabled.
impl Scopes {
    pub const fn non_primitive() -> Scopes {
        Scopes::all()
            .difference(Scopes::None.union(Scopes::Value).union(Scopes::Bool).union(Scopes::Flag))
    }

    pub const fn primitive() -> Scopes {
        Scopes::Value.union(Scopes::Bool).union(Scopes::Flag)
    }

    pub const fn all_but_none() -> Scopes {
        Scopes::all().difference(Scopes::None)
    }

    /// Read a scope type in string form and return it as a [`Scopes`] value.
    pub fn from_snake_case(s: &str) -> Option<Scopes> {
        Scopes::from_name(&snake_case_to_camel_case(s))
    }

    /// Similar to `from_snake_case`, but allows multiple scopes separated by `|`
    /// Returns None if any of the conversions fail.
    pub fn from_snake_case_multi(s: &str) -> Option<Scopes> {
        let mut scopes = Scopes::empty();
        for part in s.split('|') {
            scopes |= Scopes::from_snake_case(part)?;
        }
        // If `scopes` is still empty then probably `s` was empty.
        // Remember that `Scopes::empty()` is different from a bitfield containing `Scopes::None`.
        if scopes == Scopes::empty() {
            return None;
        }
        Some(scopes)
    }
}

impl Display for Scopes {
    fn fmt(&self, f: &mut Formatter) -> Result<(), std::fmt::Error> {
        if *self == Scopes::all() {
            write!(f, "any scope")
        } else if *self == Scopes::primitive() {
            write!(f, "any primitive scope")
        } else if *self == Scopes::non_primitive() {
            write!(f, "non-primitive scope")
        } else if *self == Scopes::all_but_none() {
            write!(f, "any except none scope")
        } else {
            let mut vec = Vec::new();
            for (name, _) in self.iter_names() {
                vec.push(camel_case_to_separated_words(name));
            }
            let vec: Vec<&str> = vec.iter().map(String::as_ref).collect();
            display_choices(f, &vec, "or")
        }
    }
}

/// A description of the constraints on a value with a prefix such as `var:` or `list_size:`
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ArgumentValue {
    /// The value must be an expression that resolves to a scope object of the given type.
    Scope(Scopes),
    /// The value must be the name of an item of the given item type.
    Item(Item),
    /// The value can be either a Scope or an Item
    ScopeOrItem(Scopes, Item),
    /// The value must be the name of a modif
    Modif,
    /// The value must be a single word
    Identifier(&'static str),
    /// The value consists of multiple arguments separated by `|`
    Multiple(&'static [ArgumentValue]),
    /// The value can be anything
    UncheckedValue,
}

/// Look up an "event link", which is a script token that looks up something related
/// to a scope value and returns another scope value.
///
/// `name` is the token. `inscopes` is the known scope context of this token.
/// `inscopes` is only used for some special-case event links whose output scope type
/// depends on their input scope type.
///
/// Returns a pair of `Scopes`. The first is the scope types this token can accept as input,
/// and the second is the scope types it may return.
pub fn scope_to_scope(name: &Token, inscopes: Scopes) -> Option<(Scopes, Scopes)> {
    let scope_to_scope = crate::vic3::tables::targets::scope_to_scope;
    let scope_to_scope_removed = crate::vic3::tables::targets::scope_to_scope_removed;

    let name_lc = name.as_str().to_ascii_lowercase();
    #[allow(unused_assignments)] // `from` only used for vic3
    if let scopes @ Some((from, _)) = scope_to_scope(&name_lc) {
        if name_lc == "type" {
            // Special case for "type" because it goes from specific scope types to specific
            // other scope types.
            let mut outscopes = Scopes::empty();
            if inscopes.contains(Scopes::Building) {
                outscopes |= Scopes::BuildingType;
            }
            if inscopes.contains(Scopes::Company) {
                outscopes |= Scopes::CompanyType;
            }
            if inscopes.contains(Scopes::DiplomaticPlay) {
                outscopes |= Scopes::DiplomaticPlayType;
            }
            if inscopes.contains(Scopes::DiplomaticCatalyst) {
                outscopes |= Scopes::DiplomaticCatalystType;
            }
            if inscopes.contains(Scopes::PoliticalLobby) {
                outscopes |= Scopes::PoliticalLobbyType;
            }
            if inscopes.contains(Scopes::Institution) {
                outscopes |= Scopes::InstitutionType;
            }
            if inscopes.contains(Scopes::InterestGroup) {
                outscopes |= Scopes::InterestGroupType;
            }
            if inscopes.contains(Scopes::Law) {
                outscopes |= Scopes::LawType;
            }
            if inscopes.contains(Scopes::PoliticalMovement) {
                outscopes |= Scopes::PoliticalMovementType;
            }
            if inscopes.contains(Scopes::HarvestCondition) {
                outscopes |= Scopes::HarvestConditionType;
            }
            if inscopes.contains(Scopes::Amendment) {
                outscopes |= Scopes::AmendmentType;
            }
            if inscopes.contains(Scopes::Ship) {
                outscopes |= Scopes::ShipType;
            }
            if inscopes.contains(Scopes::Strait) {
                outscopes |= Scopes::StraitType;
            }
            if inscopes.contains(Scopes::AiRegionalObjective) {
                outscopes |= Scopes::AiRegionalObjectiveType;
            }
            if !outscopes.is_empty() {
                return Some((from, outscopes));
            }
        }
        scopes
    } else if let Some((version, explanation)) = scope_to_scope_removed(&name_lc) {
        let msg = format!("`{name}` was removed in {version}");
        let fix = rename(RENAMED_TARGETS, name);
        err(ErrorKey::Removed).strong().msg(msg).info(explanation).loc(name).opt_fix(fix).push();
        Some((Scopes::all(), Scopes::all_but_none()))
    } else {
        None
    }
}

/// Look up a prefixed token that is used to look up items in the game database.
///
/// For example, `character:alexander_the_great` to fetch that character as a scope value.
///
/// Some prefixes have an input scope, and they look up something related to the input scope value.
///
/// Returns a pair of `Scopes` and the type of argument it accepts.
/// The first `Scopes` is the scope types this token can accept as input, and the second one is
/// the scope types it may return. The first will be `Scopes::None` if it needs no input.
pub fn scope_prefix(prefix: &Token) -> Option<(Scopes, Scopes, ArgumentValue)> {
    let scope_prefix = crate::vic3::tables::targets::scope_prefix;
    let prefix_lc = prefix.as_str().to_ascii_lowercase();
    scope_prefix(&prefix_lc)
}

/// Look up a token that's an invalid target, and see if it might be missing a prefix.
/// Return the prefix if one was found.
///
/// `scopes` should be a singular `Scopes` flag.
///
/// Example: if the token is "irish" and `scopes` is `Scopes::Culture` then return
/// `Some("culture")` to indicate that the token should have been "culture:irish".
pub fn needs_prefix(arg: &str, data: &Everything, scopes: Scopes) -> Option<&'static str> {
    crate::vic3::scopes::needs_prefix(arg, data, scopes)
}

/// Look up an iterator, which is a script element that executes its block multiple times, once for
/// each applicable scope value. Iterators may be builtin (the usual case) or may be scripted lists.
///
/// `name` is the name of the iterator, without its `any_`, `every_`, `random_` or `ordered_` prefix.
/// `sc` is a [`ScopeContext`], only used for validating scripted lists.
///
/// Returns a pair of `Scopes`. The first is the scope types this token can accept as input,
/// and the second is the scope types it may return.
/// The first will be `Scopes::None` if it needs no input.
pub fn scope_iterator(
    name: &Token,
    data: &Everything,
    sc: &mut ScopeContext,
) -> Option<(Scopes, Scopes)> {
    let scope_iterator = crate::vic3::tables::iterators::iterator;
    let scope_iterator_removed = crate::vic3::tables::iterators::iterator_removed;

    let name_lc = Lowercase::new(name.as_str());
    if let scopes @ Some(_) = scope_iterator(&name_lc, name, data) {
        return scopes;
    }
    if let Some((version, explanation)) = scope_iterator_removed(name_lc.as_str()) {
        let msg = format!("`{name}` iterators were removed in {version}");
        let fix = rename(RENAMED_ITERATORS, name);
        err(ErrorKey::Removed).strong().msg(msg).info(explanation).loc(name).opt_fix(fix).push();
        return Some((Scopes::all(), Scopes::all()));
    }
    if data.scripted_lists.exists(name.as_str()) {
        data.scripted_lists.validate_call(name, data, sc);
        return data
            .scripted_lists
            .base(name)
            .and_then(|base| scope_iterator(&Lowercase::new(base.as_str()), base, data));
    }
    None
}
