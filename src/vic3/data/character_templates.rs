use crate::block::Block;
use crate::context::ScopeContext;
use crate::db::{Db, DbKind};
use crate::everything::Everything;
use crate::item::{Item, ItemLoader};
use crate::scopes::Scopes;
use crate::token::Token;
use crate::tooltipped::Tooltipped;
use crate::validator::Validator;
use crate::vic3::validate::validate_character_fields;

#[derive(Clone, Debug)]
pub struct CharacterTemplate {}

inventory::submit! {
    ItemLoader::Normal(Item::CharacterTemplate, CharacterTemplate::add)
}

impl CharacterTemplate {
    pub fn add(db: &mut Db, key: Token, block: Block) {
        db.add(Item::CharacterTemplate, key, block, Box::new(Self {}));
    }
}

// TODO: check that the "default" template exists

impl DbKind for CharacterTemplate {
    fn validate(&self, key: &Token, block: &Block, data: &Everything) {
        let mut vd = Validator::new(block, data);
        let mut sc = ScopeContext::new(Scopes::Country, key);

        if key.is("default") {
            // The default template must have all these fields filled out.
            vd.req_field("first_name");
            vd.req_field("last_name");
            vd.req_field("historical");
            vd.req_field("religion");
            vd.req_field("culture");
            vd.req_field("female");
            vd.req_field("home_region");
            vd.req_field("holding_type");
            vd.req_field("dna");
            vd.req_field("age");
            vd.req_field("interest_group");
            vd.req_field("commander_rank");
            vd.req_field("trait_generation");
        }

        validate_character_fields(key, block, data, &mut sc, &mut vd);

        vd.field_validated_block("commander_usage", |block, data| {
            let mut vd = Validator::new(block, data);
            vd.field_trigger_rooted("country_trigger", Tooltipped::No, Scopes::Country);
            vd.field_choice("role", &["general", "admiral"]);
            vd.field_date("earliest_usage_date");
            vd.field_date("latest_usage_date");
            vd.field_numeric_range("chance", 0.0..=100.0);
        });

        for field in &["interest_group_leader_usage", "agitator_usage"] {
            vd.field_validated_block(field, |block, data| {
                let mut vd = Validator::new(block, data);
                vd.field_trigger_rooted("country_trigger", Tooltipped::No, Scopes::Country);
                vd.field_trigger_rooted(
                    "interest_group_trigger",
                    Tooltipped::No,
                    Scopes::InterestGroup,
                );
                vd.field_date("earliest_usage_date");
                vd.field_date("latest_usage_date");
                vd.field_numeric_range("chance", 0.0..=100.0);
            });
        }

        vd.field_validated_block("executive_usage", |block, data| {
            let mut vd = Validator::new(block, data);
            vd.field_trigger_rooted("country_trigger", Tooltipped::No, Scopes::Country);
            vd.field_trigger_rooted("company_trigger", Tooltipped::No, Scopes::Company);
            vd.field_date("earliest_usage_date");
            vd.field_date("latest_usage_date");
            vd.field_numeric_range("chance", 0.0..=100.0);
        });

        // undocumented
        vd.field_bool("is_for_ruler_selector");
    }
}
