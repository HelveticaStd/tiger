//! Which scope links can lead nowhere, and which script guarantees that they don't.

use std::sync::LazyLock;

use crate::block::BV;
use crate::everything::Everything;
use crate::helpers::TigerHashMap;
use crate::lowercase::Lowercase;
use crate::scopes::Scopes;
use crate::token::Token;
use crate::vic3::data::movements::movement_identity_links;

/// Return true iff `name` is a link to a country by its tag, such as `c:GBR`.
pub fn is_country_tag(name: &str) -> bool {
    name.get(..2).is_some_and(|prefix| prefix.eq_ignore_ascii_case("c:"))
}

/// Return true iff `name` is a link to the value of a variable, such as `var:x` or `global_var:x`.
pub fn is_variable_link(name: &str) -> bool {
    let prefix = name.split_once(':').map_or("", |(prefix, _)| prefix);
    prefix.eq_ignore_ascii_case("var") || prefix.eq_ignore_ascii_case("global_var")
}

/// Return true iff the game logs an error when the link `name` leads nowhere on the right-hand side
/// of a comparison or in a script value. In a game test, other links were silent there.
pub fn is_needed_on_right(name: &str) -> bool {
    is_country_tag(name) || is_variable_link(name)
}

/// Return true iff the effect `name` annexes the country in its argument. In a game test, that country
/// was dead right after each of these.
pub fn is_annexing_effect(name: &str) -> bool {
    let effects = ["annex", "annex_as_civil_war", "annex_with_incorporation"];
    effects.iter().any(|effect| name.eq_ignore_ascii_case(effect))
}

/// Return true iff the effect `name` with argument `bv` only cleans up, so that it does no harm on a
/// dead object. Vanilla events do this in `after`, when an option may have killed the character.
pub fn is_cleanup_effect(name: &str, bv: &BV) -> bool {
    name.eq_ignore_ascii_case("set_character_immortal")
        && bv.get_value().is_some_and(|token| token.lowercase_is("no"))
}
/// Return the country tag, such as `c:GBR`, that leads nowhere after the effect `name` with argument
/// `bv`. Only `annex` was tested in the game.
pub fn country_tag_cleared_by_effect<'a>(name: &str, bv: &'a BV) -> Option<&'a Token> {
    let token = bv.get_value().filter(|_| is_annexing_effect(name))?;
    (is_country_tag(token.as_str()) && !token.as_str().contains('.')).then_some(token)
}

/// If the game logs an error when the trigger or effect `name` with argument `bv` gets a country that
/// does not exist, then return that argument.
pub fn country_needed_by<'a>(name: &str, bv: &'a BV) -> Option<&'a Token> {
    country_argument(COUNTRY_NEEDED, name, bv)
}

/// If the trigger `name` with argument `bv` is only true if a country exists, then return the
/// argument with that country.
pub fn country_implied_by_trigger<'a>(name: &str, bv: &'a BV) -> Option<&'a Token> {
    country_argument(COUNTRY_TRIGGERS, name, bv)
}

fn country_argument<'a>(table: &[(&str, &str)], name: &str, bv: &'a BV) -> Option<&'a Token> {
    let &(_, field) = table.iter().find(|(key, _)| name.eq_ignore_ascii_case(key))?;
    if field.is_empty() { bv.get_value() } else { bv.get_block()?.get_field_value(field) }
}

/// Triggers and effects that log an error if their argument is a country that does not exist, with
/// the field that the country is in, if any. Only the ones that did so in a game test are listed.
///
/// These were silent: `add_to_list`, `add_to_variable_list`, `annex`, `copy_laws`, `has_truce_with`,
/// `has_war_with`, `is_in_same_power_bloc`, `is_target_in_variable_list` and `set_variable`.
const COUNTRY_NEEDED: &[(&str, &str)] = &[
    ("change_relations", "country"),
    ("end_truce", ""),
    ("has_diplomatic_pact", "who"),
    ("is_adjacent_to_country", ""),
    ("is_subject_of", ""),
    ("play_as", ""),
    ("set_relations", "country"),
    ("set_state_owner", ""),
    ("transfer_character", ""),
];

/// Triggers that were false in a game test if the country did not exist.
const COUNTRY_TRIGGERS: &[(&str, &str)] = &[
    ("has_diplomatic_pact", "who"),
    ("has_truce_with", ""),
    ("has_war_with", ""),
    ("is_adjacent_to_country", ""),
    ("is_in_same_power_bloc", ""),
    ("is_subject_of", ""),
];

/// Return the scope types on which the link `name` can lead nowhere.
fn nullable_scopes(name: &str) -> Scopes {
    if is_country_tag(name) || is_variable_link(name) {
        // It doesn't depend on the type of the current scope. Any country can be missing from the
        // map, and any variable can be unset.
        return Scopes::all();
    }
    NULLABLE_MAP.get(Lowercase::new(name).as_str()).copied().unwrap_or(Scopes::empty())
}

/// Return true iff the link `name` can lead nowhere on every one of the scope types in `from`.
pub fn link_can_be_null(from: Scopes, name: &str) -> bool {
    !from.is_empty() && nullable_scopes(name).contains(from)
}

/// Return true iff the link `name` can lead nowhere on at least one of the scope types in `from`.
pub fn link_may_be_null(from: Scopes, name: &str) -> bool {
    nullable_scopes(name).intersects(from)
}

/// Return the links that must lead somewhere if the trigger `name` with argument `bv` is true.
/// They can be chains of links.
pub fn links_implied_by_trigger(name: &Token, bv: &BV, data: &Everything) -> Vec<&'static str> {
    let name = Lowercase::new(name.as_str());
    if name == "is_political_movement_type" {
        return bv.get_value().map_or_else(Vec::new, |t| movement_identity_links(t.as_str(), data));
    }
    TRIGGERS_MAP.get(name.as_str()).map_or_else(Vec::new, |&link| vec![link])
}

/// Return the link that leads somewhere for all the items of the iterator `name`, which is given
/// without its `every_` or other prefix.
pub fn link_implied_by_iterator(name: &str) -> Option<&'static str> {
    ITERATORS
        .iter()
        .find(|(iterator, _)| name.eq_ignore_ascii_case(iterator))
        .map(|&(_, link)| link)
}

/// Return the link that leads somewhere from `root` when the game fires the `on_action` `name`.
pub fn link_implied_by_on_action(name: &str) -> Option<&'static str> {
    ON_ACTIONS.iter().find(|(action, _)| name == *action).map(|&(_, link)| link)
}

/// Return the name of a scope and the link that leads somewhere from it, when the game fires the
/// `on_action` `name`.
pub fn named_link_implied_by_on_action(name: &str) -> Option<(&'static str, &'static str)> {
    let mut links = ON_ACTION_NAMES.iter();
    links.find(|(action, _, _)| name == *action).map(|&(_, scope, link)| (scope, link))
}

/// Return the link that leads somewhere from the current scope after the effect `name`.
pub fn link_set_by_effect(name: &str) -> Option<&'static str> {
    EFFECTS.iter().find(|(effect, _)| name.eq_ignore_ascii_case(effect)).map(|&(_, link)| link)
}

/// Return the link that may lead nowhere from the current scope after the effect `name` with
/// argument `bv`.
pub fn link_cleared_by_effect(name: &str, bv: &BV) -> Option<&'static str> {
    let is_yes = !bv.get_value().is_some_and(|token| token.lowercase_is("no"));
    let is_commander_role = || {
        let roles = ["general", "admiral", "character_role_general", "character_role_admiral"];
        bv.get_value().is_some_and(|token| roles.iter().any(|role| token.lowercase_is(role)))
    };
    CLEARING_EFFECTS
        .iter()
        .find(|(effect, _)| name.eq_ignore_ascii_case(effect))
        .filter(|(effect, _)| is_yes && (*effect != "remove_character_role" || is_commander_role()))
        .map(|&(_, link)| link)
}

/// Return the links that may lead nowhere after the effect `name` with argument `bv`, if they led to
/// the current scope before.
pub fn links_to_target_cleared_by_effect(
    name: &str,
    bv: &BV,
) -> impl Iterator<Item = &'static str> {
    let is_no = bv.get_value().is_some_and(|token| token.lowercase_is("no"));
    TARGET_CLEARING_EFFECTS
        .iter()
        .filter(move |(effect, _)| {
            // `set_as_flagship = no` is the one that unassigns the ship
            name.eq_ignore_ascii_case(effect) && is_no == (*effect == "set_as_flagship")
        })
        .map(|&(_, link)| link)
}

/// Return true iff all the items of the iterator `name` have the country that it is used on as
/// their `owner`. The `name` is given without its `every_` or other prefix.
pub fn iterator_items_are_owned(name: &str) -> bool {
    OWNED_ITERATORS.iter().any(|iterator| name.eq_ignore_ascii_case(iterator))
}

static NULLABLE_MAP: LazyLock<TigerHashMap<&'static str, Scopes>> =
    LazyLock::new(|| NULLABLE.iter().map(|&(scopes, name)| (name, scopes)).collect());

static TRIGGERS_MAP: LazyLock<TigerHashMap<&'static str, &'static str>> =
    LazyLock::new(|| TRIGGERS.iter().copied().collect());

/// LAST UPDATED VIC3 VERSION 1.15.3
/// Links that led nowhere for some objects in `update-scripts/nullability_scan.py`.
///
/// Not listed, because it depends on where the object came from:
/// * `owner` and `interest_group` of characters. They are set except for some special characters.
/// * the inputs and countries of treaty articles. They depend on the type of article.
/// * `imposed_law` and `imposer_of_law`. It's not known which script only runs while a law is imposed.
const NULLABLE: &[(Scopes, &str)] = &[
    (Scopes::Treaty, "amended_treaty"),
    (Scopes::PoliticalMovement, "civil_war"),
    (Scopes::Country, "civil_war_origin_country"),
    (Scopes::MilitaryFormation, "commander"),
    (Scopes::Character, "commander_military_formation"),
    (Scopes::PoliticalMovement, "culture"),
    (Scopes::MilitaryFormation, "current_hq"),
    (Scopes::Country, "currently_enacting_law"),
    (Scopes::Treaty, "enforced_on_country"),
    (Scopes::Treaty, "enforcer_country"),
    (Scopes::Country, "flagship"),
    (Scopes::Character.union(Scopes::MilitaryFormation), "front"),
    (Scopes::Country, "heir"),
    (Scopes::Front, "invasion"),
    (Scopes::MarketGoods, "largest_exporting_market"),
    (Scopes::MarketGoods, "largest_importing_market"),
    (Scopes::StateRegion, "market"),
    (Scopes::State, "mass_migration_culture"),
    (Scopes::PoliticalMovement, "most_desired_law"),
    (Scopes::Culture, "national_awakening_state_region"),
    (Scopes::Character, "opposing_commander"),
    (Scopes::Country, "owning_company"),
    (Scopes::InterestGroup, "party"),
    (Scopes::Character, "political_movement"),
    (Scopes::Country, "power_bloc"),
    (Scopes::PowerBloc, "power_struggle_contender"),
    (Scopes::PoliticalMovement, "religion"),
    (Scopes::Country, "technology_being_researched"),
    (Scopes::DiplomaticPlay, "war"),
    (Scopes::Pop, "workplace"),
    (Scopes::State, "world_market_hub"),
];

/// This is not a real link. It stands for the fact that a country or character is alive, so that
/// checks for that are tracked in the same way as checks that a link leads somewhere.
pub const ALIVE: &str = "<alive>";

/// Triggers that are only true if the link leads somewhere.
const TRIGGERS: &[(&str, &str)] = &[
    // Tested in the game, without finding a counterexample
    ("is_character_alive", ALIVE),
    ("is_country_alive", ALIVE),
    ("character_supports_political_movement", "political_movement"),
    ("enacting_any_law", "currently_enacting_law"),
    ("has_military_formation", "commander_military_formation"),
    ("has_party", "party"),
    ("is_employed", "workplace"),
    ("is_enacting_law", "currently_enacting_law"),
    ("is_heir_of_own_country", "owner.heir"),
    ("is_in_power_bloc", "power_bloc"),
    ("is_in_same_power_bloc", "power_bloc"),
    ("is_member_of_party", "party"),
    ("is_power_bloc_leader", "power_bloc"),
    ("is_researching_technology", "technology_being_researched"),
    ("pop_employment_building_group", "workplace"),
    // Assumed, because the situation did not come up in the tests
    ("is_renegotiation", "amended_treaty"),
    ("is_revolutionary", "civil_war_origin_country"),
    ("is_secessionist", "civil_war_origin_country"),
    ("pop_employment_building", "workplace"),
];

/// The `on_actions` during which the link leads somewhere from `root`.
const ON_ACTIONS: &[(&str, &str)] = &[
    // Tested in the game, without finding a counterexample
    ("on_law_checkpoint_advance", "currently_enacting_law"),
    ("on_law_checkpoint_debate", "currently_enacting_law"),
    ("on_law_checkpoint_stall", "currently_enacting_law"),
    ("on_law_checkpoint_success", "currently_enacting_law"),
    ("on_law_enactment_ended", "currently_enacting_law"),
    ("on_law_enactment_pass", "currently_enacting_law"),
    ("on_law_enactment_started", "currently_enacting_law"),
    // Assumed, because the situation did not come up in the tests or was not tested
    ("on_diplo_play_war_start", "war"),
    ("on_law_enactment_fail", "currently_enacting_law"),
    ("on_negotiate_with", "currently_enacting_law"),
];

/// The `on_actions` during which the link leads somewhere from the named scope.
const ON_ACTION_NAMES: &[(&str, &str, &str)] = &[
    // Tested in the game, but only one revolution came up
    ("on_revolution_start", "target", "civil_war_origin_country"),
    // Assumed, because the situation did not come up in the tests
    ("on_secession_start", "target", "civil_war_origin_country"),
];

/// Effects that make the link lead somewhere.
const EFFECTS: &[(&str, &str)] =
    &[("create_power_bloc", "power_bloc"), ("start_enactment", "currently_enacting_law")];

/// Effects after which the link from the current scope may lead nowhere. This was tested in the game.
const CLEARING_EFFECTS: &[(&str, &str)] = &[
    ("cancel_enactment", "currently_enacting_law"),
    ("leave_power_bloc", "power_bloc"),
    // Only for the roles of commanders
    ("remove_character_role", "commander_military_formation"),
    ("unassign_from_formation", "commander_military_formation"),
];

/// Effects after which the link that led to the current scope may lead nowhere. This was tested in
/// the game.
const TARGET_CLEARING_EFFECTS: &[(&str, &str)] = &[
    ("destroy_power_bloc", "power_bloc"),
    ("disband_party", "party"),
    ("kill_character", "commander"),
    ("kill_character", "heir"),
    ("kill_ship", "flagship"),
    ("set_as_flagship", "flagship"),
];

/// Iterators whose items all have the link.
const ITERATORS: &[(&str, &str)] = &[("power_bloc_member", "power_bloc")];

/// Iterators on a country whose items are all owned by that country. This was tested in the game.
const OWNED_ITERATORS: &[&str] = &["interest_group", "political_movement", "scope_character"];
