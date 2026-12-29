//! Things that were renamed in a game update, for the fixes that editors offer.
//!
//! Only names that can be replaced without changing the rest of the script belong here. For example,
//! `country_society_tech_cost_mult` became `country_society_tech_research_speed_mult`, but that needs
//! the opposite value.

use crate::report::Fix;
use crate::token::Token;

/// Pairs of old and new names, in lowercase.
type Renames = &'static [(&'static str, &'static str)];

pub const RENAMED_EFFECTS: Renames = &[("set_character_busy", "set_character_busy_and_immortal")];

pub const RENAMED_TRIGGERS: Renames = &[
    ("culture_can_have_mass_migration_to", "culture_can_have_mass_migration_to_country"),
    ("is_heir", "is_heir_of_own_country"),
    ("is_revolutionary_movement", "is_revolutionary"),
];

pub const RENAMED_TARGETS: Renames = &[
    ("naval_invasion_attacker", "invasion_attacker"),
    ("naval_invasion_defender", "invasion_defender"),
];

/// Without the `any_`, `every_`, `ordered_` or `random_`.
pub const RENAMED_ITERATORS: Renames =
    &[("supporting_interest_group", "influenced_interest_group")];

pub const RENAMED_MODIFS: Renames = &[
    ("building_input_mult", "building_goods_input_mult"),
    ("building_throughput_mult", "building_throughput_add"),
    ("country_all_buildings_protected", "country_all_buildings_protected_bool"),
    ("country_allow_multiple_alliances", "country_allow_multiple_alliances_bool"),
    ("country_cannot_enact_laws", "country_cannot_enact_laws_bool"),
    ("country_disable_investment_pool", "country_disable_investment_pool_bool"),
    ("country_disallow_aggressive_plays", "country_disallow_aggressive_plays_bool"),
    ("country_disallow_agitator_invites", "country_disallow_agitator_invites_bool"),
    ("country_government_buildings_protected", "country_government_buildings_protected_bool"),
    ("country_must_have_movement_to_enact_laws", "country_must_have_movement_to_enact_laws_bool"),
    ("state_disallow_incorporation", "state_disallow_incorporation_bool"),
];

/// Return the fix for using an old name.
pub fn rename(renames: Renames, name: &Token) -> Option<Fix> {
    let (_, new) = renames.iter().find(|(old, _)| name.lowercase_is(old))?;
    Some(Fix::replace(name, *new))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effect::Effect;
    use crate::trigger::Trigger;
    use crate::vic3::tables::effects::find_effect;
    use crate::vic3::tables::iterators::find_iterator;
    use crate::vic3::tables::modifs::is_builtin_modif;
    use crate::vic3::tables::targets::scope_to_scope;
    use crate::vic3::tables::triggers::find_trigger;

    /// A later game version can remove the new name too.
    #[test]
    fn only_the_new_names_exist() {
        let check = |renames: Renames, exists: &dyn Fn(&str) -> bool| {
            for (old, new) in renames {
                assert!(!exists(old), "{old} exists");
                assert!(exists(new), "{new} does not exist");
            }
        };
        check(RENAMED_EFFECTS, &|name| {
            find_effect(name).is_some_and(|(_, effect)| !matches!(effect, Effect::Removed(..)))
        });
        check(RENAMED_TRIGGERS, &|name| {
            find_trigger(name).is_some_and(|(_, trigger)| !matches!(trigger, Trigger::Removed(..)))
        });
        check(RENAMED_TARGETS, &|name| scope_to_scope(name).is_some());
        check(RENAMED_ITERATORS, &|name| find_iterator(name).is_some());
        check(RENAMED_MODIFS, &is_builtin_modif);
    }
}
