use crate::block::Block;
use crate::context::ScopeContext;
use crate::db::{Db, DbKind};
use crate::desc::validate_desc;
use crate::everything::Everything;
use crate::game::GameFlags;
use crate::item::{Item, ItemLoader};
use crate::scopes::Scopes;
use crate::token::Token;
use crate::tooltipped::Tooltipped;
use crate::validate::validate_possibly_named_color;
use crate::validator::Validator;

#[derive(Clone, Debug)]
pub struct Party {}

inventory::submit! {
    ItemLoader::Normal(GameFlags::Vic3, Item::Party, Party::add)
}

impl Party {
    pub fn add(db: &mut Db, key: Token, block: Block) {
        db.add(Item::Party, key, block, Box::new(Self {}));
    }
}

impl DbKind for Party {
    fn validate(&self, key: &Token, block: &Block, data: &Everything) {
        let mut vd = Validator::new(block, data);
        let mut country_sc = ScopeContext::new(Scopes::Country, key);
        let mut ig_sc = ScopeContext::new(Scopes::InterestGroup, key);

        vd.field_validated("color", validate_possibly_named_color);
        vd.field_validated_sc("name", &mut country_sc, validate_desc);

        vd.field_trigger_rooted("valid_for_country", Tooltipped::No, Scopes::Country);
        vd.field_trigger_rooted(
            "available_for_interest_group",
            Tooltipped::No,
            Scopes::InterestGroup,
        );

        // The number of IGs that would join this party before the root IG
        ig_sc.define_name("number", Scopes::Value, key);
        // Whether the root IG would be founding this party rather than joining an existing one
        ig_sc.define_name("founding_party", Scopes::Bool, key);
        vd.field_script_value("join_weight", &mut ig_sc);

        // TODO: what else is allowed here?
        vd.field_validated_block("icon", |block, data| {
            let mut vd = Validator::new(block, data);
            vd.field_item("default", Item::File);
        });
        vd.multi_field_list_items("unlocking_technologies", Item::Technology);
    }
}
