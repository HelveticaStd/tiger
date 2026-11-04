use crate::block::Block;
use crate::db::{Db, DbKind};
use crate::everything::Everything;
use crate::game::GameFlags;
use crate::item::{Item, ItemLoader};
use crate::scopes::Scopes;
use crate::token::Token;
use crate::tooltipped::Tooltipped;
use crate::validator::Validator;

/// AI-only categorisation of ship types, used by the AI to organise its navy into fleets and to
/// decide what to build.
#[derive(Clone, Debug)]
pub struct AiShipCategory {}

inventory::submit! {
    ItemLoader::Normal(GameFlags::Vic3, Item::AiShipCategory, AiShipCategory::add)
}

impl AiShipCategory {
    pub fn add(db: &mut Db, key: Token, block: Block) {
        db.add(Item::AiShipCategory, key, block, Box::new(Self {}));
    }
}

impl DbKind for AiShipCategory {
    fn validate(&self, _key: &Token, block: &Block, data: &Everything) {
        let mut vd = Validator::new(block, data);

        // When false, the AI does not build this category
        vd.field_trigger_rooted("can_build", Tooltipped::No, Scopes::Country);
    }
}
