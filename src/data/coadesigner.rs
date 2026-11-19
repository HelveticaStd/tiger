use crate::block::Block;
use crate::db::{Db, DbKind};
use crate::everything::Everything;
use crate::item::{Item, ItemLoader};
use crate::token::Token;
use crate::validator::Validator;

#[derive(Clone, Debug)]
pub struct CoaDesignerColoredEmblem {}

inventory::submit! {
    ItemLoader::Normal(Item::CoaDesignerColoredEmblem, CoaDesignerColoredEmblem::add)
}

impl CoaDesignerColoredEmblem {
    pub fn add(db: &mut Db, key: Token, block: Block) {
        db.add(Item::CoaDesignerColoredEmblem, key, block, Box::new(Self {}));
    }
}

impl DbKind for CoaDesignerColoredEmblem {
    fn validate(&self, key: &Token, block: &Block, data: &Everything) {
        let mut vd = Validator::new(block, data);

        let pathname = format!("{}{key}", Item::CoaDesignerColoredEmblem.path());
        data.verify_exists_implied(Item::File, &pathname, key);

        vd.field_integer_range("colors", 0..=5);
        vd.field_bool("visible");
        if let Some(token) = vd.field_value("category") {
            let loca = format!("COA_DESIGNER_CATEGORY_{token}");
            data.verify_exists_implied(Item::Localization, &loca, token);
        }
    }
}

#[derive(Clone, Debug)]
pub struct CoaDesignerPattern {}

inventory::submit! {
    ItemLoader::Normal(Item::CoaDesignerPattern, CoaDesignerPattern::add)
}

impl CoaDesignerPattern {
    pub fn add(db: &mut Db, key: Token, block: Block) {
        db.add(Item::CoaDesignerPattern, key, block, Box::new(Self {}));
    }
}

impl DbKind for CoaDesignerPattern {
    fn validate(&self, key: &Token, block: &Block, data: &Everything) {
        let mut vd = Validator::new(block, data);

        let pathname = format!("{}{key}", Item::CoaDesignerPattern.path());
        data.verify_exists_implied(Item::File, &pathname, key);

        vd.field_integer_range("colors", 0..=5);
        vd.field_bool("visible");
    }
}
