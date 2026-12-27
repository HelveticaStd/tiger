use crate::block::Block;
use crate::context::ScopeContext;
use crate::db::{Db, DbKind};
use crate::everything::Everything;
use crate::item::{Item, ItemLoader};
use crate::modif::validate_modifs;
use crate::parse::no_ideology::take_no_ideology_annotation;
use crate::scopes::Scopes;
use crate::token::Token;
use crate::tooltipped::Tooltipped;
use crate::validator::Validator;
use crate::vic3::modif::ModifKinds;
use crate::vic3::tables::modifs::maybe_warn_modifiable_capitalization;

#[derive(Clone, Debug)]
pub struct LawType {
    /// Whether the law has a `#tiger-no-ideology` annotation, which means that ideologies don't
    /// need to list it.
    no_ideology: bool,
}

inventory::submit! {
    ItemLoader::Normal(Item::LawType, LawType::add)
}

impl LawType {
    pub fn add(db: &mut Db, key: Token, block: Block) {
        let no_ideology = take_no_ideology_annotation(key.loc);
        db.add(Item::LawType, key, block, Box::new(Self { no_ideology }));
    }
}

impl DbKind for LawType {
    fn validate(&self, key: &Token, block: &Block, data: &Everything) {
        fn sc_impose(key: &Token) -> ScopeContext {
            let mut sc = ScopeContext::new(Scopes::Country, key);
            sc.define_name("initiator", Scopes::Country, key);
            sc.define_name("target_country", Scopes::Country, key);
            sc.define_name("law", Scopes::LawType, key);
            sc
        }

        fn sc_impose_chance(key: &Token) -> ScopeContext {
            let mut sc = ScopeContext::new(Scopes::Country, key);
            sc.define_name("target_country", Scopes::Country, key);
            sc.define_name("law", Scopes::LawType, key);
            sc
        }

        let mut vd = Validator::new(block, data);

        maybe_warn_modifiable_capitalization(key);

        data.verify_exists(Item::Localization, key);
        let loca = format!("{key}_desc");
        data.verify_exists_implied(Item::Localization, &loca, key);

        vd.field_item("group", Item::LawGroup);
        // TODO: scan for cycles in parent chain
        vd.field_item("parent", Item::LawType);
        vd.field_item("icon", Item::File);

        vd.field_numeric("progressiveness");
        vd.field_bool("limited_to_frontier_colonization"); // undocumented

        vd.multi_field_validated_block("modifier", |block, data| {
            let vd = Validator::new(block, data);
            validate_modifs(block, data, ModifKinds::Country, vd);
        });
        vd.multi_field_validated_block("acceptance_modifier", |block, data| {
            let vd = Validator::new(block, data);
            validate_modifs(block, data, ModifKinds::Country, vd);
        });

        vd.field_list_items("requires_law_or", Item::LawType);

        vd.field_trigger_rooted("is_visible", Tooltipped::Yes, Scopes::Country);
        vd.field_trigger_builder("can_enact", Tooltipped::Yes, |key| {
            let mut sc = ScopeContext::new(Scopes::Country, key);
            sc.define_name("law", Scopes::LawType, key);
            sc
        });
        vd.field_effect_rooted("on_enact", Tooltipped::Yes, Scopes::Country);
        // TODO: what is the difference between on_enact and on_activate? Are they both valid?
        vd.field_effect_rooted("on_activate", Tooltipped::Yes, Scopes::Country);
        vd.field_effect_rooted("on_deactivate", Tooltipped::Yes, Scopes::Country);
        vd.field_trigger_builder("religious_acceptance_rule", Tooltipped::No, |key| {
            let mut sc = ScopeContext::new(Scopes::Religion, key);
            sc.define_name("country", Scopes::Country, key);
            sc
        });
        vd.field_trigger_builder("cultural_acceptance_rule", Tooltipped::No, |key| {
            let mut sc = ScopeContext::new(Scopes::Culture, key);
            sc.define_name("country", Scopes::Country, key);
            sc
        });

        vd.multi_field_list_items("possible_political_movements", Item::LawType);
        vd.multi_field_list_items("unlocking_technologies", Item::Technology);
        vd.multi_field_list_items("unlocking_laws", Item::LawType);
        vd.multi_field_list_items("disallowing_laws", Item::LawType);
        vd.field_script_value_rooted("pop_support", Scopes::Pop);

        vd.field_item("institution", Item::Institution);
        vd.multi_field_validated_block("institution_modifier", |block, data| {
            let vd = Validator::new(block, data);
            validate_modifs(block, data, ModifKinds::Country, vd);
        });

        vd.multi_field_list_items("build_from_investment_pool", Item::BuildingGroup);
        vd.field_script_value_rooted("revolution_state_weight", Scopes::State);

        for field in &[
            "tax_modifier_very_low",
            "tax_modifier_low",
            "tax_modifier_medium",
            "tax_modifier_high",
            "tax_modifier_very_high",
        ] {
            vd.multi_field_validated_block(field, |block, data| {
                let vd = Validator::new(block, data);
                validate_modifs(block, data, ModifKinds::Country, vd);
            });
        }

        for field in &[
            "tariff_modifier_no_priority",
            "tariff_modifier_export_priority",
            "tariff_modifier_import_priority",
        ] {
            vd.advice_field(field, &format!("`{field}` was removed in 1.9"));
        }

        vd.field_trigger_rooted("ai_will_do", Tooltipped::No, Scopes::Country);
        vd.field_script_value_no_breakdown_builder("ai_enact_weight_modifier", |key| {
            let mut sc = ScopeContext::new(Scopes::Country, key);
            sc.define_name("law", Scopes::Law, key);
            sc
        });

        vd.field_trigger_builder("can_impose", Tooltipped::Yes, sc_impose);
        vd.field_effect_builder("on_impose", Tooltipped::Yes, sc_impose);

        vd.field_script_value_no_breakdown_builder("ai_impose_chance", sc_impose_chance);
    }

    fn has_property(
        &self,
        _key: &Token,
        _block: &Block,
        property: &str,
        _data: &Everything,
    ) -> bool {
        property == "no_ideology" && self.no_ideology
    }

    fn merge_in(&mut self, other: Box<dyn DbKind>) {
        if let Some(other) = (*other).as_any().downcast_ref::<Self>() {
            self.no_ideology |= other.no_ideology;
        }
    }
}

#[derive(Clone, Debug)]
pub struct LawGroup {}

inventory::submit! {
    ItemLoader::Normal(Item::LawGroup, LawGroup::add)
}

impl LawGroup {
    pub fn add(db: &mut Db, key: Token, block: Block) {
        db.add(Item::LawGroup, key, block, Box::new(Self {}));
    }
}

impl DbKind for LawGroup {
    fn validate(&self, key: &Token, block: &Block, data: &Everything) {
        let mut vd = Validator::new(block, data);

        maybe_warn_modifiable_capitalization(key);

        data.verify_exists(Item::Localization, key);
        let loca = format!("{key}_desc");
        data.verify_exists_implied(Item::Localization, &loca, key);

        vd.field_choice("law_group_category", &["power_structure", "economy", "human_rights"]);
        vd.field_integer("base_enactment_days");
        vd.field_numeric("enactment_approval_mult");

        vd.field_numeric("progressive_movement_chance");
        vd.field_numeric("regressive_movement_chance");

        vd.field_trigger_rooted("change_allowed_trigger", Tooltipped::Yes, Scopes::Country);
        vd.field_trigger_rooted("enable", Tooltipped::No, Scopes::Country);

        vd.field_numeric("regime_change_min_progressiveness_difference");
        vd.replaced_field(
            "affected_by_regime_change",
            "`regime_change_min_progressiveness_difference`",
        );

        // undocumented

        vd.field_item("linked_social_hierarchy", Item::SocialHierarchy);
        vd.field_numeric("ideological_opinion_impact");
    }
}
