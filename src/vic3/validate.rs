//! Validation functions that are useful for more than one data module in vic3.

use crate::block::{BV, Block};
use crate::context::ScopeContext;
use crate::everything::Everything;
use crate::item::Item;
use crate::report::{ErrorKey, Severity, err, warn};
use crate::scopes::Scopes;
use crate::token::Token;
use crate::tooltipped::Tooltipped;
use crate::validator::Validator;
use crate::vic3::data::ideologies::verify_character_ideology;

pub fn validate_treaty_article(block: &Block, data: &Everything, sc: &mut ScopeContext) {
    let mut vd = Validator::new(block, data);
    vd.field_item("article", Item::TreatyArticle);
    // TODO: directed articles _must_ specify this value, mutual articles _must not_ specify this value
    vd.field_target_ok_this("source_country", sc, Scopes::Country);
    // TODO: directed articles _must_ specify this value, mutual articles _must not_ specify this value
    vd.field_target_ok_this("target_country", sc, Scopes::Country);
    // TODO: check which inputs the article requires
    vd.field_validated_block("inputs", |block, data| {
        let mut vd = Validator::new(block, data);
        for block in vd.blocks() {
            let mut vd = Validator::new(block, data);
            vd.field_script_value("quantity", sc);
            vd.field_target("goods", sc, Scopes::Goods);
            vd.field_target("state", sc, Scopes::State);
            vd.field_target("strategic_region", sc, Scopes::StrategicRegion);
            vd.field_target("company", sc, Scopes::Company);
            vd.field_target("building_type", sc, Scopes::BuildingType);
            vd.field_target("law_type", sc, Scopes::LawType);
            vd.field_target("country", sc, Scopes::Country);
            if block.num_items() > 1 {
                let msg = "use only 1 input per block";
                err(ErrorKey::Validation).msg(msg).loc(block).push();
            }
        }
    });
}

pub fn validate_locators(vd: &mut Validator) -> Vec<Token> {
    let mut locator_names = Vec::new();
    vd.multi_field_validated_block("locator", |block, data| {
        let mut vd = Validator::new(block, data);
        vd.set_max_severity(Severity::Warning);
        vd.req_field("name");
        if let Some(name) = vd.field_value("name") {
            if let Some(other) = locator_names.iter().find(|n| n == &name) {
                let msg = format!("duplicate locator name `{name}`");
                warn(ErrorKey::DuplicateField)
                    .msg(msg)
                    .loc(name)
                    .loc_msg(other, "previous locator")
                    .push();
            } else {
                locator_names.push(name.clone());
            }
        }
        vd.field_list_precise_numeric_exactly("position", 3);
        vd.field_list_precise_numeric_exactly("rotation", 3);
        vd.field_numeric("scale");
        vd.field_list_precise_numeric_exactly("bezier", 4);
    });
    locator_names
}

/// Validate a `dlc` field that takes either a single dlc or a list of them.
pub fn validate_dlc_or_list(bv: &BV, data: &Everything) {
    match bv {
        BV::Value(token) => data.verify_exists(Item::Dlc, token),
        BV::Block(block) => {
            let mut vd = Validator::new(block, data);
            for token in vd.values() {
                data.verify_exists(Item::Dlc, token);
            }
        }
    }
}

pub fn validate_character_fields(
    key: &Token,
    block: &Block,
    data: &Everything,
    sc: &mut ScopeContext,
    vd: &mut Validator,
) {
    vd.field_localization("name", sc);
    for field in &["first_name", "last_name"] {
        vd.field_validated_value(field, |_, mut vd| {
            if !vd.maybe_is("culture") {
                vd.item(Item::Localization);
                data.localization.validate_use(vd.value().as_str(), data, sc);
            }
        });
    }
    if block.has_key("name") {
        vd.ban_field("first_name", || "characters without `name`");
        vd.ban_field("last_name", || "characters without `name`");
    } else if block.has_key("first_name") {
        if !block.has_key("last_name") {
            let msg = "character has `first_name` but no `last_name`";
            warn(ErrorKey::Validation).msg(msg).loc(key).push();
        }
    } else if block.has_key("last_name") {
        let msg = "character has `last_name` but no `first_name`";
        warn(ErrorKey::Validation).msg(msg).loc(key).push();
    }

    vd.field_bool("historical");
    for field in &["female", "noble"] {
        vd.field_validated_value(field, |_, mut vd| {
            vd.maybe_bool();
            vd.target(sc, Scopes::Character);
        });
    }

    vd.field_validated_value("culture", |_, mut vd| {
        vd.maybe_is("primary_culture");
        vd.maybe_is("random_accepted");
        vd.maybe_is("random");
        vd.maybe_is("ig_before_primary_culture");
        vd.maybe_is("ig_before_random_accepted");
        vd.maybe_is("ig_before_random");
        vd.item_or_target(sc, Item::Culture, Scopes::Culture);
    });
    vd.field_validated_value("religion", |_, mut vd| {
        vd.maybe_is("random_accepted");
        vd.maybe_is("random");
        vd.item_or_target(sc, Item::Religion, Scopes::Religion);
    });

    vd.field_validated_value("home_region", |_, mut vd| {
        vd.maybe_is("random");
        vd.item_or_target(sc, Item::StateRegion, Scopes::State);
    });
    vd.field_validated_value("holding_type", |_, mut vd| {
        vd.maybe_is("random");
        vd.item_or_target(sc, Item::BuildingType, Scopes::BuildingType);
    });

    vd.field_validated_value("dna", |_, mut vd| {
        vd.maybe_is("random");
        vd.item(Item::Dna);
    });
    // Don't use `field_validated` for this, because it would report an `age` that's overridden by
    // an `INJECT:` as a duplicate field.
    if block.get_field_block("age").is_some() {
        // age = { min max }
        vd.field_validated_block("age", |block, data| {
            let mut vd = Validator::new(block, data);
            vd.req_tokens_integers_exactly(2);
        });
    } else {
        // age = integer or character scope or default
        vd.field_validated_value("age", |_, mut vd| {
            vd.maybe_is("default");
            vd.maybe_integer();
            vd.target(sc, Scopes::Character);
        });
    }
    // TODO: not known how age and birth_date interact
    vd.field_date("birth_date");

    vd.field_validated_value("interest_group", |_, mut vd| {
        vd.maybe_is("random");
        vd.item_or_target(sc, Item::InterestGroup, Scopes::InterestGroup);
    });
    vd.field_item_or_target("ideology", sc, Item::Ideology, Scopes::Ideology);
    if let Some(ideology) = block.get_field_value("ideology") {
        verify_character_ideology(ideology, data);
    }

    // The boolean fields are the older way to assign roles
    vd.field_bool("ruler");
    vd.field_bool("heir");
    vd.field_bool("ig_leader");
    vd.field_bool("is_agitator");
    vd.field_bool("is_general");
    vd.field_bool("is_admiral");
    for role in vd.multi_field_value("role") {
        if !data.item_exists(Item::CharacterRole, role.as_str())
            && !data.item_exists(Item::CharacterArchetype, role.as_str())
        {
            let msg = format!("`{role}` not found as character role or character archetype");
            err(ErrorKey::MissingItem).msg(msg).loc(role).push();
        }
    }
    // The item option is undocumented
    vd.field_item_or_target("hq", sc, Item::StrategicRegion, Scopes::Hq | Scopes::StrategicRegion);
    vd.field_validated_value("commander_rank", |_, mut vd| {
        vd.maybe_is("default");
        vd.item(Item::CommanderRank);
    });
    // undocumented
    vd.field_target("company", sc, Scopes::Company | Scopes::CompanyType);

    vd.field_list_items("traits", Item::CharacterTrait);
    // These are evaluated when the character is created, which always happens in a country
    let created_sc = |key: &Token| {
        let mut sc = ScopeContext::new(Scopes::Character, key);
        sc.exists_links(sc.this_place(), "owner", key);
        sc
    };
    // TODO: "should only be used for traits"
    vd.field_effect_builder("trait_generation", Tooltipped::No, created_sc);
    vd.field_effect_builder("on_created", Tooltipped::No, created_sc);
}
