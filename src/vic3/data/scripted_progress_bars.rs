use crate::block::Block;
use crate::context::ScopeContext;
use crate::db::{Db, DbKind};
use crate::desc::validate_desc;
use crate::everything::Everything;
use crate::game::GameFlags;
use crate::item::{Item, ItemLoader};
use crate::scopes::Scopes;
use crate::script_value::validate_progress_bar_value;
use crate::token::Token;
use crate::validate::validate_color;
use crate::validator::Validator;

#[derive(Clone, Debug)]
pub struct ScriptedProgressBar {}

inventory::submit! {
    ItemLoader::Normal(GameFlags::Vic3, Item::ScriptedProgressBar, ScriptedProgressBar::add)
}

impl ScriptedProgressBar {
    pub fn add(db: &mut Db, key: Token, block: Block) {
        db.add(Item::ScriptedProgressBar, key, block, Box::new(Self {}));
    }
}

/// The ready-made looks
const BAR_TYPES: &[&str] = &["default", "default_green", "default_bad"];

/// The keys for a custom look, used instead of one of the ready-made looks
const LOOK_KEYS: &[&str] = &[
    "progress_texture",
    "background_texture",
    "glow_texture",
    "glow_line_texture",
    "color",
    "marker",
    "left_icon",
    "right_icon",
];

/// Ready-made looks that were removed in 1.15
const REMOVED_BAR_TYPES: &[&str] =
    &["double_sided_gold", "double_sided_bad", "double_sided_two_spains", "double_sided_ryukyu"];

impl DbKind for ScriptedProgressBar {
    fn validate(&self, key: &Token, block: &Block, data: &Everything) {
        let mut vd = Validator::new(block, data);
        let mut sc = ScopeContext::new(Scopes::JournalEntry, key);

        vd.req_field("name");
        vd.field_validated_sc("name", &mut sc, validate_desc);
        vd.req_field("desc");
        vd.field_validated_sc("desc", &mut sc, validate_desc);
        vd.field_validated_sc("second_desc", &mut sc, validate_desc);

        vd.field_bool("is_inverted");

        vd.field_numeric("start_value");
        // These are evaluated in the journal entry's scope whenever the bar is clamped or shown
        let mut je_sc = ScopeContext::new(Scopes::Country, key);
        je_sc.define_name("journal_entry", Scopes::JournalEntry, key);
        vd.field_script_value("min_value", &mut je_sc);
        vd.field_script_value("max_value", &mut je_sc);

        // Either one of the ready-made looks, or any of the custom look keys.
        // Custom look keys that are left out fall back to the default blue bar.
        let has_look_keys = LOOK_KEYS.iter().any(|k| block.has_key(k));
        let has_removed_type = REMOVED_BAR_TYPES.iter().any(|k| block.has_key(k));
        if !has_look_keys && !has_removed_type {
            vd.req_field_one_of(BAR_TYPES);
        }
        for field in BAR_TYPES {
            vd.field_bool(field);
        }
        for field in REMOVED_BAR_TYPES {
            vd.replaced_field(
                field,
                "the custom look keys such as `marker` and `progress_texture` in 1.15",
            );
        }
        vd.field_item("progress_texture", Item::File);
        vd.field_item("background_texture", Item::File);
        vd.field_item("glow_texture", Item::File);
        vd.field_item("glow_line_texture", Item::File);
        vd.field_validated_block("color", validate_color);
        vd.field_bool("marker");
        // These are only shown in the journal entry panel
        vd.field_item("left_icon", Item::File);
        vd.field_item("right_icon", Item::File);

        // These are evaluated before the weekly/monthly/yearly journal entry pulses
        for field in &["weekly_progress", "monthly_progress", "yearly_progress"] {
            vd.field_validated_key(field, |key, bv, data| {
                let mut sc = ScopeContext::new(Scopes::Country, key);
                sc.define_name("journal_entry", Scopes::JournalEntry, key);
                validate_progress_bar_value(bv, data, &mut sc);
            });
        }
    }
}
