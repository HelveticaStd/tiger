//! Validate effects, which are parts of the script that change the game state.

use crate::block::{BV, Block, Comparator, Eq::*};
use crate::context::{IfElseBranches, NullRemedy, Reason, ScopeContext};
use crate::data::effect_localization::validate_effect_localization;
use crate::desc::validate_desc;
use crate::everything::Everything;
use crate::index::BlockKind;
use crate::item::Item;
use crate::lowercase::Lowercase;
use crate::place::Place;
use crate::report::{ErrorKey, Severity, err, fatal, tips, warn};
use crate::scopes::{Scopes, scope_iterator};
use crate::script_value::validate_script_value;
use crate::special_tokens::SpecialTokens;
use crate::token::Token;
use crate::tooltipped::Tooltipped;
use crate::trigger::scope_trigger;
use crate::trigger::{validate_target, validate_target_place, validate_trigger};
use crate::validate::validate_scripted_modifier_call;
use crate::validate::{
    ListType, precheck_iterator_fields, validate_identifier, validate_ifelse_sequence,
    validate_inside_iterator, validate_iterator_fields, validate_scope_chain,
    validate_type_scope_block,
};
use crate::validator::{Validator, ValueValidator};
use crate::variables::VarKind;
use crate::vic3::tables::footprints::{Change, changes_by_effect};
use crate::vic3::tables::nullability::{country_needed_by, is_cleanup_effect, is_country_tag};
use crate::vic3::tables::renames::{RENAMED_EFFECTS, rename};

/// Look up an effect name token in the effects table.
/// `name` is the token. `data` is used in special cases to verify the name dynamically.
pub fn scope_effect(name: &Token, data: &Everything) -> Option<(Scopes, Effect)> {
    let scope_effect = crate::vic3::tables::effects::scope_effect;
    scope_effect(name, data)
}

/// The standard interface to effect validation. Validates an effect in the given [`ScopeContext`].
///
/// `tooltipped` determines what warnings are emitted related to tooltippability of the effects
/// inside the block.
pub fn validate_effect(
    block: &Block,
    data: &Everything,
    sc: &mut ScopeContext,
    tooltipped: Tooltipped,
) -> bool {
    sc.start_block();
    let mut vd = Validator::new(block, data);
    validate_effect_internal(
        Lowercase::empty(),
        ListType::None,
        block,
        data,
        sc,
        &mut vd,
        tooltipped,
        &mut SpecialTokens::none(),
    )
}

/// The interface to effect validation when [`validate_effect`] is too limited.
///
/// `caller` is the key that opened this effect. It is used to determine which special cases apply.
/// For example, if `caller` is `if` then a `limit` block is expected.
///
/// `list_type` specifies whether this effect is directly in an iterator of the specified
/// [`ListType`]. It is also used to determine which special cases apply. The `list_type` must not
/// be `ListType::Any` because that is only used for triggers.
///
/// `vd` is a `Validator` that may have already been checked for some fields by the caller. This is
/// because some effects are in contexts where other keys than just the effects are valid.
#[allow(clippy::too_many_arguments)]
pub fn validate_effect_internal(
    caller: &Lowercase,
    list_type: ListType,
    block: &Block,
    data: &Everything,
    sc: &mut ScopeContext,
    vd: &mut Validator,
    mut tooltipped: Tooltipped,
    special_tokens: &mut SpecialTokens,
) -> bool {
    vd.set_case_sensitive(false);
    if caller == "if"
        || caller == "else_if"
        || caller == "else"
        || caller == "while"
        || list_type != ListType::None
    {
        vd.field_validated_key_block("limit", |key, block, data| {
            if caller == "else" {
                let msg = "`else` with a `limit` does work, but may indicate a mistake";
                let info = "normally you would use `else_if` instead.";
                tips(ErrorKey::IfElse).msg(msg).info(info).loc(key).push();
            }
            validate_trigger(block, data, sc, Tooltipped::No);
        });
    } else {
        vd.ban_field("limit", || "if/else_if or lists");
    }

    #[allow(clippy::if_not_else)] // for symmetry
    if list_type != ListType::None {
        vd.field_trigger("filter", Tooltipped::No, sc);
    } else {
        vd.ban_field("filter", || "lists");
    }

    validate_iterator_fields(caller, list_type, sc, vd, &mut tooltipped, false);

    if list_type != ListType::None {
        validate_inside_iterator(caller, list_type, data, sc, vd);
    }

    if caller == "if"
        || caller == "else_if"
        || caller == "else"
        || caller == "random_list"
        || caller == "option"
    {
        // The options of a `random_list` or an event don't depend on earlier ones being rejected
        sc.branch_condition_done(caller != "random_list" && caller != "option");
    }

    validate_ifelse_sequence(block, "if", "else_if", "else", Severity::Fatal);

    vd.set_allow_questionmark_equals(true);
    let mut has_tooltip = false;
    let mut branches = IfElseBranches::new("if", "else_if", "else");
    let checkpoint = sc.checkpoint();
    vd.unknown_fields_cmp(|key, cmp, bv| {
        sc.forget_checks(checkpoint);
        branches.next_field(key, bv, sc, data);
        has_tooltip |=
            validate_effect_field(caller, key, cmp, bv, data, sc, tooltipped, special_tokens);
    });
    sc.forget_checks(checkpoint);
    branches.finish(sc, data);
    sc.record_block(block, BlockKind::Effect, data);
    has_tooltip
}

/// Validate a single effect field
#[allow(clippy::too_many_arguments)]
pub fn validate_effect_field(
    caller: &Lowercase,
    key: &Token,
    cmp: Comparator,
    bv: &BV,
    data: &Everything,
    sc: &mut ScopeContext,
    tooltipped: Tooltipped,
    special_tokens: &mut SpecialTokens,
) -> bool {
    let mut has_tooltip = false;
    if let Some(effect) = data.get_effect(key) {
        match bv {
            BV::Value(token) => {
                if !effect.macro_parms().is_empty() {
                    fatal(ErrorKey::Macro).msg("expected macro arguments").loc(token).push();
                } else if !token.is("yes") {
                    warn(ErrorKey::Validation).msg("expected just effect = yes").loc(token).push();
                }
                has_tooltip |= effect.validate_call(key, data, sc, tooltipped, special_tokens);
            }
            BV::Block(block) => {
                let parms = effect.macro_parms();
                if parms.is_empty() {
                    err(ErrorKey::Macro)
                        .msg("this scripted effect does not need macro arguments")
                        .info("you can just use it as effect = yes")
                        .loc(block)
                        .push();
                } else {
                    let mut vec = Vec::new();
                    let mut vd = Validator::new(block, data);
                    for parm in &parms {
                        if let Some(token) = vd.field_value(parm) {
                            vec.push(token.clone());
                        } else {
                            let msg = format!("this scripted effect needs parameter {parm}");
                            err(ErrorKey::Macro).msg(msg).loc(block).push();
                            return false;
                        }
                    }
                    vd.unknown_value_fields(|key, _value| {
                        let msg = format!("this scripted effect does not need parameter {key}");
                        let info = "supplying an unneeded parameter often causes a crash";
                        fatal(ErrorKey::Macro).msg(msg).info(info).loc(key).push();
                    });
                    let args: Vec<_> = parms.into_iter().zip(vec).collect();
                    has_tooltip |= effect.validate_macro_expansion(
                        key,
                        &args,
                        data,
                        sc,
                        tooltipped,
                        special_tokens,
                    );
                }
            }
        }
        sc.validate_fired(data);
        return has_tooltip && tooltipped.is_tooltipped();
    }

    if let Some(modifier) = data.scripted_modifiers.get(key.as_str()) {
        if caller != "random" && caller != "random_list" && caller != "duel" {
            let msg = "cannot use scripted modifier here";
            err(ErrorKey::Validation).msg(msg).loc(key).push();
            return false;
        }
        validate_scripted_modifier_call(key, bv, modifier, data, sc);
        return false;
    }

    if let Some((inscopes, effect)) = scope_effect(key, data) {
        sc.expect(inscopes, &Reason::Token(key.clone()), data);
        // Effects such as `save_scope_as` work on anything, and don't need it to be alive
        if inscopes.intersects(Scopes::Country | Scopes::Character)
            && !inscopes.contains(Scopes::all_but_none())
            && !is_cleanup_effect(key.as_str(), bv)
        {
            sc.warn_dead_this(key);
        }
        let mut argument_place = None;
        if tooltipped.is_tooltipped() {
            has_tooltip |= data.item_exists(Item::EffectLocalization, key.as_str());
        }
        match effect {
            Effect::Yes => {
                if let Some(token) = bv.expect_value()
                    && !token.is("yes")
                {
                    let msg = format!("expected just `{key} = yes`");
                    warn(ErrorKey::Validation).msg(msg).loc(token).push();
                }
            }
            Effect::Boolean => {
                if let Some(token) = bv.expect_value() {
                    validate_target(token, data, sc, Scopes::Bool);
                }
            }
            Effect::Integer => {
                if let Some(token) = bv.expect_value() {
                    token.expect_integer();
                }
            }
            Effect::ScriptValue => {
                validate_script_value(bv, data, sc);
            }
            Effect::Date => {
                if let Some(token) = bv.expect_value() {
                    token.expect_date();
                }
            }
            Effect::Scope(outscopes) => {
                if let Some(token) = bv.expect_value() {
                    (_, argument_place) = validate_target_place(token, data, sc, outscopes);
                }
            }
            Effect::Item(itype) => {
                if let Some(token) = bv.expect_value() {
                    data.verify_exists(itype, token);
                }
            }
            Effect::ScopeOrItem(outscopes, itype) => {
                if let Some(token) = bv.expect_value()
                    && !data.refers_to_item(itype, token)
                {
                    validate_target(token, data, sc, outscopes);
                }
            }
            Effect::TargetValue(key, outscopes, valuekey) => {
                if let Some(block) = bv.expect_block() {
                    let mut vd = Validator::new(block, data);
                    vd.set_case_sensitive(false);
                    vd.req_field(key);
                    vd.req_field(valuekey);
                    vd.field_target(key, sc, outscopes);
                    vd.field_script_value(valuekey, sc);
                }
            }
            Effect::ItemValue(key, itype, valuekey) => {
                if let Some(block) = bv.expect_block() {
                    let mut vd = Validator::new(block, data);
                    vd.set_case_sensitive(false);
                    vd.req_field(key);
                    vd.req_field(valuekey);
                    vd.field_item(key, itype);
                    vd.field_script_value(valuekey, sc);
                }
            }
            Effect::Choice(choices) => {
                if let Some(token) = bv.expect_value()
                    && !choices.contains(&token.as_str())
                {
                    let msg = format!("expected one of {}", choices.join(", "));
                    err(ErrorKey::Choice).msg(msg).loc(token).push();
                }
            }
            Effect::Vb(f) => {
                if let Some(block) = bv.expect_block() {
                    let mut vd = Validator::new(block, data);
                    vd.set_case_sensitive(false);
                    f(key, block, data, sc, vd, tooltipped);
                }
            }
            Effect::Vbc(f) => {
                if let Some(block) = bv.expect_block() {
                    let mut vd = Validator::new(block, data);
                    vd.set_case_sensitive(false);
                    f(key, block, data, sc, vd, tooltipped, special_tokens);
                }
            }
            Effect::Vv(f) => {
                if let Some(token) = bv.expect_value() {
                    let vd = ValueValidator::new(token, data);
                    f(key, vd, sc, tooltipped);
                }
            }
            Effect::Vbv(f) => {
                f(key, bv, data, sc, tooltipped);
            }
            Effect::ControlOrLabel => match bv {
                BV::Value(t) => {
                    data.verify_exists(Item::Localization, t);
                    data.validate_localization_sc(t.as_str(), sc);
                }
                BV::Block(b) => {
                    has_tooltip |= validate_effect_control(
                        &Lowercase::new(key.as_str()),
                        b,
                        data,
                        sc,
                        tooltipped,
                        special_tokens,
                    );
                }
            },
            Effect::Control => {
                if let Some(block) = bv.expect_block() {
                    let local_has_tooltip = validate_effect_control(
                        &Lowercase::new(key.as_str()),
                        block,
                        data,
                        sc,
                        tooltipped,
                        special_tokens,
                    );
                    if local_has_tooltip && key.is("random") {
                        special_tokens.insert(key);
                    }
                    has_tooltip |= local_has_tooltip;
                }
            }
            Effect::Identifier(kind) => {
                if let Some(token) = bv.expect_value() {
                    validate_identifier(token, kind, Severity::Error);
                }
            }
            Effect::Variable(kind) => {
                if let Some(token) = bv.expect_value() {
                    validate_identifier(token, &kind.to_string(), Severity::Error);
                    data.verify_variable_update(kind, token, sc.variable_owner(data));
                    if matches!(kind, VarKind::Variable | VarKind::GlobalVariable) {
                        // The effects for these are `remove_variable` and `remove_global_variable`
                        sc.unset_variable(kind, token, data);
                    }
                }
            }
            Effect::Removed(version, explanation) => {
                let msg = format!("`{key}` was removed in {version}");
                let fix = rename(RENAMED_EFFECTS, key);
                warn(ErrorKey::Removed).msg(msg).info(explanation).loc(key).opt_fix(fix).push();
            }
            Effect::Unchecked | Effect::UncheckedTodo => (),
        }
        if let Some(country) = country_needed_by(key.as_str(), bv) {
            let remedy = NullRemedy::Check { key, target: country, is_trigger: false };
            sc.need_country_tag(country, remedy);
        }
        // In game tests, `remove_modifier` only logged an error in a tooltip.
        if matches!(tooltipped, Tooltipped::Yes)
            && key.lowercase_is("remove_modifier")
            && let Some(name) = bv.get_value()
        {
            sc.need_modifier(name, key);
        }
        apply_changes(key, bv, argument_place.as_ref(), data, sc, tooltipped);
        return has_tooltip && tooltipped.is_tooltipped();
    }

    if let Some((it_type, it_name)) = key.split_once('_')
        && let Ok(ltype) = it_type.as_str().parse::<ListType>()
        && let Some((inscopes, outscope)) = scope_iterator(&it_name, data, sc)
    {
        if ltype.is_for_triggers() {
            let msg = format!("cannot use `{it_type}_` lists in an effect");
            err(ErrorKey::Validation).msg(msg).loc(key).push();
            return false;
        }
        sc.expect(inscopes, &Reason::Token(key.clone()), data);
        if let Some(b) = bv.expect_block() {
            precheck_iterator_fields(ltype, it_name.as_str(), b, data, sc);
            let deaths = sc.deaths();
            let set_names = sc.may_match_nothing(&it_name, b).then(|| sc.set_names());
            let checkpoint = sc.checkpoint();
            sc.open_iterator(outscope, key, data);
            // `random_` iterators execute their block at most once
            let is_loop = ltype != ListType::Random;
            if is_loop {
                sc.enter_loop();
            }
            let mut vd = Validator::new(b, data);
            has_tooltip |= validate_effect_internal(
                &Lowercase::new(it_name.as_str()),
                ltype,
                b,
                data,
                sc,
                &mut vd,
                tooltipped,
                special_tokens,
            );
            if is_loop {
                sc.exit_loop();
            }
            sc.record_hint(b, data);
            // The iterator may not have found any items
            sc.forget_deaths(&deaths, true);
            sc.forget_certainty(checkpoint);
            sc.close_iterator();
            if let Some(before) = set_names {
                sc.unset_since(&before, key);
            }
        }
        return has_tooltip && tooltipped.is_tooltipped();
    }

    if scope_trigger(key, data).is_some() {
        let msg = format!("`{key}` is a trigger and can't be used as an effect");
        err(ErrorKey::WrongUse).msg(msg).loc(key).push();
        return false;
    }

    // Check if it's a target = { target_scope } block.
    sc.open_builder();
    let is_question = matches!(cmp, Comparator::Equals(Question));
    let deaths = sc.deaths();
    let checkpoint = sc.checkpoint();
    if validate_scope_chain(key, data, sc, is_question) {
        if !is_question {
            sc.warn_null_link(Some(NullRemedy::QuestionMark));
            // Don't report it again inside the block
            sc.exists_place(&sc.this_place(), key);
        }
        sc.finalize_builder();
        if let Some(block) = bv.expect_block() {
            validate_type_scope_block(key, block);
            has_tooltip |= validate_effect(block, data, sc, tooltipped);
            sc.record_hint(block, data);
        }
        if is_question {
            sc.forget_deaths(&deaths, true);
            sc.forget_certainty(checkpoint);
        }
    }
    sc.close();
    has_tooltip && tooltipped.is_tooltipped()
}

/// Let `sc` know what the effect `key` with argument `bv` changes in the game state.
/// `argument_place` is the object that the argument refers to, if that is known.
fn apply_changes(
    key: &Token,
    bv: &BV,
    argument_place: Option<&Place>,
    data: &Everything,
    sc: &mut ScopeContext,
    tooltipped: Tooltipped,
) {
    for change in changes_by_effect(key.as_str(), bv).into_iter().flatten() {
        match change {
            Change::SetLink(link) => sc.set_link(link, key),
            Change::ClearLink(link) => sc.clear_link(link, data),
            Change::ClearLinkToThis(link) => sc.clear_link_to_this(link, data),
            Change::ClearArgumentTag => {
                if let Some(tag) = bv.get_value()
                    && is_country_tag(tag.as_str())
                    && !tag.as_str().contains('.')
                {
                    sc.clear_country_tag(tag);
                }
            }
            Change::SetTag => {
                if let Some(tag) = bv.get_value() {
                    sc.change_country_tag(tag);
                }
            }
            Change::SetModifier => {
                let name = match bv {
                    BV::Value(name) => Some(name),
                    BV::Block(block) => block.get_field_value("name"),
                };
                // A tooltip does not execute the effects before the one that it is showing, so the
                // modifier can't be relied on there.
                if let Some(name) = name
                    && !matches!(tooltipped, Tooltipped::Yes)
                {
                    sc.set_modifier(name);
                }
            }
            Change::KillThis => sc.mark_dead(sc.this_place(), key),
            Change::KillArgument => {
                if let Some(place) = argument_place {
                    sc.mark_dead(place.clone(), key);
                }
            }
        }
    }
}

/// Validate an effect that has other effects inside its block.
pub fn validate_effect_control(
    caller: &Lowercase,
    block: &Block,
    data: &Everything,
    sc: &mut ScopeContext,
    mut tooltipped: Tooltipped,
    special_tokens: &mut SpecialTokens,
) -> bool {
    let mut vd = Validator::new(block, data);

    if caller == "if" || caller == "else_if" {
        vd.req_field_warn("limit");
    }

    if caller == "custom_description"
        || caller == "custom_description_no_bullet"
        || caller == "custom_tooltip"
        || caller == "custom_tooltip_no_bullet"
        || caller == "custom_label"
        || caller == "custom_label_no_bullet"
    {
        vd.req_field("text");
        if caller == "custom_tooltip"
            || caller == "custom_tooltip_no_bullet"
            || caller == "custom_label"
            || caller == "custom_label_no_bullet"
        {
            vd.field_item("text", Item::Localization);
            if let Some(value) = block.get_field_value("text") {
                data.validate_localization_sc(value.as_str(), sc);
            }
        } else if let Some(token) = vd.field_value("text") {
            validate_effect_localization(token, data, tooltipped);
        }
        vd.field_target_ok_this("subject", sc, Scopes::non_primitive());
        tooltipped = Tooltipped::No;
    } else {
        vd.ban_field("text", || "`custom_description` or `custom_tooltip`");
        vd.ban_field("subject", || "`custom_description` or `custom_tooltip`");
    }

    if caller == "custom_description" || caller == "custom_description_no_bullet" {
        vd.field_target_ok_this("object", sc, Scopes::non_primitive());
        vd.field_script_value("value", sc);
    } else {
        vd.ban_field("object", || "`custom_description`");
    }

    if caller == "hidden_effect" || caller == "hidden_effect_new_object" {
        tooltipped = Tooltipped::No;
    }

    if caller == "random" {
        vd.req_field("chance");
        vd.field_script_value("chance", sc);
    } else {
        vd.ban_field("chance", || "`random`");
    }

    if caller == "while" {
        if !(block.has_key("limit") || block.has_key("count")) {
            let msg = "`while` needs one of `limit` or `count`";
            warn(ErrorKey::Validation).msg(msg).loc(block).push();
        }

        vd.field_script_value("count", sc);
    } else {
        vd.ban_field("count", || "`while` and `any_` lists");
    }

    if caller == "random" || caller == "random_list" || caller == "duel" {
        // docs warn there should not be multiple modifier blocks
        vd.field_script_value("modifier", sc);
    } else {
        vd.ban_field("modifier", || "`random`, `random_list` or `duel`");
        vd.ban_field("compare_modifier", || "`random`, `random_list` or `duel`");
        vd.ban_field("opinion_modifier", || "`random`, `random_list` or `duel`");
        vd.ban_field("ai_value_modifier", || "`random`, `random_list` or `duel`");
        vd.ban_field("compatibility", || "`random`, `random_list` or `duel`");
    }

    if caller == "random_list" || caller == "duel" {
        vd.field_trigger("trigger", Tooltipped::No, sc);
        vd.field_bool("show_chance");
        vd.field_validated_sc("desc", sc, validate_desc);
        vd.field_script_value("min", sc); // used in vanilla
        vd.field_script_value("max", sc); // used in vanilla
    } else {
        vd.ban_field("trigger", || "`random_list` or `duel`");
        vd.ban_field("show_chance", || "`random_list` or `duel`");
    }

    let is_loop = caller == "while";
    if is_loop {
        sc.enter_loop();
    }
    let deaths = sc.deaths();
    let checkpoint = sc.checkpoint();
    let has_tooltip = validate_effect_internal(
        caller,
        ListType::None,
        block,
        data,
        sc,
        &mut vd,
        tooltipped,
        special_tokens,
    );
    if is_loop {
        sc.exit_loop();
    }
    if is_loop || caller == "random" || caller == "show_as_tooltip" {
        // The effects inside may not have been executed
        sc.forget_deaths(&deaths, false);
        sc.forget_certainty(checkpoint);
    }
    has_tooltip
}

/// This `enum` describes what arguments an effect takes, so that they can be validated.
///
/// Since effects are so varied, many of them end up as special cases described by the `VB`, `VBv`,
/// and `VV` variants. Common patterns can be captured here though.
///
/// TODO: adding a "Block" syntax similar to that in triggers may be helpful. It could remove some
/// of the variants that currently have very few users, and it could remove some of the special
/// cases.
#[derive(Copy, Clone)]
pub enum Effect {
    /// No special value, just `effect = yes`.
    Yes,
    /// Yes and no are both meaningful. The difference between this and [`Effect::Yes`] can be hard
    /// to distinguish.
    /// TODO: needs testing.
    Boolean,
    /// The effect takes a literal integer. It's not clear whether effects of this type actually
    /// exist or if they're all secrectly [`Effect::ScriptValue`].
    /// TODO: needs testing.
    Integer,
    /// The effect takes a script value, which can be a literal number or a named script value or an
    /// inline script value block.
    ScriptValue,
    /// The effect takes a literal date.
    Date,
    /// The effect takes a target value that must evaluate to a scope type in the given [`Scopes`] value.
    ///
    /// * Example: `set_county_culture = root.culture`
    Scope(Scopes),
    /// The effect takes a literal string that must exist in the item database for the given [`Item`] type.
    ///
    /// * Example: `add_perk = iron_constitution_perk`
    Item(Item),
    /// A combination of [`Effect::Scope`] and [`Effect::Item`]. The argument is first checked to see
    /// if it's a literal [`Item`], and if not, it's evaluated as a target. This can sometimes
    /// cause strange error messages if the argument was intended to be an item but just doesn't exist.
    ///
    /// * Example: `add_trait = cannibal`
    /// * Example: `add_trait = scope:learned_trait`
    ScopeOrItem(Scopes, Item),
    /// The effect takes a block with two fields, both named here, where one specifies a target of
    /// the given [`Scopes`] type and the other specifies a script value.
    ///
    /// * Example: `change_de_jure_drift_progress = { target = root.primary_title value = 5 }`
    TargetValue(&'static str, Scopes, &'static str),
    /// The effect takes a block with two fields, both named here, where one specifies a key for
    /// the given [`Item`] type and the other specifies a script value.
    ///
    /// * Example: `set_amenity_level = { type = court_food_quality value = 3 }`
    ItemValue(&'static str, Item, &'static str),
    /// The effect takes a block that contains other effects.
    ///
    /// * Examples: `if`, `while`, `custom_description`
    Control,
    /// The effect takes either a localization key, or a block that contains other effects.
    /// This variant is used by `custom_tooltip`.
    ControlOrLabel,
    /// This variant is for effects that can take any argument and it's not validated.
    /// The effect is too unusual, or not worth checking, or really any argument is fine.
    ///
    /// * Examples: `assert_if`, `debug_log`, `remove_variable`
    Unchecked,
    /// This variant is for effects that we haven't gotten around to validating yet.
    UncheckedTodo,
    /// The effect takes a literal string that is one of the options given here.
    ///
    /// * Example: `end_war = white_peace`
    Choice(&'static [&'static str]),
    /// The effect is no longer valid; warn if it's still being used.
    /// The first string is the game version number where it was removed and the second string is
    /// an explanation that suggests a different effect to try. The second string may be empty.
    Removed(&'static str, &'static str),
    /// The effect takes a block that will be validated by this function
    Vb(fn(&Token, &Block, &Everything, &mut ScopeContext, Validator, Tooltipped)),
    /// The effect is a control effect (containing other effects) and it takes a block that will be validated by this function
    Vbc(
        #[allow(clippy::type_complexity)]
        fn(
            &Token,
            &Block,
            &Everything,
            &mut ScopeContext,
            Validator,
            Tooltipped,
            &mut SpecialTokens,
        ) -> bool,
    ),
    /// The effect takes a block or value that will be validated by this function
    Vbv(fn(&Token, &BV, &Everything, &mut ScopeContext, Tooltipped)),
    /// The effect takes a value that will be validated by this function
    Vv(fn(&Token, ValueValidator, &mut ScopeContext, Tooltipped)),
    /// The effect takes a single word.
    /// The parameter is a description of what kind of identifier is expected.
    Identifier(&'static str),
    /// The effect takes the name of a variable, list or map that should be set somewhere.
    Variable(VarKind),
}
