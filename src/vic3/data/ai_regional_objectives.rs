use crate::block::Block;
use crate::context::ScopeContext;
use crate::db::{Db, DbKind};
use crate::everything::Everything;
use crate::game::GameFlags;
use crate::item::{Item, ItemLoader};
use crate::scopes::Scopes;
use crate::token::Token;
use crate::tooltipped::Tooltipped;
use crate::validator::Validator;

#[derive(Clone, Debug)]
pub struct AiRegionalObjectiveType {}

inventory::submit! {
    ItemLoader::Normal(GameFlags::Vic3, Item::AiRegionalObjectiveType, AiRegionalObjectiveType::add)
}

impl AiRegionalObjectiveType {
    pub fn add(db: &mut Db, key: Token, block: Block) {
        db.add(Item::AiRegionalObjectiveType, key, block, Box::new(Self {}));
    }
}

impl DbKind for AiRegionalObjectiveType {
    fn validate(&self, key: &Token, block: &Block, data: &Everything) {
        let mut vd = Validator::new(block, data);

        data.verify_exists(Item::Localization, key);
        let loca = format!("{key}_desc");
        data.verify_exists_implied(Item::Localization, &loca, key);

        vd.req_field("stances");
        vd.field_list_items("stances", Item::AiStrategicRegionStanceType);

        let sc_builder = || {
            let mut sc = ScopeContext::new(Scopes::Country, key);
            sc.define_name("target_region", Scopes::StrategicRegion, key);
            sc.define_name("target_stance", Scopes::AiStrategicRegionStanceType, key);
            sc
        };

        vd.field_trigger("possible", Tooltipped::No, &mut sc_builder());
        vd.req_field("complete");
        vd.field_trigger("complete", Tooltipped::No, &mut sc_builder());
        vd.field_trigger("invalid", Tooltipped::No, &mut sc_builder());

        let mut sc = sc_builder();
        sc.define_name("target_country", Scopes::Country, key);
        vd.field_trigger("country_target", Tooltipped::No, &mut sc);
        let mut sc = sc_builder();
        sc.define_name("target_state", Scopes::State, key);
        vd.field_trigger("state_target", Tooltipped::No, &mut sc);

        vd.field_effect("on_create", Tooltipped::No, &mut sc_builder());
        vd.field_effect("on_complete", Tooltipped::No, &mut sc_builder());
        vd.field_effect("on_invalid", Tooltipped::No, &mut sc_builder());
        vd.field_script_value("weight", &mut sc_builder());
    }
}
