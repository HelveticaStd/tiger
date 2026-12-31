use crate::block::{BV, Block};
use crate::context::ScopeContext;
use crate::data::on_actions::validate_on_action;
use crate::db::{Db, DbKind};
use crate::desc::validate_desc;
use crate::effect::validate_effect;
use crate::everything::Everything;
use crate::item::{Item, ItemLoader};
use crate::report::{ErrorKey, Severity, err, warn};
use crate::scopes::Scopes;
use crate::token::Token;
use crate::tooltipped::Tooltipped;
use crate::validate::{validate_ifelse_sequence, validate_possibly_named_color};
use crate::validator::Validator;
use crate::vic3::validate::validate_dlc_or_list;

#[derive(Clone, Debug)]
pub struct JournalEntry {}

inventory::submit! {
    ItemLoader::Normal(Item::JournalEntry, JournalEntry::add)
}

impl JournalEntry {
    pub fn add(db: &mut Db, key: Token, block: Block) {
        db.add(Item::JournalEntry, key, block, Box::new(Self {}));
    }
}

impl DbKind for JournalEntry {
    fn validate(&self, key: &Token, block: &Block, data: &Everything) {
        let mut vd = Validator::new(block, data);

        data.verify_exists(Item::Localization, key);
        // TODO: make this depend on whether the journalentry uses the "goal" mechanic
        let loca = format!("{key}_goal");
        data.mark_used(Item::Localization, &loca);
        // Static alternate name for the concluded entry, for names that rely on scoped data
        let loca = format!("{key}_concluded");
        data.mark_used(Item::Localization, &loca);

        // The JE's own `context` overrides the context of its group
        let sc_context = if let Some(context) = block.get_field_value("context") {
            if context.is("none") { Scopes::None } else { Scopes::Country }
        } else if let Some(group) = block.get_field_value("group") {
            if data.item_has_property(Item::JournalEntryGroup, group.as_str(), "none_context") {
                Scopes::None
            } else {
                Scopes::Country
            }
        } else {
            Scopes::Country
        };
        let mut sc = ScopeContext::new(sc_context, key);
        sc.define_name("journal_entry", Scopes::JournalEntry, key);
        sc.define_name("target", Scopes::all(), key);

        let mut country_sc = ScopeContext::new(Scopes::Country, key);
        country_sc.define_name("journal_entry", Scopes::JournalEntry, key);
        country_sc.define_name("target", Scopes::all(), key);

        vd.field_item("group", Item::JournalEntryGroup);
        vd.field_choice("context", &["none", "country"]);
        vd.field_validated("dlc", validate_dlc_or_list);

        vd.field_item("icon", Item::File);

        vd.field_trigger("is_shown_when_inactive", Tooltipped::No, &mut sc);
        vd.field_trigger("should_be_involved", Tooltipped::No, &mut country_sc);
        vd.field_trigger("should_show_when_not_involved", Tooltipped::No, &mut country_sc);

        vd.multi_field_item("scripted_button", Item::ScriptedButton);

        vd.field_trigger("possible", Tooltipped::Yes, &mut sc);
        // undocumented
        vd.field_trigger("activation_description", Tooltipped::Yes, &mut sc);
        if sc_context == Scopes::Country {
            vd.field_trigger("disable_evaluation", Tooltipped::No, &mut sc);
        } else {
            vd.ban_field("disable_evaluation", || "journal entries with a country context");
        }
        vd.field_effect("immediate", Tooltipped::No, &mut sc);
        vd.field_effect("immediate_all_involved", Tooltipped::No, &mut country_sc);

        for field in &[
            "complete",
            "on_complete",
            "on_complete_all_involved",
            "fail",
            "on_fail",
            "on_fail_all_involved",
            "invalid",
            "on_invalid",
            "on_invalid_all_involved",
            "on_timeout",
            "on_timeout_all_involved",
            "event_outcome_completed_desc",
            "event_outcome_completed_effect_desc",
            "event_outcome_failed_desc",
            "event_outcome_failed_effect_desc",
            "event_outcome_invalidated_desc",
            "event_outcome_invalidated_effect_desc",
            "event_outcome_timeout_desc",
            "event_outcome_timeout_effect_desc",
            "custom_completion_header",
            "custom_failure_header",
            "custom_on_completion_header",
            "custom_on_failure_header",
        ] {
            vd.replaced_field(field, "`outcome` blocks in 1.15");
        }

        // Journal entry map mode
        let mut state_sc = ScopeContext::new(Scopes::State, key);
        state_sc.define_name("journal_entry", Scopes::JournalEntry, key);
        state_sc.define_name("target", Scopes::all(), key);
        vd.field_validated_block_sc("map_color", &mut state_sc, validate_map_color);
        vd.field_validated_block_sc("map_color_second", &mut state_sc, validate_map_color);
        vd.field_effect("map_tooltip", Tooltipped::Yes, &mut state_sc);

        vd.field_effect("on_become_involved_after_activation", Tooltipped::No, &mut country_sc);

        vd.multi_field_validated_block("widget", |block, data| {
            let mut vd = Validator::new(block, data);
            vd.field_item("gui", Item::File);
            vd.field_value("name");
            vd.field_value("container");
        });

        // For contextless JEs, the root is the country viewing the JE
        if !vd.field_validated_sc("reason", &mut country_sc, validate_desc) {
            let loca = format!("{key}_reason");
            data.verify_exists_implied(Item::Localization, &loca, key);
        }

        if !vd.field_validated_sc("status_desc", &mut sc, validate_desc) {
            data.mark_used(Item::Localization, &format!("{key}_status"));
        }

        vd.multi_field_validated_sc("event_outcome_activated_desc", &mut sc, validate_desc);
        vd.multi_field_validated_block_sc(
            "event_outcome_activated_effect_desc",
            &mut sc,
            validate_effect_desc,
        );

        vd.field_script_value("timeout", &mut sc);
        if let Some(token) = block.get_field_value("timeout")
            && token.is("0")
        {
            let msg = "as of 1.9.5, a timeout of 0 will close the journal entry immediately";
            err(ErrorKey::Logic).msg(msg).loc(token).push();
        }

        vd.field_list_items("modifiers_while_active", Item::Modifier);
        vd.multi_field_validated_block("scaling_modifiers_while_active", |block, data| {
            let mut vd = Validator::new(block, data);
            vd.req_field("modifier");
            vd.req_field("value");
            vd.field_item("modifier", Item::Modifier);
            vd.field_script_value("value", &mut sc);
        });

        for field in &["on_weekly_pulse", "on_monthly_pulse", "on_yearly_pulse"] {
            vd.multi_field_validated_block_sc(field, &mut sc, validate_on_action);
        }

        vd.field_script_value("current_value", &mut sc);
        vd.field_script_value("goal_add_value", &mut sc);
        vd.field_script_value("weight", &mut sc);
        vd.field_bool("highlight");

        vd.field_bool("transferable");
        vd.field_bool("can_revolution_inherit");

        vd.field_trigger("is_progressing", Tooltipped::No, &mut sc);
        vd.field_bool("progressbar");
        vd.multi_field_item("scripted_progress_bar", Item::ScriptedProgressBar);

        vd.field_bool("can_deactivate");

        if block.field_value_is("progressbar", "yes") {
            if !vd.field_validated_sc("progress_desc", &mut sc, validate_desc) {
                data.mark_used(Item::Localization, &format!("{key}_progress"));
            }
        } else {
            vd.ban_field("progress_desc", || "progressbar = yes");
        }

        vd.field_item("how_tutorial", Item::TutorialLesson);
        vd.field_item("why_tutorial", Item::TutorialLesson);

        vd.field_bool("should_be_pinned_by_default");
        vd.field_bool("should_be_pinned_by_default_involved");
        vd.field_bool("should_be_pinned_by_default_uninvolved_or_context");

        // undocumented

        vd.field_integer("active_update_frequency");
        vd.field_bool("should_update_on_player_command");
        vd.field_bool("display_progressbar_as_months");
        vd.field_trigger("is_shown_in_lobby", Tooltipped::No, &mut sc);

        // An outcome ends the journal entry, so its effects must not influence the script that runs
        // while the entry is active. That is why the outcomes come last.
        let mut timeout_outcome = None;
        let mut invalid_outcome = None;
        let mut has_outcomes = false;
        vd.multi_field_validated_block("outcome", |block, data| {
            // A journal entry ends with only one of its outcomes
            for sc in [&mut sc, &mut country_sc] {
                if has_outcomes {
                    sc.next_branch();
                } else {
                    sc.start_branches();
                }
            }
            has_outcomes = true;
            let flags = validate_outcome(block, data, &mut sc, &mut country_sc, sc_context);
            for (flag, slot) in
                [("timeout", &mut timeout_outcome), ("invalid_outcome", &mut invalid_outcome)]
            {
                if let Some(token) = flags.iter().find(|t| t.is(flag))
                    && let Some(prev) = slot.replace(token.clone())
                {
                    let msg = format!("at most one outcome can have the `{flag}` flag");
                    err(ErrorKey::Validation).msg(msg).loc(token).loc_msg(prev, "previous").push();
                }
            }
        });
        if has_outcomes {
            sc.finish_branches(false, data);
            country_sc.finish_branches(false, data);
        }
        if let Some(token) = block.get_key("timeout") {
            if timeout_outcome.is_none() && !block.field_value_is("timeout", "0") {
                let msg = "journal entry has a `timeout` but no outcome with `flags = { timeout }`";
                err(ErrorKey::FieldMissing).msg(msg).loc(token).push();
            }
        } else if let Some(token) = timeout_outcome {
            let msg = "timeout outcome will never be used without a `timeout`";
            warn(ErrorKey::Logic).msg(msg).loc(token).push();
        }

        vd.field_effect("on_no_longer_involved", Tooltipped::No, &mut country_sc);
    }
}

#[derive(Clone, Debug)]
pub struct JournalEntryGroup {}

inventory::submit! {
    ItemLoader::Normal(Item::JournalEntryGroup, JournalEntryGroup::add)
}

impl JournalEntryGroup {
    pub fn add(db: &mut Db, key: Token, block: Block) {
        db.add(Item::JournalEntryGroup, key, block, Box::new(Self {}));
    }
}

impl DbKind for JournalEntryGroup {
    fn validate(&self, key: &Token, block: &Block, data: &Everything) {
        data.verify_exists(Item::Localization, key);

        let mut vd = Validator::new(block, data);
        vd.field_choice("context", &["none", "country"]);
        vd.field_bool("updates_strategic_region_stances");
        vd.field_item("illustration", Item::File);
        vd.field_bool("themed");
    }

    fn has_property(
        &self,
        _key: &Token,
        block: &Block,
        property: &str,
        _data: &Everything,
    ) -> bool {
        if property == "none_context" {
            return block.get_field_value("context").is_some_and(|v| v.is("none"));
        }
        false
    }
}

/// Validate an `outcome` block, and return its flags.
fn validate_outcome(
    block: &Block,
    data: &Everything,
    sc: &mut ScopeContext,
    country_sc: &mut ScopeContext,
    sc_context: Scopes,
) -> Vec<Token> {
    let mut vd = Validator::new(block, data);
    let mut flags = Vec::new();
    vd.field_validated_list("flags", |token, _| {
        if token.is("hidden")
            || token.is("timeout")
            || token.is("invalid_outcome")
            || token.is("fails_subgoal")
            || token.is("historical")
        {
            flags.push(token.clone());
        } else {
            let msg = format!("unknown outcome flag `{token}`");
            err(ErrorKey::Choice).msg(msg).loc(token).push();
        }
    });
    let has_flag = |flag| flags.iter().find(|t: &&Token| t.is(flag));

    if let Some(token) = has_flag("invalid_outcome")
        && has_flag("hidden").is_none()
    {
        let msg = "an `invalid_outcome` must also be `hidden`";
        err(ErrorKey::Validation).msg(msg).loc(token).push();
    }

    if has_flag("hidden").is_none() {
        vd.req_field("header");
        vd.req_field("effect_header");
    }
    vd.field_localization("header", sc);
    vd.field_localization("effect_header", sc);
    vd.req_field("conclusion_desc");
    vd.field_localization("conclusion_desc", sc);
    vd.field_validated("color", validate_possibly_named_color);

    if let Some(token) = has_flag("timeout") {
        if let Some(trigger) = block.get_key("trigger") {
            let msg = "a timeout outcome has no `trigger`";
            warn(ErrorKey::Validation).msg(msg).loc(trigger).loc_msg(token, "timeout flag").push();
        }
    } else {
        vd.req_field("trigger");
    }
    vd.field_trigger("trigger", Tooltipped::Yes, sc);
    sc.branch_condition_done(false);
    vd.field_effect("effect", Tooltipped::Yes, sc);
    if sc_context == Scopes::None {
        vd.field_effect("effect_all_involved", Tooltipped::No, country_sc);
    } else {
        vd.ban_field("effect_all_involved", || "contextless journal entries");
    }
    vd.multi_field_validated_sc("event_outcome_desc", sc, validate_desc);
    vd.multi_field_validated_block_sc("event_outcome_effect_desc", sc, validate_effect_desc);
    flags
}

/// Validate a journal entry map mode color, which is computed like a script value
/// but results in a color.
fn validate_map_color(block: &Block, data: &Everything, sc: &mut ScopeContext) {
    let mut vd = Validator::new(block, data);
    // `limit` is only meaningful in the if/else_if blocks
    vd.field_trigger("limit", Tooltipped::No, sc);
    vd.field_validated("value", |bv: &BV, data| validate_possibly_named_color(bv, data));
    vd.field_validated_block("lerp", |block, data| {
        let mut vd = Validator::new(block, data);
        vd.req_field("min_color");
        vd.req_field("max_color");
        vd.req_field("factor");
        vd.field_validated("min_color", validate_possibly_named_color);
        vd.field_validated("max_color", validate_possibly_named_color);
        vd.field_script_value("factor", sc);
    });
    validate_ifelse_sequence(block, "if", "else_if", "else", Severity::Warning);
    for field in &["if", "else_if", "else"] {
        vd.multi_field_validated_block_sc(field, sc, validate_map_color);
    }
}

fn validate_effect_desc(block: &Block, data: &Everything, sc: &mut ScopeContext) {
    let mut vd = Validator::new(block, data);

    vd.field_localization("header", sc);
    // The effects are only used to generate the tooltip and never actually run, so it doesn't
    // matter that they are in no scope. Accept effects for any scope type.
    vd.field_validated_key_block("effect", |key, block, data| {
        sc.open_scope(Scopes::all(), key.clone());
        validate_effect(block, data, sc, Tooltipped::Yes);
        sc.close();
    });
}
