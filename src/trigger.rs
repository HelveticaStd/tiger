//! Validate triggers, which are parts of the script that specify yes or no conditions.

use bitflags::bitflags;

use std::str::FromStr;

use crate::block::{BV, Block, Comparator, Eq::*, Field};
use crate::context::{
    Check, CheckBuilder, CheckLogic, IfElseBranches, NullRemedy, Reason, ScopeContext, Temporary,
};
use crate::data::genes::Gene;
use crate::data::trigger_localization::validate_trigger_localization;
use crate::date::Date;
use crate::desc::validate_desc;
use crate::effect::scope_effect;
use crate::everything::Everything;
use crate::helpers::stringify_choices;
use crate::index::BlockKind;
use crate::item::Item;
use crate::lowercase::Lowercase;
use crate::modif::verify_modif_exists;
use crate::place::Place;
use crate::report::{ErrorKey, Severity, err, fatal, tips, warn};
use crate::scopes::{
    ArgumentValue, Scopes, needs_prefix, scope_iterator, scope_prefix, scope_to_scope,
};
use crate::script_value::validate_script_value;
use crate::token::{Loc, Token};
use crate::tooltipped::Tooltipped;
use crate::validate::{
    ListType, precheck_iterator_fields, validate_identifier, validate_ifelse_sequence,
    validate_inside_iterator, validate_iterator_fields, validate_type_scope_block,
};
use crate::validator::Validator;
use crate::variables::{VarKind, VarRef};
use crate::vic3::tables::nullability::{
    country_implied_by_trigger, country_needed_by, links_implied_by_trigger,
};
use crate::vic3::tables::renames::{RENAMED_TRIGGERS, rename};

/// Look up a trigger token that evaluates to a trigger value.
///
/// `name` is the token. `data` is used in special cases to verify the name dynamically,
/// for example, `<lifestyle>_xp` is only a valid trigger if `<lifestyle>` is present in
/// the database.
///
/// Returns the inscopes valid for the trigger and the output trigger value type.
pub fn scope_trigger(name: &Token, data: &Everything) -> Option<(Scopes, Trigger)> {
    let scope_trigger = crate::vic3::tables::triggers::scope_trigger;
    scope_trigger(name, data)
}

/// The standard interface to trigger validation. Validates a trigger in the given [`ScopeContext`].
///
/// `tooltipped` determines what warnings are emitted related to tooltippability of the triggers
/// inside the block. The script that is validated next is assumed to run only if the trigger is true.
///
/// See [`ScopeContext::forget_checks()`] for how to end that assumption.
///
/// Returns true iff the trigger had side effects (such as saving scopes).
pub fn validate_trigger(
    block: &Block,
    data: &Everything,
    sc: &mut ScopeContext,
    tooltipped: Tooltipped,
) -> bool {
    let vd = Validator::new(block, data);
    let side_effects = validate_trigger_internal(
        Lowercase::empty(),
        ListType::None,
        block,
        data,
        sc,
        vd,
        tooltipped,
        false,
    );
    sc.assume_true();
    side_effects
}

/// Like [`validate_trigger`] but specifies a maximum [`Severity`] for the reports emitted by this
/// validation. Used to validate triggers in item definitions that don't warrant the `Error` level.
///
/// Returns true iff the trigger had side effects (such as saving scopes).
pub fn validate_trigger_max_sev(
    block: &Block,
    data: &Everything,
    sc: &mut ScopeContext,
    tooltipped: Tooltipped,
    max_sev: Severity,
) -> bool {
    let mut vd = Validator::new(block, data);
    vd.set_max_severity(max_sev);
    let side_effects = validate_trigger_internal(
        Lowercase::empty(),
        ListType::None,
        block,
        data,
        sc,
        vd,
        tooltipped,
        false,
    );
    sc.assume_check();
    side_effects
}

/// The interface to trigger validation when [`validate_trigger`] is too limited.
///
/// `caller` is the key that opened this trigger. It is used to determine which special cases apply.
/// For example, if `caller` is `trigger_if` then a `limit` block is expected.
///
/// `in_list` specifies whether this trigger is directly in an `any_` iterator. It is also used to
/// determine which special cases apply.
///
/// `negated` is true iff this trigger is tested in a negative sense, for example if it is
/// somewhere inside a `NOT = { ... }` block. `negated` is propagated to all sub-blocks and is
/// flipped when another `NOT` or similar is encountered inside this one.
///
/// What the trigger says about the existence of named scopes is left in `sc`, for
/// [`ScopeContext::take_check()`] or [`ScopeContext::assume_check()`].
///
/// Returns true iff the trigger had side effects (such as saving scopes).
// TODO: `in_list` could be removed if the code checks directly for the `any_` prefix instead.
#[allow(clippy::too_many_arguments)]
pub fn validate_trigger_internal(
    caller: &Lowercase,
    ltype: ListType,
    block: &Block,
    data: &Everything,
    sc: &mut ScopeContext,
    mut vd: Validator,
    mut tooltipped: Tooltipped,
    negated: bool,
) -> bool {
    let mut side_effects = false;
    let max_sev = vd.max_severity();
    let checkpoint = sc.checkpoint();
    let mut limit_check = Check::default();
    vd.set_case_sensitive(false);

    // If this condition looks weird, it's because the negation from for example NOR has already
    // been applied to the `negated` value.
    if tooltipped == Tooltipped::FailuresOnly
        && ((negated && (caller == "and" || caller == "nand"))
            || (!negated && (caller == "or" || caller == "nor" || caller == "all_false")))
    {
        let true_negated = if caller == "nor" || caller == "all_false" || caller == "and" {
            "negated "
        } else {
            ""
        };
        let msg = format!(
            "{true_negated}{} is a too complex trigger to be tooltipped in a trigger that shows failures only.",
            caller.to_uppercase()
        );
        let info = "Try adding a custom_description or custom_tooltip, or simplifying the trigger";
        warn(ErrorKey::Tooltip).msg(msg).info(info).loc(block).push();
    }

    if block.num_items() == 1 {
        if caller == "and" {
            let msg = "AND with only one item inside is useless";
            let info = "you can remove the AND and just have the item there";
            tips(ErrorKey::Performance).msg(msg).info(info).loc(block).push();
        } else if caller == "or" {
            let msg = "OR with only one item inside is probably not what you intended";
            warn(ErrorKey::Logic).weak().msg(msg).loc(block).push();
        }
    }

    if caller == "trigger_if" || caller == "trigger_else_if" || caller == "trigger_else" {
        if caller != "trigger_else" && caller != "else" {
            vd.req_field_warn("limit");
        }
        vd.field_validated_key_block("limit", |key, block, data| {
            if caller == "trigger_else" {
                let msg = "`trigger_else` with a `limit` does work, but may indicate a mistake";
                let info = "normally you would use `trigger_else_if` instead.";
                tips(ErrorKey::IfElse).msg(msg).info(info).loc(key).push();
            }
            side_effects |= validate_trigger(block, data, sc, Tooltipped::No);
        });
        limit_check = sc.take_check();
        sc.set_check(limit_check.clone());
        sc.branch_condition_done(true);
    } else {
        vd.ban_field("limit", || "`trigger_if`, `trigger_else_if` or `trigger_else`");
    }

    if ltype == ListType::None {
        vd.ban_field("filter", || "lists");
    } else {
        vd.field_validated_block("filter", |block, data| {
            side_effects |= validate_trigger(block, data, sc, Tooltipped::No);
        });
    }

    validate_iterator_fields(caller, ltype, sc, &mut vd, &mut tooltipped, false);

    if ltype != ListType::None {
        validate_inside_iterator(caller, ltype, data, sc, &mut vd);
    }

    // TODO: the custom_description and custom_tooltip logic is duplicated for effects
    if caller == "custom_description" || caller == "custom_tooltip" {
        vd.req_field("text");
        if caller == "custom_tooltip" {
            vd.field_item("text", Item::Localization);
        } else if let Some(token) = vd.field_value("text") {
            validate_trigger_localization(token, data, tooltipped, negated);
        }
        vd.field_target_ok_this("subject", sc, Scopes::non_primitive());
    } else {
        vd.ban_field("text", || "`custom_description` or `custom_tooltip`");
        vd.ban_field("subject", || "`custom_description` or `custom_tooltip`");
    }

    if caller == "custom_description" {
        // object and value are handled in the loop
    } else {
        vd.ban_field("object", || "`custom_description`");
    }

    if caller == "modifier" {
        // desc is handled in the loop
        // mark add and factor as known
        vd.multi_field("add");
        vd.multi_field("factor");
        vd.field_validated_block("trigger", |block, data| {
            side_effects |= validate_trigger(block, data, sc, Tooltipped::No);
        });
    } else {
        vd.ban_field("add", || "`modifier` or script values");
        vd.ban_field("factor", || "`modifier` blocks");
        vd.ban_field("desc", || "`modifier` or script values");
        vd.ban_field("trigger", || "`modifier` blocks");
    }

    if caller == "calc_true_if" {
        vd.req_field("amount");
        // TODO: verify these are integers
        vd.multi_field_any_cmp("amount");
    } else if ltype == ListType::None {
        vd.ban_field("amount", || "`calc_true_if`");
    }

    validate_ifelse_sequence(
        block,
        "trigger_if",
        "trigger_else_if",
        "trigger_else",
        Severity::Fatal,
    );

    let logic = if caller == "or" || caller == "nor" || caller == "not" || caller == "all_false" {
        CheckLogic::Any
    } else if caller == "calc_true_if" || caller == "weighted_calc_true_if" {
        CheckLogic::Unknown
    } else {
        CheckLogic::All
    };
    let mut builder = CheckBuilder::new(logic);
    let mut branches = IfElseBranches::new("trigger_if", "trigger_else_if", "trigger_else");
    let mut sequence = None;
    vd.unknown_fields_any_cmp(|key, cmp, bv| {
        if !branches.continues(key) {
            finish_trigger_sequence(&mut branches, &mut sequence, &mut builder, sc, data);
        }
        let checkpoint = sc.checkpoint();
        branches.next_field(key, bv, sc, data);
        let earlier = branches.is_open().then(|| sc.failed_conditions());

        let field_checkpoint = sc.checkpoint();
        sc.set_check(Check::default());
        side_effects |=
            validate_trigger_field(caller, key, cmp, bv, data, sc, tooltipped, negated, max_sev);
        let check = sc.take_check();
        sc.forget_checks(field_checkpoint);

        if let Some(earlier) = earlier {
            let (so_far, _) = sequence.get_or_insert_with(|| (Check::impossible(), checkpoint));
            *so_far = std::mem::take(so_far).either(check.given(&earlier));
        } else {
            builder.add(check, sc);
        }
    });
    finish_trigger_sequence(&mut branches, &mut sequence, &mut builder, sc, data);

    if caller == "modifier" {
        // check add and factor at the end, accounting for any temporary scope saved
        // elsewhere in the block.
        vd.multi_field_validated("add", |bv, data| {
            validate_script_value(bv, data, sc);
            side_effects = true;
        });

        vd.multi_field_validated("factor", |bv, data| {
            validate_script_value(bv, data, sc);
            side_effects = true;
        });
    }

    sc.forget_checks(checkpoint);
    sc.set_check(builder.finish().given(&limit_check));
    sc.record_block(block, BlockKind::Trigger, data);
    side_effects
}

/// If a `trigger_if` sequence is in progress, finish it and add its outcome to `builder`.
///
/// `sequence` holds the combined outcome of its branches, and the checkpoint from before it.
fn finish_trigger_sequence(
    branches: &mut IfElseBranches,
    sequence: &mut Option<(Check, usize)>,
    builder: &mut CheckBuilder,
    sc: &mut ScopeContext,
    data: &Everything,
) {
    if let Some((mut check, checkpoint)) = sequence.take() {
        if branches.may_skip_all() {
            // The sequence is true if none of its branches apply
            check = check.either(sc.failed_conditions());
        }
        branches.finish(sc, data);
        sc.forget_checks(checkpoint);
        builder.add(check, sc);
    }
}

/// Validate a single field in a trigger block. `caller` is the key that opened the block.
///
/// Returns true iff the trigger had side effects (such as saving scopes).
#[allow(clippy::too_many_arguments)]
fn validate_trigger_field(
    caller: &Lowercase,
    key: &Token,
    cmp: Comparator,
    bv: &BV,
    data: &Everything,
    sc: &mut ScopeContext,
    tooltipped: Tooltipped,
    negated: bool,
    max_sev: Severity,
) -> bool {
    if key.is("value") {
        validate_script_value(bv, data, sc);
        return true;
    }

    if key.is("desc") || key.is("DESC") {
        validate_desc(bv, data, sc);
        return false;
    }

    if key.is("object") {
        if let Some(token) = bv.expect_value() {
            validate_target_ok_this(token, data, sc, Scopes::non_primitive());
        }
        return false;
    }

    if let Some((it_type, it_name)) = key.split_once('_')
        && let Ok(ltype) = it_type.as_str().parse::<ListType>()
        && let Some((inscopes, outscope)) = scope_iterator(&it_name, data, sc)
    {
        if !ltype.is_for_triggers() {
            let msg = format!("cannot use `{it_type}_` list in a trigger");
            err(ErrorKey::Validation).msg(msg).loc(key).push();
            return false;
        }
        sc.expect(inscopes, &Reason::Token(key.clone()), data);
        let mut side_effects = false;
        if let Some(block) = bv.expect_block() {
            precheck_iterator_fields(ltype, it_name.as_str(), block, data, sc);
            sc.open_iterator(outscope, key, data);
            sc.enter_loop();
            let mut vd = Validator::new(block, data);
            vd.set_max_severity(max_sev);
            side_effects = validate_trigger_internal(
                &Lowercase::new(it_name.as_str()),
                ltype,
                block,
                data,
                sc,
                vd,
                tooltipped,
                negated,
            );
            sc.exit_loop();
            sc.record_hint(block, data);
            sc.close();
            let check = sc.take_check();
            // With `count` or `percent`, it can be true without any of the scopes matching.
            if !block.has_key("count") && !block.has_key("percent") {
                sc.set_check(check.only_if_true());
                sc.exists_item(&it_name, block);
            }
        }
        return side_effects;
    }

    if caller == "weighted_calc_true_if" && data.get_trigger(key).is_some() {
        let msg = "scripted triggers don't work in `weighted_calc_true_if` (confirmed for 1.16)";
        err(ErrorKey::Bugs).msg(msg).loc(key).push();
    }

    validate_trigger_key_bv(key, cmp, bv, data, sc, tooltipped, negated, max_sev)
}

/// Validate a trigger given its key and argument. It is like [`validate_trigger_internal`] except
/// that all special cases are assumed to have been handled. This is the interface used for the
/// `switch` effect, where the key and argument are not together in the script.
///
/// Returns true iff the trigger had side effects (such as saving scopes).
#[allow(clippy::too_many_arguments)] // nothing can be cut
pub fn validate_trigger_key_bv(
    key: &Token,
    cmp: Comparator,
    bv: &BV,
    data: &Everything,
    sc: &mut ScopeContext,
    tooltipped: Tooltipped,
    negated: bool,
    max_sev: Severity,
) -> bool {
    let mut side_effects = false;

    // Scripted trigger?
    if let Some(trigger) = data.get_trigger(key) {
        match bv {
            BV::Value(token) => {
                if !(token.is("yes") || token.is("no") || token.is("YES") || token.is("NO")) {
                    warn(ErrorKey::Validation).msg("expected yes or no").loc(token).push();
                }
                if !trigger.macro_parms().is_empty() {
                    fatal(ErrorKey::Macro).msg("expected macro arguments").loc(token).push();
                    return side_effects;
                }
                let is_no = token.lowercase_is("no");
                let negated = if token.is("no") { !negated } else { negated };
                // TODO: check side_effects
                trigger.validate_call(key, data, sc, tooltipped, negated);
                if is_no {
                    let check = sc.take_check().negate();
                    sc.set_check(check);
                }
            }
            BV::Block(block) => {
                let parms = trigger.macro_parms();
                if parms.is_empty() {
                    let msg = "this scripted trigger does not need macro arguments";
                    fatal(ErrorKey::Macro).msg(msg).loc(block).push();
                } else {
                    let mut vec = Vec::new();
                    let mut vd = Validator::new(block, data);
                    vd.set_max_severity(max_sev);
                    for parm in &parms {
                        if let Some(token) = vd.field_value(parm) {
                            vec.push(token.clone());
                        } else {
                            let msg = format!("this scripted trigger needs parameter {parm}");
                            err(ErrorKey::Macro).msg(msg).loc(block).push();
                            return side_effects;
                        }
                    }
                    vd.unknown_value_fields(|key, _value| {
                        let msg = format!("this scripted trigger does not need parameter {key}");
                        let info = "supplying an unneeded parameter often causes a crash";
                        fatal(ErrorKey::Macro).msg(msg).info(info).loc(key).push();
                    });

                    let args: Vec<_> = parms.into_iter().zip(vec).collect();
                    // TODO: check side_effects
                    trigger.validate_macro_expansion(key, &args, data, sc, tooltipped, negated);
                }
            }
        }
        return side_effects;
    }

    // `10 < script value` is a valid trigger
    if key.is_number() {
        validate_script_value(bv, data, sc);
        return side_effects;
    }

    let part_vec = partition(key);
    sc.open_builder();
    for i in 0..part_vec.len() {
        let mut part_flags = PartFlags::empty();
        if i == 0 {
            part_flags |= PartFlags::First;
        }
        if i + 1 == part_vec.len() {
            part_flags |= PartFlags::Last;
        }
        if matches!(cmp, Comparator::Equals(Question)) {
            part_flags |= PartFlags::Question;
        }
        let part = &part_vec[i];

        match part {
            Part::TokenArgument(part, func, arg) => {
                validate_argument(part_flags, part, func, arg, data, sc);
            }
            Part::Token(part) => {
                let part_lc = Lowercase::new(part.as_str());
                // prefixed scope transition, e.g. cp:councillor_steward
                if let Some((prefix, mut arg)) = part.split_once(':') {
                    // event_id have multiple parts separated by `.`
                    let is_event_id = prefix.lowercase_is("event_id");
                    if is_event_id {
                        arg = key.split_once(':').unwrap().1;
                    }
                    if !validate_prefix(part_flags, part, &prefix, &arg, data, sc) {
                        sc.close();
                        return side_effects;
                    }
                    if is_event_id {
                        break; // force last part
                    }
                } else if part_lc == "root" {
                    sc.replace_root(part);
                } else if part_lc == "prev" {
                    if !part_flags.contains(PartFlags::First) {
                        warn_not_first(part);
                    }
                    sc.replace_prev();
                } else if part_lc == "this" {
                    sc.replace_this();
                } else if data.script_value_exists(part.as_str()) {
                    // TODO: check side_effects
                    data.script_values.validate_call(part, data, sc);
                    sc.replace(Scopes::Value, part.clone());
                } else if let Some((inscopes, outscope)) = scope_to_scope(part, sc.scopes(data)) {
                    validate_inscopes(part_flags, part, inscopes, sc, data);
                    sc.replace_link(inscopes, outscope, part.text(), part, data);
                } else if let Some((inscopes, trigger)) = scope_trigger(part, data) {
                    if !part_flags.contains(PartFlags::Last) {
                        let msg = format!("`{part}` should be the last part");
                        warn(ErrorKey::Validation).msg(msg).loc(part).push();
                        sc.close();
                        return side_effects;
                    }
                    if !part_flags.contains(PartFlags::First)
                        && trigger_comparevalue(part, data).is_none()
                    {
                        let msg = format!("`{part}` should be the only part");
                        warn(ErrorKey::Validation).msg(msg).loc(part).push();
                        sc.close();
                        return side_effects;
                    }
                    validate_inscopes(part_flags, part, inscopes, sc, data);
                    let place = sc.this_place();
                    if !matches!(cmp, Comparator::Equals(Question)) {
                        let remedy = NullRemedy::Check { key, target: key, is_trigger: true };
                        sc.warn_null_link(Some(remedy));
                    }
                    sc.close();
                    side_effects |= match_trigger_bv(
                        &trigger,
                        &part.clone(),
                        cmp,
                        bv,
                        data,
                        sc,
                        tooltipped,
                        negated,
                        max_sev,
                    );
                    if let Trigger::Variable(kind) = trigger
                        && let Some(token) = bv.get_value()
                    {
                        sc.exists_variable(&place, kind, token);
                    }
                    if part.lowercase_is("has_modifier")
                        && let Some(token) = bv.get_value()
                    {
                        sc.exists_modifier(&place, token);
                    }
                    if let Some(country) = country_needed_by(part.as_str(), bv) {
                        let remedy = NullRemedy::Check { key, target: country, is_trigger: true };
                        sc.need_country_tag(country, remedy);
                    }
                    if let Some(country) = country_implied_by_trigger(part.as_str(), bv) {
                        sc.exists_country_tag(country);
                    }
                    let implied = links_implied_by_trigger(part, bv, data);
                    if !implied.is_empty() {
                        let is_no = bv.get_value().is_some_and(|token| token.lowercase_is("no"));
                        if is_no {
                            let check = sc.take_check().negate();
                            sc.set_check(check);
                        }
                        for links in implied {
                            sc.exists_links(place.clone(), links, part);
                        }
                        if is_no {
                            let check = sc.take_check().negate();
                            sc.set_check(check);
                        }
                    }
                    if !matches!(cmp, Comparator::NotEquals) {
                        sc.exists_place(&place, key);
                    }
                    return side_effects;
                } else if scope_effect(part, data).is_some() {
                    let msg = format!("`{part}` is an effect, and can't be used in a trigger");
                    err(ErrorKey::WrongUse).msg(msg).loc(part).push();
                    sc.close();
                    return side_effects;
                } else {
                    // TODO: warn if trying to use iterator here
                    let msg = format!("unknown token `{part}`");
                    err(ErrorKey::UnknownField).msg(msg).loc(part).push();
                    sc.close();
                    return side_effects;
                }
            }
        }
    }

    side_effects |= validate_trigger_rhs(key, cmp, bv, data, sc, tooltipped, negated, max_sev);
    side_effects
}

/// Record a comparison of `key` to `token`, in case one of them is a variable and the other is a
/// flag. `var` is the variable that `key` leads to, if any, and `target` is what `token` leads to.
fn record_comparison(
    key: &Token,
    var: Option<&VarRef>,
    token: &Token,
    target: &Target,
    data: &Everything,
) {
    if let Some(var) = var {
        data.variables.record_test(var, token);
    }
    if let Some(var) = &target.source {
        data.variables.record_test(var, key);
    }
}

#[allow(clippy::too_many_arguments)] // nothing can be cut
pub fn validate_trigger_rhs(
    key: &Token,
    cmp: Comparator,
    bv: &BV,
    data: &Everything,
    sc: &mut ScopeContext,
    tooltipped: Tooltipped,
    negated: bool,
    max_sev: Severity,
) -> bool {
    let mut side_effects = false;
    let place = sc.this_place();
    if !matches!(cmp, Comparator::Equals(Question)) {
        let remedy = if matches!(cmp, Comparator::Equals(Single)) {
            NullRemedy::QuestionMark
        } else {
            NullRemedy::Check { key, target: key, is_trigger: true }
        };
        sc.warn_null_link(Some(remedy));
    }
    if !matches!(cmp, Comparator::Equals(Single | Question)) {
        // At this point we don't know whether to expect a script value or a target at the
        // right-hand side. Check for target first; a target can be a script value so that
        // encompasses both if the `bv` is not a block.
        if matches!(cmp, Comparator::NotEquals | Comparator::Equals(Double))
            && bv.get_value().is_some()
        {
            let scopes = sc.scopes(data);
            let var = sc.this_variable();
            sc.close();
            if let Some(token) = bv.expect_value() {
                let remedy = NullRemedy::Check { key, target: token, is_trigger: true };
                let target =
                    validate_used_target(token, data, sc, scopes, var.is_none(), Some(remedy));
                record_comparison(key, var.as_ref(), token, &target, data);
            }
        } else if sc.can_be(Scopes::Value, data) {
            sc.close();
            // TODO: check side_effects
            validate_script_value(bv, data, sc);
        } else {
            let msg = format!("unexpected comparator {cmp}");
            warn(ErrorKey::Validation).msg(msg).loc(key).push();
            sc.close();
        }
        if !matches!(cmp, Comparator::NotEquals) {
            sc.exists_place(&place, key);
        }
        return side_effects;
    }

    match bv {
        BV::Value(t) => {
            let scopes = sc.scopes(data);
            let var = sc.this_variable();
            sc.close();
            let remedy = NullRemedy::Check { key, target: t, is_trigger: true };
            let target = validate_used_target(t, data, sc, scopes, var.is_none(), Some(remedy));
            record_comparison(key, var.as_ref(), t, &target, data);
            // It's also true if both sides don't exist, but that is never intended
            sc.exists_place(&place, key);
            if let Some(place) = target.place {
                sc.exists_place(&place, t);
            }
        }
        BV::Block(b) => {
            validate_type_scope_block(key, b);
            sc.finalize_builder();
            let key_check = sc.take_check();
            sc.exists_place(&place, key);
            let mut vd = Validator::new(b, data);
            vd.set_max_severity(max_sev);
            side_effects |= validate_trigger_internal(
                Lowercase::empty(),
                ListType::None,
                b,
                data,
                sc,
                vd,
                tooltipped,
                negated,
            );
            sc.record_hint(b, data);
            sc.close();
            let mut check = sc.take_check().given(&key_check);
            if matches!(cmp, Comparator::Equals(Question)) {
                // It's also false if the scope in `key` does not exist
                check = check.only_if_true();
            }
            sc.set_check(check);
            // Without `?=` too, it's never true if the scope in `key` does not exist
            sc.exists_place(&place, key);
        }
    }

    side_effects
}

/// Implementation of the [`Trigger::Block`] variant and its friends. It takes a list of known
/// fields and their own `Trigger` validators, and checks that the given `block` contains only
/// fields from that list and validates them.
///
/// The field names may have a prefix to indicate how they are to be used.
/// * `?` means the field is optional
/// * `*` means the field is optional and may occur multiple times
/// * `+` means the field is required and may occur multiple times
///
/// The default is that the field is required and may occur only once.
///
/// Returns true iff the trigger had side effects (such as saving scopes).
fn match_trigger_fields(
    fields: &[(&str, Trigger)],
    block: &Block,
    data: &Everything,
    sc: &mut ScopeContext,
    tooltipped: Tooltipped,
    negated: bool,
    max_sev: Severity,
) -> bool {
    let mut side_effects = false;
    let mut vd = Validator::new(block, data);
    vd.set_max_severity(max_sev);
    for (field, _) in fields {
        if let Some(opt) = field.strip_prefix('?') {
            vd.field_any_cmp(opt);
        } else if let Some(mlt) = field.strip_prefix('*') {
            vd.multi_field_any_cmp(mlt);
        } else if let Some(mlt) = field.strip_prefix('+') {
            vd.req_field(mlt);
            vd.multi_field_any_cmp(mlt);
        } else {
            vd.req_field(field);
            vd.field_any_cmp(field);
        }
    }

    for Field(key, cmp, bv) in block.iter_fields() {
        for (field, trigger) in fields {
            let fieldname = if let Some(opt) = field.strip_prefix('?') {
                opt
            } else if let Some(mlt) = field.strip_prefix('*') {
                mlt
            } else if let Some(mlt) = field.strip_prefix('+') {
                mlt
            } else {
                field
            };
            if key.is(fieldname) {
                side_effects |= match_trigger_bv(
                    trigger, key, *cmp, bv, data, sc, tooltipped, negated, max_sev,
                );
            }
        }
    }
    sc.set_check(Check::default());
    side_effects
}

/// Takes a [`Trigger`] and a trigger field, and validates that the constraints
/// specified by the `Trigger` hold.
///
/// Returns true iff the trigger had side effects (such as saving scopes).
#[allow(clippy::too_many_arguments)]
fn match_trigger_bv(
    trigger: &Trigger,
    name: &Token,
    cmp: Comparator,
    bv: &BV,
    data: &Everything,
    sc: &mut ScopeContext,
    tooltipped: Tooltipped,
    negated: bool,
    max_sev: Severity,
) -> bool {
    let mut side_effects = false;
    // True iff the comparator must be Comparator::Equals
    let mut must_be_eq = true;
    // True iff it's probably a mistake if the comparator is Comparator::Equals
    let mut warn_if_eq = false;

    match trigger {
        Trigger::Boolean => {
            if let Some(token) = bv.expect_value() {
                validate_target(token, data, sc, Scopes::Bool);
                if name.lowercase_is("always") && (token.is("yes") || token.is("no")) {
                    sc.set_check(Check::constant(token.is("yes")));
                }
            }
        }
        Trigger::CompareValue => {
            must_be_eq = false;
            // TODO: check side_effects
            validate_script_value(bv, data, sc);
        }
        Trigger::CompareValueWarnEq => {
            must_be_eq = false;
            warn_if_eq = true;
            // TODO: check side_effects
            validate_script_value(bv, data, sc);
        }
        Trigger::SetValue => {
            // TODO: check side_effects
            validate_script_value(bv, data, sc);
        }
        Trigger::CompareDate => {
            must_be_eq = false;
            if let Some(token) = bv.expect_value()
                && Date::from_str(token.as_str()).is_err()
            {
                let msg = format!("{name} expects a date value");
                warn(ErrorKey::Validation).msg(msg).loc(token).push();
            }
        }
        Trigger::ItemOrCompareValue(i) => {
            if let Some(token) = bv.expect_value()
                && !data.refers_to_item(*i, token)
            {
                must_be_eq = false;
                validate_target(token, data, sc, Scopes::Value);
            }
        }
        Trigger::Scope(s) => {
            if let Some(token) = bv.get_value() {
                validate_target(token, data, sc, *s);
            } else if s.contains(Scopes::Value) {
                // TODO: check side_effects
                validate_script_value(bv, data, sc);
            } else {
                bv.expect_value();
            }
        }
        Trigger::ScopeOkThis(s) => {
            if let Some(token) = bv.get_value() {
                validate_target_ok_this(token, data, sc, *s);
            } else if s.contains(Scopes::Value) {
                // TODO: check side_effects
                validate_script_value(bv, data, sc);
            } else {
                bv.expect_value();
            }
        }
        Trigger::Item(i) => {
            if let Some(token) = bv.expect_value() {
                data.verify_exists_max_sev(*i, token, max_sev);
            }
        }
        Trigger::ScopeOrItem(s, i) => {
            if let Some(token) = bv.expect_value()
                && !data.refers_to_item(*i, token)
            {
                validate_target(token, data, sc, *s);
            }
        }
        Trigger::Choice(choices) => {
            if let Some(token) = bv.expect_value()
                && !choices.iter().any(|c| token.is(c))
            {
                let msg = format!("unknown value {token} for {name}");
                let info = format!("valid values are: {}", stringify_choices(choices));
                warn(ErrorKey::Validation).msg(msg).info(info).loc(token).push();
            }
        }
        Trigger::CompareChoice(choices) => {
            must_be_eq = false;
            if let Some(token) = bv.expect_value()
                && !choices.contains(&token.as_str())
            {
                let msg = format!("{name} expects one of {}", stringify_choices(choices));
                warn(ErrorKey::Validation).msg(msg).loc(token).push();
            }
        }
        Trigger::CompareChoiceOrNumber(choices) => {
            must_be_eq = false;
            if let Some(token) = bv.expect_value()
                && !token.is_number()
                && !choices.contains(&token.as_str())
            {
                validate_target(token, data, sc, Scopes::Value);
            }
        }
        Trigger::Block(fields) => {
            if let Some(block) = bv.expect_block() {
                side_effects |=
                    match_trigger_fields(fields, block, data, sc, tooltipped, negated, max_sev);
            }
        }
        Trigger::BlockOrCompareValue(fields) => match bv {
            BV::Value(t) => {
                validate_target(t, data, sc, Scopes::Value);
                must_be_eq = false;
            }
            BV::Block(b) => {
                side_effects |=
                    match_trigger_fields(fields, b, data, sc, tooltipped, negated, max_sev);
            }
        },
        Trigger::Control => {
            if let Some(block) = bv.expect_block() {
                let mut negated = negated;
                let name_lc = name.as_str().to_ascii_lowercase();
                if name_lc == "all_false"
                    || name_lc == "not"
                    || name_lc == "nand"
                    || name_lc == "nor"
                {
                    negated = !negated;
                }
                let mut tooltipped = tooltipped;
                if name_lc == "custom_description" {
                    tooltipped = Tooltipped::No;
                }
                // `any_false` is not in the list above, but it is the same as `nand`
                let flips = name_lc == "any_false"
                    || name_lc == "all_false"
                    || name_lc == "not"
                    || name_lc == "nand"
                    || name_lc == "nor";
                let mut vd = Validator::new(block, data);
                vd.set_max_severity(max_sev);
                side_effects |= validate_trigger_internal(
                    &Lowercase::from_string_unchecked(name_lc),
                    ListType::None,
                    block,
                    data,
                    sc,
                    vd,
                    tooltipped,
                    negated,
                );
                if flips {
                    let check = sc.take_check().negate();
                    sc.set_check(check);
                }
            }
        }
        Trigger::Special => {
            if name.is("exists") {
                if let Some(token) = bv.expect_value() {
                    let multipart = token.as_str().contains('.');
                    // `exists = scope:name.something` is also false if `scope:name` is not set
                    let first =
                        token.split_once('.').map_or_else(|| token.clone(), |(first, _)| first);
                    let is_named = match first.split_once(':') {
                        Some((prefix, name)) if prefix.lowercase_is("scope") => {
                            sc.exists_scope(name.text(), &first);
                            if !multipart {
                                sc.false_if_no_scope(&name);
                            }
                            true
                        }
                        Some((prefix, name)) if prefix.lowercase_is("local_var") => {
                            sc.exists_local(name.text(), &first);
                            if !multipart {
                                sc.false_if_no_local(&name);
                            }
                            true
                        }
                        _ => false,
                    };
                    if token.is("yes") || token.is("no") {
                        let msg = "`exists = yes/no` does not work";
                        let info = if token.is("yes") {
                            "try `exists = this`"
                        } else {
                            "try `NOT = { exists = this }`"
                        };
                        warn(ErrorKey::Scopes).msg(msg).info(info).loc(token).push();
                    } else if is_named && !multipart {
                        // This only checks whether the named scope or local variable is set
                    } else if (token.starts_with("global_var:") || token.starts_with("var:"))
                        && !multipart
                    {
                        // exists = var:name checks if the variable was set. It should still be
                        // set somewhere, or else the check is pointless.
                        if let Some((prefix, name)) = token.split_once(':') {
                            let kind = if prefix.is("global_var") {
                                VarKind::GlobalVariable
                            } else {
                                VarKind::Variable
                            };
                            data.verify_variable_read(kind, &name, sc.variable_owner(data));
                            sc.exists_place(&sc.variable_place(kind, name.as_str()), token);
                        }
                    } else if token.starts_with("flag:") {
                        // exists = flag:$REASON$ is used in vanilla just to shut up their error.log,
                        // so accept it silently even though it's a no-op.
                    } else {
                        let outscopes = Scopes::all_but_none();
                        let target = validate_target_internal(token, data, sc, outscopes, true);
                        if let Some(place) = target.place {
                            sc.exists_place(&place, token);
                        }

                        if tooltipped.is_tooltipped()
                            && let Some(firstpart) = token.as_str().strip_suffix(".holder")
                        {
                            let msg = format!(
                                "could rewrite this as `{firstpart} = {{ is_title_created = yes }}`"
                            );
                            let info = "it gives a nicer tooltip";
                            tips(ErrorKey::Tooltip).msg(msg).info(info).loc(name).push();
                        }
                    }
                }
            } else if name.is("has_local_variable") {
                if let Some(token) = bv.expect_value() {
                    sc.exists_local(token.text(), token);
                    sc.false_if_no_local(token);
                }
            } else if name.is("has_local_variable_list") {
                if let Some(token) = bv.expect_value() {
                    sc.exists_local_list(token);
                }
            } else if name.is("is_target_in_local_variable_list") {
                if let Some(block) = bv.expect_block() {
                    let mut vd = Validator::new(block, data);
                    vd.set_max_severity(max_sev);
                    vd.req_field("name");
                    vd.req_field("target");
                    let name = vd.field_value("name").cloned();
                    for value in vd.multi_field_value("target") {
                        let target_scopes = name.as_ref().map_or(Scopes::all_but_none(), |name| {
                            sc.local_list_scopes(name.as_str(), data)
                        });
                        let outscopes =
                            validate_target_ok_this_weak(value, data, sc, target_scopes);
                        if let Some(ref name) = name {
                            sc.define_or_expect_local_list(name, outscopes, data);
                        }
                    }
                }
            } else if name.is("is_target_in_global_variable_list") {
                if let Some(block) = bv.expect_block() {
                    let mut vd = Validator::new(block, data);
                    vd.set_max_severity(max_sev);
                    vd.req_field("name");
                    vd.req_field("target");
                    let name = vd.field_value("name").cloned();
                    if let Some(name) = &name {
                        data.verify_variable_exists(VarKind::GlobalList, name);
                    }
                    let var = name
                        .as_ref()
                        .map(|n| VarRef::global(VarKind::GlobalList, n.text().clone()));
                    for value in vd.multi_field_value("target") {
                        let target_scopes = var
                            .as_ref()
                            .map_or(Scopes::all_but_none(), |var| data.variables.scopes(var));
                        let outscopes =
                            validate_target_ok_this_weak(value, data, sc, target_scopes);
                        if let (Some(var), Some(name)) = (&var, &name) {
                            data.variables.expect(var, name, outscopes);
                            data.variables.record_test(var, value);
                        }
                    }
                }
            } else if name.is("is_target_in_variable_list") {
                if let Some(block) = bv.expect_block() {
                    let mut vd = Validator::new(block, data);
                    vd.set_max_severity(max_sev);
                    vd.req_field("name");
                    vd.req_field("target");
                    let name = vd.field_value("name").cloned();
                    if let Some(name) = &name {
                        data.verify_variable_read(VarKind::List, name, sc.variable_owner(data));
                    }
                    let var = name.as_ref().map(|n| sc.variable_ref(VarKind::List, n, data));
                    for value in vd.multi_field_value("target") {
                        let target_scopes = var
                            .as_ref()
                            .map_or(Scopes::all_but_none(), |var| data.variables.scopes(var));
                        let outscopes =
                            validate_target_ok_this_weak(value, data, sc, target_scopes);
                        if let (Some(var), Some(name)) = (&var, &name) {
                            data.variables.expect(var, name, outscopes);
                            data.variables.record_test(var, value);
                        }
                    }
                }
            } else if name.is("local_variable_list_size") {
                if let Some(block) = bv.expect_block() {
                    let mut vd = Validator::new(block, data);
                    vd.set_max_severity(max_sev);
                    vd.req_field("name");
                    vd.req_field("value");
                    if let Some(name) = vd.field_value("name") {
                        sc.define_or_expect_local_list(name, Scopes::all_but_none(), data);
                    }
                    vd.multi_field_validated_any_cmp("value", |bv, data| {
                        validate_script_value(bv, data, sc);
                    });
                }
            } else if name.is("custom_tooltip") {
                match bv {
                    BV::Value(t) => data.verify_exists_max_sev(Item::Localization, t, max_sev),
                    BV::Block(b) => {
                        let mut vd = Validator::new(b, data);
                        vd.set_max_severity(max_sev);
                        side_effects |= validate_trigger_internal(
                            &Lowercase::new(name.as_str()),
                            ListType::None,
                            b,
                            data,
                            sc,
                            vd,
                            Tooltipped::No,
                            negated,
                        );
                    }
                }
            } else if name.is("has_gene") {
                if let Some(block) = bv.expect_block() {
                    let mut vd = Validator::new(block, data);
                    vd.set_max_severity(max_sev);
                    vd.field_item("category", Item::GeneCategory);
                    if let Some(category) = block.get_field_value("category")
                        && let Some(template) = vd.field_value("template")
                    {
                        Gene::verify_has_template(category.as_str(), template, data);
                    }
                }
            } else if name.is("save_temporary_opinion_value_as") {
                if let Some(block) = bv.expect_block() {
                    let mut vd = Validator::new(block, data);
                    vd.set_max_severity(max_sev);
                    vd.req_field("name");
                    vd.req_field("target");
                    vd.field_target("target", sc, Scopes::Character);
                    if let Some(name) = vd.field_value("name") {
                        sc.define_name_token(name.text(), Scopes::Value, name, Temporary::Yes);
                        side_effects = true;
                    }
                }
            } else if name.is("save_temporary_scope_value_as") {
                if let Some(block) = bv.expect_block() {
                    let mut vd = Validator::new(block, data);
                    vd.set_max_severity(max_sev);
                    vd.req_field("name");
                    vd.req_field("value");
                    vd.field_validated("value", |bv, data| match bv {
                        BV::Value(token) => {
                            validate_target(token, data, sc, Scopes::primitive());
                        }
                        BV::Block(_) => validate_script_value(bv, data, sc),
                    });
                    // TODO: figure out the scope type of `value` and use that
                    if let Some(name) = vd.field_value("name") {
                        sc.define_name_token(
                            name.text(),
                            Scopes::primitive(),
                            name,
                            Temporary::Yes,
                        );
                        side_effects = true;
                    }
                }
            } else if name.is("save_temporary_scope_as") {
                if let Some(name) = bv.expect_value() {
                    sc.save_current_scope(name, Temporary::Yes);
                    side_effects = true;
                }
            } else if name.is("weighted_calc_true_if") {
                if let Some(block) = bv.expect_block() {
                    let mut vd = Validator::new(block, data);
                    vd.set_max_severity(max_sev);
                    if let Some(bv) = vd.field_any_cmp("amount")
                        && let Some(token) = bv.expect_value()
                    {
                        token.expect_number();
                    }
                    for (_, block) in vd.integer_blocks() {
                        let vd = Validator::new(block, data);
                        side_effects |= validate_trigger_internal(
                            &Lowercase::new_unchecked("weighted_calc_true_if"),
                            ListType::None,
                            block,
                            data,
                            sc,
                            vd,
                            tooltipped,
                            false,
                        );
                        if block.num_items() > 1 {
                            let msg = "`weighted_calc_true_if` accepts only one trigger per weight (confirmed for 1.16)";
                            let info = "and no scripted triggers";
                            err(ErrorKey::Bugs).msg(msg).info(info).loc(block).push();
                        }
                    }
                }
            } else if name.is("switch") {
                if let Some(block) = bv.expect_block() {
                    let mut vd = Validator::new(block, data);
                    vd.set_max_severity(max_sev);
                    vd.req_field("trigger");
                    if let Some(target) = vd.field_value("trigger") {
                        let target = target.clone();
                        let mut count = 0;
                        vd.set_allow_questionmark_equals(true);
                        let mut has_fallback = false;
                        sc.start_branches();
                        vd.unknown_block_fields(|key, block| {
                            if count > 0 {
                                sc.next_branch();
                            }
                            count += 1;
                            if key.is("fallback") {
                                has_fallback = true;
                            } else {
                                let synthetic_bv = BV::Value(key.clone());
                                validate_trigger_key_bv(
                                    &target,
                                    Comparator::Equals(Single),
                                    &synthetic_bv,
                                    data,
                                    sc,
                                    tooltipped,
                                    negated,
                                    max_sev,
                                );
                                sc.assume_check();
                            }
                            sc.branch_condition_done(true);
                            side_effects |= validate_trigger(block, data, sc, tooltipped);
                        });
                        sc.finish_branches(has_fallback, data);
                        if count == 0 {
                            let msg = "switch with no branches";
                            err(ErrorKey::Logic).msg(msg).loc(name).push();
                        }
                    }
                }
            } else if name.is("add_to_temporary_list") {
                if let Some(value) = bv.expect_value() {
                    sc.define_or_expect_list_this(value, data, Temporary::Yes);
                    side_effects = true;
                }
            } else if name.is("is_in_list") {
                if let Some(value) = bv.expect_value() {
                    sc.expect_list(value, data);
                }
            } else if name.is("is_researching_technology") {
                if let Some(value) = bv.expect_value()
                    && !value.is("any")
                {
                    data.verify_exists(Item::Technology, value);
                }
            } else if name.is("is_in_regional_exile_pool") {
                match bv {
                    BV::Value(value) => {
                        if !value.is("yes") && !value.is("no") {
                            let msg = "expected yes or no";
                            err(ErrorKey::Validation).msg(msg).loc(value).push();
                        }
                    }
                    BV::Block(block) => {
                        let mut vd = Validator::new(block, data);
                        vd.req_field("exile_pool");
                        vd.field_item("exile_pool", Item::RegionalExilePool);
                        vd.field_bool("value");
                    }
                }
            } else if name.is("has_tags")
                && let Some(block) = bv.expect_block()
            {
                let mut vd = Validator::new(block, data);
                for tag in vd.values() {
                    validate_identifier(tag, "tag", Severity::Error);
                }
            }
            // TODO: time_of_year
        }
        Trigger::Identifier(kind) => {
            if let Some(token) = bv.expect_value() {
                validate_identifier(token, kind, Severity::Error);
            }
        }
        Trigger::Variable(kind) => {
            if let Some(token) = bv.expect_value() {
                validate_identifier(token, &kind.to_string(), Severity::Error);
                data.verify_variable_read(*kind, token, sc.variable_owner(data));
            }
        }
        Trigger::Removed(version, info) => {
            let msg = format!("`{name}` was removed in {version}");
            let fix = rename(RENAMED_TRIGGERS, name);
            err(ErrorKey::Removed).msg(msg).info(*info).loc(name).opt_fix(fix).push();
        }
        Trigger::UncheckedValue => {
            bv.expect_value();
            side_effects = true; // have to assume it's possible
        }
        Trigger::UncheckedTodo => {
            side_effects = true; // have to assume it's possible
        }
    }

    if matches!(cmp, Comparator::Equals(_)) {
        if warn_if_eq {
            let msg = format!(
                "`{name} {cmp}` means exactly equal to that amount, which is usually not what you want"
            );
            warn(ErrorKey::Logic).msg(msg).loc(name).push();
        }
    } else if must_be_eq {
        let msg = format!("unexpected comparator {cmp}");
        warn(ErrorKey::Validation).msg(msg).loc(name).push();
    }
    side_effects
}

/// Validate that `token` is valid as the right-hand side of a field.
///
/// `outscopes` is the set of scope types that this target is allowed to produce.
/// * Example: in `has_law = law_type:law_monarchy`, the target is `law_type:law_monarchy` and it
///   should produce a [`Scopes::LawType`] scope in order to be valid for `has_law`.
///
/// Returns the best guess about the scope type that this target resolves to.
pub fn validate_target_ok_this(
    token: &Token,
    data: &Everything,
    sc: &mut ScopeContext,
    outscopes: Scopes,
) -> Scopes {
    validate_target_internal(token, data, sc, outscopes, true).scopes
}

/// Like [`validate_target_ok_this`], but never narrows the target's source to `outscopes`.
///
/// Use it when `outscopes` is itself only a deduction, such as the scope types of a variable.
/// Variable scope types are deduced from all of the script, so narrowing from them would spread
/// wrong deductions.
pub fn validate_target_ok_this_weak(
    token: &Token,
    data: &Everything,
    sc: &mut ScopeContext,
    outscopes: Scopes,
) -> Scopes {
    validate_target_internal(token, data, sc, outscopes, false).scopes
}

/// Like [`validate_target_ok_this_weak`], but if the target resolves to the value of a variable or
/// to an entry in a variable list, then also return which one.
pub fn validate_target_source(
    token: &Token,
    data: &Everything,
    sc: &mut ScopeContext,
    outscopes: Scopes,
) -> (Scopes, Option<VarRef>) {
    let target = validate_target_internal(token, data, sc, outscopes, false);
    (target.scopes, target.source)
}

/// Like [`validate_target_source`], for a target that is stored in a variable, list or map. Warn if
/// it may not exist. `key` is the effect that stores it.
pub fn validate_stored_target(
    key: &Token,
    token: &Token,
    data: &Everything,
    sc: &mut ScopeContext,
    outscopes: Scopes,
) -> (Scopes, Option<VarRef>) {
    let target = validate_target_internal(token, data, sc, outscopes, false);
    if !token.is_number() {
        sc.warn_null_store(NullRemedy::Check { key, target: token, is_trigger: false });
    }
    if let Some(place) = &target.place {
        sc.warn_dead_store(place, token);
    }
    (target.scopes, target.source)
}

/// What a target resolves to.
struct Target {
    scopes: Scopes,
    /// The variable or variable list that it comes from, if any
    source: Option<VarRef>,
    /// The object that it refers to, unless the target is a number or has an error
    place: Option<Place>,
}

impl Target {
    fn new(scopes: Scopes) -> Self {
        Self { scopes, source: None, place: None }
    }
}

/// Like [`validate_target_ok_this`], for a value that is used in a calculation.
pub fn validate_value_target(token: &Token, data: &Everything, sc: &mut ScopeContext) -> Scopes {
    validate_used_target(token, data, sc, Scopes::Value | Scopes::Bool, true, None).scopes
}
/// Like [`validate_target_internal`], for a target that the game logs an error about if it does not
/// exist.
fn validate_used_target(
    token: &Token,
    data: &Everything,
    sc: &mut ScopeContext,
    outscopes: Scopes,
    narrow: bool,
    remedy: Option<NullRemedy>,
) -> Target {
    let target = validate_target_internal(token, data, sc, outscopes, narrow);
    if !token.is_number() {
        sc.warn_null_target(remedy);
    }
    target
}
/// Like [`validate_target_ok_this`], but `narrow` says whether the target's source (a named
/// scope, `root`, etc.) may be narrowed to `outscopes`. Pass false when `outscopes` is itself a
/// weak deduction, such as the scope types of a variable on the other side of a comparison.
fn validate_target_internal(
    token: &Token,
    data: &Everything,
    sc: &mut ScopeContext,
    outscopes: Scopes,
    narrow: bool,
) -> Target {
    if token.is_number() {
        if !outscopes.intersects(Scopes::Value | Scopes::None) {
            let msg = format!("expected {outscopes}");
            warn(ErrorKey::Scopes).msg(msg).loc(token).push();
        }
        return Target::new(Scopes::Value);
    }
    let part_vec = partition(token);
    sc.open_builder();
    for i in 0..part_vec.len() {
        let mut part_flags = PartFlags::empty();
        if i == 0 {
            part_flags |= PartFlags::First;
        }
        if i + 1 == part_vec.len() {
            part_flags |= PartFlags::Last;
        }
        let part = &part_vec[i];

        match part {
            Part::TokenArgument(part, func, arg) => {
                validate_argument(part_flags, part, func, arg, data, sc);
            }
            Part::Token(part) => {
                let part_lc = Lowercase::new(part.as_str());
                // prefixed scope transition, e.g. cp:councillor_steward
                if let Some((prefix, mut arg)) = part.split_once(':') {
                    // event_id have multiple parts separated by `.`
                    let is_event_id = prefix.lowercase_is("event_id");
                    if is_event_id {
                        arg = token.split_once(':').unwrap().1;
                    }
                    if !validate_prefix(part_flags, part, &prefix, &arg, data, sc) {
                        sc.close();
                        return Target::new(Scopes::all());
                    }
                    if is_event_id {
                        break; // force last part
                    }
                } else if part_lc == "root" {
                    sc.replace_root(part);
                } else if part_lc == "prev" {
                    if !part_flags.contains(PartFlags::First) {
                        warn_not_first(part);
                    }
                    sc.replace_prev();
                } else if part_lc == "this" {
                    sc.replace_this();
                } else if data.script_value_exists(part.as_str()) {
                    // TODO: check side_effects
                    data.script_values.validate_call(part, data, sc);
                    sc.replace(Scopes::Value, part.clone());
                } else if let Some((inscopes, outscope)) = scope_to_scope(part, sc.scopes(data)) {
                    validate_inscopes(part_flags, part, inscopes, sc, data);
                    sc.replace_link(inscopes, outscope, part.text(), part, data);
                } else if let Some(inscopes) = trigger_comparevalue(part, data) {
                    if !part_flags.contains(PartFlags::Last) {
                        let msg = format!("`{part}` should be the last part");
                        warn(ErrorKey::Validation).msg(msg).loc(part).push();
                        sc.close();
                        return Target::new(Scopes::all());
                    }
                    validate_inscopes(part_flags, part, inscopes, sc, data);
                    sc.replace(Scopes::Value, part.clone());
                } else {
                    // See if the user forgot a prefix like `faith:` or `culture:`
                    let mut opt_info = None;
                    if part_flags.contains(PartFlags::First | PartFlags::Last)
                        && let Some(prefix) = needs_prefix(part.as_str(), data, outscopes)
                    {
                        opt_info = Some(format!("did you mean `{prefix}:{part}` ?"));
                    }

                    // TODO: warn if trying to use iterator here
                    let msg = format!("unknown token `{part}`");
                    err(ErrorKey::UnknownField).msg(msg).opt_info(opt_info).loc(part).push();
                    sc.close();
                    return Target::new(Scopes::all());
                }
            }
        }
    }
    let (final_scopes, because) = sc.scopes_reason(data);
    if !outscopes.intersects(final_scopes | Scopes::None) {
        let part = &part_vec[part_vec.len() - 1];
        let msg = format!("`{part}` produces {final_scopes} but expected {outscopes}");
        // Must not be at the same location to avoid spurious error messages
        let opt_loc = (part.loc() != because.token().loc).then(|| because.token());
        let msg2 = format!("scope was {}", because.msg());
        warn(ErrorKey::Scopes).msg(msg).loc(part).opt_loc_msg(opt_loc, msg2).push();
    } else if narrow
        && !outscopes.contains(final_scopes)
        && (outscopes | Scopes::None) != Scopes::all()
        && !sc.is_this_from_variable()
    {
        // Narrow the target's source, e.g. a named scope or `root`, to what is expected here.
        // Skip it when only `none` is excluded, as with `exists = root`: that tests whether the
        // target is set, so it's no evidence that it always is.
        sc.expect(outscopes, &Reason::Token(token.clone()), data);
    }
    let source = sc.this_variable();
    let place = Some(sc.this_place());
    sc.close();
    Target { scopes: final_scopes, source, place }
}

/// Just like [`validate_target_ok_this`], but warns if the target is a literal `this` because that
/// is usually a mistake.
pub fn validate_target(
    token: &Token,
    data: &Everything,
    sc: &mut ScopeContext,
    outscopes: Scopes,
) -> Scopes {
    validate_target_place(token, data, sc, outscopes).0
}

/// Like [`validate_target`], but also returns which object the target refers to, if that is known.
pub fn validate_target_place(
    token: &Token,
    data: &Everything,
    sc: &mut ScopeContext,
    outscopes: Scopes,
) -> (Scopes, Option<Place>) {
    if token.is("this") {
        let msg = "target `this` makes no sense here";
        warn(ErrorKey::UseOfThis).msg(msg).loc(token).push();
    }
    let target = validate_target_internal(token, data, sc, outscopes, true);
    (target.scopes, target.place)
}

/// A part in a token chain
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// A simple token
    Token(Token),
    /// Whole part, function and argument tokens
    TokenArgument(Token, Token, Token),
}

impl std::fmt::Display for Part {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Part::Token(token) => token.fmt(f),
            Part::TokenArgument(part, _, _) => part.fmt(f),
        }
    }
}

impl Part {
    fn loc(&self) -> Loc {
        match self {
            Part::Token(t) | Part::TokenArgument(t, _, _) => t.loc,
        }
    }
}

/// This function partitions the input token into parts separated by `.`. Each part may contain either a token
/// or a token-argument pair when using the `()`-syntax, e.g. `"prowess_diff(liege)"`. It does not validate the tokens
/// or arguments, but simply parses and detects any syntactical errors.
pub fn partition(token: &Token) -> Vec<Part> {
    let mut parts = Vec::new();

    let mut has_part_argument = false;
    let mut has_part_argument_erred = false;
    let mut paren_depth = 0;
    let (mut part_idx, mut part_col) = (0, 0);
    let (mut first_paren_idx, mut first_paren_col) = (0, 0);
    let (mut second_paren_idx, mut second_paren_col) = (0, 0);

    for (col, (idx, ch)) in token.as_str().char_indices().enumerate() {
        let col = u32::try_from(col).expect("internal error: 2^32 columns");
        match ch {
            '.' => {
                if paren_depth == 0 {
                    if part_idx == idx {
                        // Empty part; err but skip it since it's likely a typo
                        let mut loc = token.loc;
                        loc.column += col;
                        err(ErrorKey::Validation).msg("empty part").loc(loc).push();
                    } else if !has_part_argument {
                        // The just completed part has no argument
                        let mut part_loc = token.loc;
                        part_loc.column += part_col;
                        let part_token = token.subtoken(part_idx..idx, part_loc);
                        parts.push(Part::Token(part_token));
                    }
                    has_part_argument = false;
                    has_part_argument_erred = false;
                    part_col = col + 1;
                    part_idx = idx + 1;
                }
            }
            '(' => {
                if paren_depth == 0 {
                    first_paren_col = col;
                    first_paren_idx = idx;
                } else if paren_depth == 1 {
                    second_paren_col = col;
                    second_paren_idx = idx;
                }

                paren_depth += 1;
            }
            ')' => {
                if paren_depth == 0 {
                    // Missing opening parenthesis `(`
                    let mut loc = token.loc;
                    loc.column += col;
                    err(ErrorKey::Validation)
                        .msg("closing without opening parenthesis `(`")
                        .loc(loc)
                        .push();
                } else if paren_depth == 1 {
                    // Argument between parentheses
                    let mut func_loc = token.loc;
                    func_loc.column += part_col;
                    let func_token = token.subtoken(part_idx..first_paren_idx, func_loc);

                    let mut arg_loc = token.loc;
                    arg_loc.column += first_paren_col + 1;
                    let arg_token = token.subtoken_stripped(first_paren_idx + 1..idx, arg_loc);

                    parts.push(Part::TokenArgument(token.clone(), func_token, arg_token));
                    has_part_argument = true;
                    paren_depth -= 1;
                } else if paren_depth == 2 {
                    // Cannot have nested parentheses
                    let mut loc = token.loc;
                    loc.column += second_paren_col;
                    let nested_paren_token = token.subtoken(second_paren_idx..=idx, loc);
                    err(ErrorKey::Validation)
                        .msg("cannot have nested parentheses")
                        .loc(nested_paren_token)
                        .push();
                    paren_depth -= 1;
                }
            }
            _ => {
                // an argument can only be the last part or followed by dot `.` AND hasn't erred from it yet
                if has_part_argument && !has_part_argument_erred {
                    let mut loc = token.loc;
                    loc.column += col;
                    err(ErrorKey::Validation)
                        .msg("argument can only be the last part or followed by dot `.`")
                        .loc(loc)
                        .push();
                    has_part_argument_erred = true;
                }
            }
        }
    }

    if paren_depth > 0 {
        // Missing closing parenthesis `)`
        let mut loc = token.loc;
        loc.column += first_paren_col;
        let broken_token = token.subtoken(first_paren_idx.., loc);
        err(ErrorKey::Validation)
            .msg("opening without closing parenthesis `)`")
            .loc(broken_token)
            .push();
    }

    if part_idx == token.as_str().len() {
        // Trailing `.`
        let mut loc = token.loc;
        loc.column += part_col;
        err(ErrorKey::Validation).msg("trailing dot `.`").loc(loc).push();
    } else if !has_part_argument {
        // final part (without argument)
        let mut part_loc = token.loc;
        part_loc.column += part_col;
        // SAFETY: part_idx < token.as_str.len()
        let part_token = token.subtoken(part_idx.., part_loc);
        parts.push(Part::Token(part_token));
    }
    parts
}

bitflags! {
    // Attributes can be applied to flags types
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct PartFlags: u8 {
        const First = 0b_0000_0001;
        const Last = 0b_0000_0010;
        const Question = 0b_0000_0100;
        const Argument = 0b_0000_1000;
    }
}

#[inline]
pub fn warn_not_first(name: &Token) {
    let msg = format!("`{name}:` makes no sense except as first part");
    warn(ErrorKey::Validation).msg(msg).loc(name).push();
}

pub fn validate_inscopes(
    part_flags: PartFlags,
    name: &Token,
    inscopes: Scopes,
    sc: &mut ScopeContext,
    data: &Everything,
) {
    // If the part does not use its inscope then any parts that come before it are useless
    // and probably indicate a mistake is being made.
    if inscopes == Scopes::None && !part_flags.contains(PartFlags::First) {
        if part_flags.contains(PartFlags::Argument) {
            let msg = format!("`{name}()` makes no sense except as first part");
            warn(ErrorKey::Validation).msg(msg).loc(name).push();
        } else {
            warn_not_first(name);
        }
    }
    sc.expect(inscopes, &Reason::Token(name.clone()), data);
}

fn validate_argument_internal(
    arg: &Token,
    validation: ArgumentValue,
    data: &Everything,
    sc: &mut ScopeContext,
) {
    match validation {
        ArgumentValue::Item(item) => data.verify_exists(item, arg),
        ArgumentValue::Scope(scope) => {
            let stash = sc.stash_builder();
            validate_target_ok_this(arg, data, sc, scope);
            sc.unstash_builder(stash);
        }
        ArgumentValue::ScopeOrItem(scope, item) => {
            if !data.refers_to_item(item, arg) {
                let stash = sc.stash_builder();
                validate_target_ok_this(arg, data, sc, scope);
                sc.unstash_builder(stash);
            }
        }
        ArgumentValue::Multiple(specs) => {
            let args = arg.split('|');
            // TODO: if the arguments are all mandatory, also check for not enough arguments
            if args.len() > specs.len() {
                let msg = format!("too many arguments; expected {}", specs.len());
                warn(ErrorKey::Validation).msg(msg).loc(&args[specs.len()]).push();
            } else if args.len() < specs.len() {
                let msg = format!("too few arguments; expected {}", specs.len());
                warn(ErrorKey::Validation).msg(msg).loc(arg).push();
            }
            for (arg, spec) in args.into_iter().zip(specs) {
                validate_argument_internal(&arg, *spec, data, sc);
            }
        }
        ArgumentValue::Modif => {
            // TODO: deduce the ModifKinds from the `this` scope
            verify_modif_exists(
                arg,
                data,
                crate::vic3::modif::ModifKinds::all(),
                Severity::Warning,
            );
        }
        ArgumentValue::Identifier(kind) => {
            validate_identifier(arg, kind, Severity::Error);
        }
        ArgumentValue::UncheckedValue => (),
    }
}

/// Validate for scope and not trigger arguments
pub fn validate_argument_scope(
    part_flags: PartFlags,
    (inscopes, outscopes, validation): (Scopes, Scopes, ArgumentValue),
    part: &Token,
    func: &Token,
    arg: &Token,
    data: &Everything,
    sc: &mut ScopeContext,
) {
    validate_inscopes(part_flags, func, inscopes, sc, data);
    validate_argument_internal(arg, validation, data, sc);

    if func.lowercase_is("scope") {
        if part_flags.contains(PartFlags::Question) {
            sc.exists_scope(arg.text(), part);
        }
        sc.replace_named_scope(arg.text(), part);
    } else if func.lowercase_is("local_var") {
        if part_flags.contains(PartFlags::Question) {
            sc.exists_local(arg.text(), part);
        }
        sc.replace_local_variable(arg.text(), part);
    } else if func.lowercase_is("global_var") {
        data.verify_variable_exists(VarKind::GlobalVariable, arg);
        sc.replace_variable(VarRef::global(VarKind::GlobalVariable, arg.text().clone()), part);
    } else if func.lowercase_is("var") {
        let var = sc.variable_ref(VarKind::Variable, arg, data);
        data.verify_variable_read(VarKind::Variable, arg, var.owner);
        sc.replace_variable(var, part);
    } else if matches!(validation, ArgumentValue::Item(_)) {
        sc.replace_link(inscopes, outscopes, &format!("{func}:{arg}").into(), part, data);
    } else {
        sc.replace(outscopes, part.clone());
    }
}

/// Validate that the argument passed through is valid, either being of a complex trigger compare value,
/// or a scope prefix.
#[allow(unreachable_code, unused_variables)]
pub fn validate_argument(
    mut part_flags: PartFlags,
    part: &Token,
    func: &Token,
    arg: &Token,
    data: &Everything,
    sc: &mut ScopeContext,
) {
    part_flags |= PartFlags::Argument;

    let scope_trigger_complex: fn(&str) -> Option<(Scopes, ArgumentValue, Scopes)> =
        crate::vic3::tables::triggers::scope_trigger_complex;

    let func_lc = func.as_str().to_ascii_lowercase();
    if let Some((inscopes, validation, outscopes)) = scope_trigger_complex(&func_lc) {
        sc.expect(inscopes, &Reason::Token(func.clone()), data);
        validate_argument_internal(arg, validation, data, sc);
        sc.replace(outscopes, func.clone());
    } else if let Some(entry) = scope_prefix(func) {
        validate_argument_scope(part_flags, entry, part, func, arg, data, sc);
    } else {
        let msg = format!("unknown token `{func}`");
        err(ErrorKey::Validation).msg(msg).loc(func).push();
    }
}

/// Validate a `prefix:value` construct in a trigger.
///
/// Very similar to `validate_argument` because the notations are almost interchangeable in script.
#[allow(unreachable_code, unused_variables)]
pub fn validate_prefix(
    part_flags: PartFlags,
    part: &Token,
    prefix: &Token,
    arg: &Token,
    data: &Everything,
    sc: &mut ScopeContext,
) -> bool {
    fn scope_trigger_complex(prefix: &str) -> Option<(Scopes, ArgumentValue, Scopes)> {
        crate::vic3::tables::triggers::scope_trigger_complex(prefix)
    }

    let prefix_lc = prefix.as_str().to_ascii_lowercase();
    if let Some((inscopes, validation, outscopes)) = scope_trigger_complex(&prefix_lc) {
        sc.expect(inscopes, &Reason::Token(prefix.clone()), data);
        validate_argument_internal(arg, validation, data, sc);
        sc.replace(outscopes, prefix.clone());
        true
    } else if let Some(entry) = scope_prefix(prefix) {
        validate_argument_scope(part_flags, entry, part, prefix, arg, data, sc);
        true
    } else {
        let msg = format!("unknown prefix `{prefix:}`");
        err(ErrorKey::Validation).msg(msg).loc(prefix).push();
        false
    }
}

/// A description of the constraints on the right-hand side of a given trigger.
/// In other words, how it can be used.
///
/// It is used recursively in variants like [`Trigger::Block`], where each of the sub fields have
/// their own `Trigger`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Trigger {
    /// trigger = no or trigger = yes
    Boolean,
    /// can be a script value
    CompareValue,
    /// can be a script value; warn if =
    CompareValueWarnEq,
    /// can be a script value; no < or >
    SetValue,
    /// value must be a valid date
    CompareDate,
    /// trigger is either = item or compared to another trigger
    ItemOrCompareValue(Item),
    /// trigger is compared to a scope object
    Scope(Scopes),
    /// trigger is compared to a scope object which may be `this`
    ScopeOkThis(Scopes),
    /// value is chosen from an item type
    Item(Item),
    ScopeOrItem(Scopes, Item),
    /// value is chosen from a list given here
    Choice(&'static [&'static str]),
    /// value is from a list given here that can be compared
    CompareChoice(&'static [&'static str]),
    /// like `CompareChoice` but value can also be just a number
    CompareChoiceOrNumber(&'static [&'static str]),
    /// For Block, if a field name in the array starts with ? it means that field is optional
    /// trigger takes a block with these fields
    Block(&'static [(&'static str, Trigger)]),
    /// can be part of a scope chain but also a standalone trigger
    BlockOrCompareValue(&'static [(&'static str, Trigger)]),
    /// trigger takes a single word
    Identifier(&'static str),
    /// trigger takes the name of a variable, list or map that should be set somewhere
    Variable(VarKind),

    /// the game version that removed the trigger, and an explanation that can be empty
    Removed(&'static str, &'static str),

    /// this key opens another trigger block
    Control,
    /// this has specific code for validation
    Special,

    UncheckedValue,
    UncheckedTodo,
}

/// This function checks if the trigger is one that can be used at the end of a scope chain on the
/// right-hand side of a comparator.
pub fn trigger_comparevalue(name: &Token, data: &Everything) -> Option<Scopes> {
    match scope_trigger(name, data) {
        Some((
            s,
            Trigger::CompareValue
            | Trigger::CompareValueWarnEq
            | Trigger::CompareDate
            | Trigger::BlockOrCompareValue(_)
            | Trigger::ItemOrCompareValue(_)
            | Trigger::CompareChoice(_)
            | Trigger::CompareChoiceOrNumber(_),
        )) => Some(s),
        _ => std::option::Option::None,
    }
}
