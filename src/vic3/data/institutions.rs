use crate::block::Block;
use crate::context::ScopeContext;
use crate::db::{Db, DbKind};
use crate::desc::validate_desc;
use crate::everything::Everything;
use crate::game::GameFlags;
use crate::item::{Item, ItemLoader};
use crate::modif::validate_modifs;
use crate::scopes::Scopes;
use crate::token::Token;
use crate::validator::Validator;
use crate::vic3::modif::ModifKinds;
use crate::vic3::tables::modifs::maybe_warn_modifiable_capitalization;

#[derive(Clone, Debug)]
pub struct Institution {}

inventory::submit! {
    ItemLoader::Normal(GameFlags::Vic3, Item::Institution, Institution::add)
}

impl Institution {
    pub fn add(db: &mut Db, key: Token, block: Block) {
        db.add(Item::Institution, key, block, Box::new(Self {}));
    }
}

impl DbKind for Institution {
    fn validate(&self, key: &Token, block: &Block, data: &Everything) {
        let mut vd = Validator::new(block, data);

        maybe_warn_modifiable_capitalization(key);

        data.verify_exists(Item::Localization, key);
        let loca = format!("{key}_desc");
        data.verify_exists_implied(Item::Localization, &loca, key);

        vd.req_field("icon");
        vd.field_item("icon", Item::File);
        vd.req_field("background_texture");
        vd.field_item("background_texture", Item::File);
        // Flavours the institution name; falls back to the institution key when nothing matches
        vd.field_validated_sc(
            "dynamic_name",
            &mut ScopeContext::new(Scopes::Country, key),
            validate_desc,
        );

        vd.field_validated_block("modifier", |block, data| {
            let vd = Validator::new(block, data);
            validate_modifs(block, data, ModifKinds::Country, vd);
        });
    }
}
