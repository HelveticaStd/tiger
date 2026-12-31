use crate::block::Block;
use crate::context::ScopeContext;
use crate::db::{Db, DbKind};
use crate::everything::Everything;
use crate::helpers::{stringify_choices, stringify_list};
use crate::item::{Item, ItemLoader};
use crate::report::{ErrorKey, err, untidy, warn};
use crate::scopes::Scopes;
use crate::token::Token;
use crate::tooltipped::Tooltipped;
use crate::validator::Validator;
use crate::vic3::tables::misc::STANCES;

#[derive(Clone, Debug)]
pub struct Ideology {}

inventory::submit! {
    ItemLoader::Normal(Item::Ideology, Ideology::add)
}

impl Ideology {
    pub fn add(db: &mut Db, key: Token, block: Block) {
        db.add(Item::Ideology, key, block, Box::new(Self {}));
    }
}

impl DbKind for Ideology {
    fn validate(&self, key: &Token, block: &Block, data: &Everything) {
        let mut vd = Validator::new(block, data);

        data.verify_exists(Item::Localization, key);
        let loca = format!("{key}_desc");
        data.verify_exists_implied(Item::Localization, &loca, key);

        vd.field_item("icon", Item::File);
        vd.field_bool("show_in_list");

        vd.field_bool("character_ideology");
        if block.field_value_is("character_ideology", "yes") {
            vd.field_trigger_rooted("country_trigger", Tooltipped::No, Scopes::Country);
            vd.field_trigger_rooted(
                "interest_group_leader_trigger",
                Tooltipped::No,
                Scopes::InterestGroup,
            );
            vd.field_trigger_rooted(
                "non_interest_group_leader_trigger",
                Tooltipped::No,
                Scopes::Character,
            );
            vd.field_script_value_rooted("interest_group_leader_weight", Scopes::InterestGroup);
            vd.field_script_value_builder("non_interest_group_leader_weight", |key| {
                let mut sc = ScopeContext::new(Scopes::Character, key);
                // The game only evaluates this when it generates a character. That happens in a
                // country, and only for characters that have an interest group.
                sc.exists_links(sc.this_place(), "owner", key);
                sc.exists_links(sc.this_place(), "interest_group", key);
                sc
            });
            vd.ban_field("priority", || "character_ideology = no");
        } else {
            vd.ban_field("country_trigger", || "character_ideology = yes");
            vd.ban_field("interest_group_leader_trigger", || "character_ideology = yes");
            vd.ban_field("non_interest_group_leader_trigger", || "character_ideology = yes");
            vd.ban_field("interest_group_leader_weight", || "character_ideology = yes");
            vd.ban_field("non_interest_group_leader_weight", || "character_ideology = yes");
            vd.field_numeric("priority");
        }

        vd.unknown_block_fields(|key, block| {
            data.verify_exists(Item::LawGroup, key);
            let mut vd = Validator::new(block, data);
            vd.unknown_value_fields(|key, value| {
                data.verify_exists(Item::LawType, key);
                warn_law_variant(key, data);
                if !STANCES.contains(&value.as_str()) {
                    let msg = format!("expected one of {}", stringify_choices(STANCES));
                    warn(ErrorKey::Choice).msg(msg).loc(value).push();
                }
            });
            check_partial_lawgroup(key, block, data);
        });
    }

    fn has_property(
        &self,
        _key: &Token,
        block: &Block,
        property: &str,
        _data: &Everything,
    ) -> bool {
        property == "character_ideology" && block.field_value_is("character_ideology", "yes")
    }
}

/// Warn if `law` is a variant law, meaning a law with a `parent`.
fn warn_law_variant(law: &Token, data: &Everything) {
    if let Some((_, block)) = data.get_key_block(Item::LawType, law.as_str())
        && let Some(parent) = block.get_field_value("parent")
    {
        let msg = format!("`{law}` is a variant of `{parent}`");
        let info = "law variants inherit their ideological stances from the parent law";
        warn(ErrorKey::WrongUse).msg(msg).info(info).loc(law).loc_msg(parent, "parent law").push();
    }
}

/// Report an ideology's `lawgroup` entry if it omits any non-variant law of that lawgroup.
/// Variant laws are those with a `parent`. They inherit their stance from the parent law.
/// Laws with a `#tiger-no-ideology` annotation are exempt.
fn check_partial_lawgroup(lawgroup: &Token, stances: &Block, data: &Everything) {
    let mut missing: Vec<&str> = data
        .database
        .iter_key_block(Item::LawType)
        .filter(|(law, block)| {
            block.field_value_is("group", lawgroup.as_str())
                && !block.has_key("parent")
                && !stances.has_key(law.as_str())
                && !data.item_has_property(Item::LawType, law.as_str(), "no_ideology")
        })
        .map(|(law, _)| law.as_str())
        .collect();
    if !missing.is_empty() {
        missing.sort_unstable();
        let msg = format!("ideology does not list every law in `{lawgroup}`");
        let info = format!("missing {}", stringify_list(&missing));
        untidy(ErrorKey::Design).msg(msg).info(info).loc(lawgroup).push();
    }
}

/// Report an error if `ideology` names an ideology that exists but is not a character ideology.
/// `ideology` may also be an `i:` or `ideology:` target; other targets are not checked.
pub fn verify_character_ideology(ideology: &Token, data: &Everything) {
    if is_character_ideology(ideology, data) == Some(false) {
        let msg = format!("`{}` is not a character ideology", ideology_name(ideology));
        err(ErrorKey::WrongUse).msg(msg).loc(ideology).push();
    }
}

/// Report an error if `ideology` names a character ideology.
/// `ideology` may also be an `i:` or `ideology:` target; other targets are not checked.
pub fn verify_non_character_ideology(ideology: &Token, data: &Everything) {
    if is_character_ideology(ideology, data) == Some(true) {
        let msg = format!("`{}` is a character ideology", ideology_name(ideology));
        err(ErrorKey::WrongUse).msg(msg).loc(ideology).push();
    }
}

/// Strip an `i:` or `ideology:` prefix from `ideology`.
fn ideology_name(ideology: &Token) -> Token {
    ideology
        .strip_prefix("i:")
        .or_else(|| ideology.strip_prefix("ideology:"))
        .unwrap_or_else(|| ideology.clone())
}

/// Whether `ideology` is a character ideology, or `None` if it isn't a known ideology.
fn is_character_ideology(ideology: &Token, data: &Everything) -> Option<bool> {
    let name = ideology_name(ideology);
    data.item_exists(Item::Ideology, name.as_str())
        .then(|| data.item_has_property(Item::Ideology, name.as_str(), "character_ideology"))
}
