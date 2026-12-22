use crate::block::Block;
use crate::db::{Db, DbKind};
use crate::everything::Everything;
use crate::item::{Item, ItemLoader};
use crate::modif::validate_modifs;
use crate::report::{ErrorKey, untidy};
use crate::scopes::Scopes;
use crate::token::Token;
use crate::tooltipped::Tooltipped;
use crate::validator::Validator;
use crate::vic3::modif::ModifKinds;

#[derive(Clone, Debug)]
pub struct Amendment {}

inventory::submit! {
    ItemLoader::Normal(Item::Amendment, Amendment::add)
}

impl Amendment {
    pub fn add(db: &mut Db, key: Token, block: Block) {
        db.add(Item::Amendment, key, block, Box::new(Self {}));
    }
}

impl DbKind for Amendment {
    fn validate(&self, key: &Token, block: &Block, data: &Everything) {
        let mut vd = Validator::new(block, data);

        data.verify_exists(Item::Localization, key);
        data.verify_exists_implied(Item::Localization, &format!("{key}_desc"), key);

        vd.field_item("parent", Item::LawType);

        vd.field_list_items("allowed_laws", Item::LawType);
        if let Some(parent) = block.get_field_value("parent") {
            let allowed_laws = block.get_field_list("allowed_laws").unwrap_or_default();
            if allowed_laws.is_empty() {
                let msg = "amendment has a parent law but no `allowed_laws`";
                let info = "amendments with a parent law should be restricted from being added to their own parent law due to enactment stances";
                untidy(ErrorKey::Design).msg(msg).info(info).loc(parent).push();
            } else if let Some(law) = allowed_laws.iter().find(|law| law.is(parent.as_str())) {
                let msg = format!("parent law `{law}` is also listed in `allowed_laws`");
                let info = "parent law should be distinct from attached laws for enactment stance purposes";
                untidy(ErrorKey::Design).msg(msg).info(info).loc(law).push();
            }
        }

        vd.multi_field_validated_block("modifier", |block, data| {
            let vd = Validator::new(block, data);
            validate_modifs(block, data, ModifKinds::Country, vd);
        });

        vd.multi_field_validated_block("sponsor_modifier", |block, data| {
            let vd = Validator::new(block, data);
            validate_modifs(block, data, ModifKinds::InterestGroup, vd);
        });

        for tax_modifier in &[
            "tax_modifier_very_low",
            "tax_modifier_low",
            "tax_modifier_medium",
            "tax_modifier_high",
            "tax_modifier_very_high",
        ] {
            vd.multi_field_validated_block(tax_modifier, |block, data| {
                let vd = Validator::new(block, data);
                validate_modifs(block, data, ModifKinds::Country, vd);
            });
        }

        vd.field_item("institution", Item::Institution);
        vd.multi_field_validated_block("institution_modifier", |block, data| {
            let vd = Validator::new(block, data);
            validate_modifs(block, data, ModifKinds::Country, vd);
        });

        vd.field_trigger_rooted("possible", Tooltipped::No, Scopes::Country);

        vd.field_trigger_rooted("can_repeal", Tooltipped::Yes, Scopes::Country);

        vd.field_trigger_rooted("would_sponsor", Tooltipped::Yes, Scopes::InterestGroup);

        vd.field_trigger_rooted("ai_will_revoke", Tooltipped::Yes, Scopes::Country);
        vd.field_script_value_rooted("ai_revoke_weight_modifier", Scopes::Country); // undocumented

        vd.field_numeric("amendment_activism_multiplier");

        vd.field_effect_rooted("on_activate", Tooltipped::Yes, Scopes::Country);
        vd.field_effect_rooted("on_deactivate", Tooltipped::Yes, Scopes::Country);
    }
}
