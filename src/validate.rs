//! Validation functions that are useful for more than one data module.

use std::fmt::{Display, Formatter};
use std::str::FromStr;

use crate::block::{BV, Block, BlockItem, Field};
use crate::context::ScopeContext;
use crate::data::scripted_modifiers::ScriptedModifier;
use crate::everything::Everything;
use crate::item::Item;
use crate::lowercase::Lowercase;
use crate::report::fatal;
use crate::report::{Confidence, ErrorKey, Severity, err, report, warn};
use crate::scopes::Scopes;
use crate::scopes::{scope_prefix, scope_to_scope};
use crate::script_value::{validate_non_dynamic_script_value, validate_script_value};
use crate::token::Token;
use crate::tooltipped::Tooltipped;
use crate::trigger::validate_target_ok_this;
use crate::trigger::validate_trigger;
use crate::trigger::{
    Part, PartFlags, partition, validate_argument, validate_argument_scope, validate_inscopes,
    validate_trigger_internal, warn_not_first,
};
use crate::validator::Validator;
use crate::variables::{VarKind, VarRef};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ListType {
    None,
    Any,
    Every,
    Ordered,
    Random,
}

impl ListType {
    pub fn is_for_triggers(self) -> bool {
        self == ListType::Any
    }
}

impl Display for ListType {
    fn fmt(&self, f: &mut Formatter) -> Result<(), std::fmt::Error> {
        match self {
            ListType::None => write!(f, ""),
            ListType::Any => write!(f, "any"),
            ListType::Every => write!(f, "every"),
            ListType::Ordered => write!(f, "ordered"),
            ListType::Random => write!(f, "random"),
        }
    }
}

impl FromStr for ListType {
    type Err = std::fmt::Error;

    fn from_str(from: &str) -> Result<Self, Self::Err> {
        match from {
            "" => Ok(ListType::None),
            "any" => Ok(ListType::Any),
            "every" => Ok(ListType::Every),
            "ordered" => Ok(ListType::Ordered),
            "random" => Ok(ListType::Random),
            _ => Err(std::fmt::Error),
        }
    }
}

// Very similar to validate_days_weeks_months_years, but requires = instead of allowing comparators
// "weeks" is not documented but is used all over vanilla TODO: verify
pub fn validate_mandatory_duration(block: &Block, vd: &mut Validator, sc: &mut ScopeContext) {
    let mut count = 0;

    for field in &["days", "weeks", "months", "years"] {
        if vd.field_script_value(field, sc) {
            count += 1;
        }
    }

    if count != 1 {
        let msg = "must have 1 of days, weeks, months, or years";
        let key = if count == 0 { ErrorKey::FieldMissing } else { ErrorKey::Validation };
        err(key).msg(msg).loc(block).push();
    }
}

pub fn validate_duration(block: &Block, data: &Everything, sc: &mut ScopeContext) {
    let mut vd = Validator::new(block, data);
    validate_mandatory_duration(block, &mut vd, sc);
}

// Very similar to validate_duration, but validates part of a block that may contain a duration
// Also does not accept script values (per the documentation)
pub fn validate_optional_duration_int(vd: &mut Validator) {
    let mut count = 0;

    for field in &["days", "weeks", "months", "years"] {
        vd.field_validated_value(field, |key, mut vd| {
            vd.integer();
            count += 1;
            if count > 1 {
                let msg = "must have at most 1 of days, weeks, months, or years";
                err(ErrorKey::Validation).msg(msg).loc(key).push();
            }
        });
    }
}

// Very similar to validate_days_weeks_months_years, but requires = instead of allowing comparators
pub fn validate_optional_duration(vd: &mut Validator, sc: &mut ScopeContext) {
    let mut count = 0;

    let options = &["days", "weeks", "months", "years"];

    for field in options {
        vd.field_validated_key(field, |key, bv, data| {
            validate_script_value(bv, data, sc);
            count += 1;
            if count > 1 {
                let msg = "must have at most 1 of days, weeks, months, or years";
                err(ErrorKey::Validation).msg(msg).loc(key).push();
            }
        });
    }
}

// Does not accept script values (per the documentation)
pub fn validate_color(block: &Block, _data: &Everything) {
    // Reports in this function are `warn` level because a bad color is just an UI issue,
    // and normal confidence level because I'm not 100% sure of the color formats.
    let mut count = 0;
    // Get the color tag, as in color = hsv { 0.5 1.0 1.0 }
    let tag = block.tag.as_deref().map_or("rgb", Token::as_str);
    for item in block.iter_items() {
        if let Some(t) = item.get_value() {
            if tag == "hsv" {
                t.check_number();
                if let Some(f) = t.get_number() {
                    if !(0.0..=1.0).contains(&f) {
                        // TODO: check if integer color values actually work in hsv,
                        // then adjust the report.
                        let msg = "hsv values should be between 0.0 and 1.0";
                        let mut info = "";
                        if t.is_integer() {
                            info = "did you mean `hsv360`?";
                        }
                        warn(ErrorKey::Colors).weak().msg(msg).info(info).loc(t).push();
                    }
                } else {
                    warn(ErrorKey::Colors).msg("expected hsv value").loc(t).push();
                }
            } else if tag == "hsv360" {
                if let Some(i) = t.get_integer() {
                    if count == 0 && !(0..=360).contains(&i) {
                        let msg = "hsv360 h values should be between 0 and 360";
                        warn(ErrorKey::Colors).msg(msg).loc(t).push();
                    } else if count > 0 && !(0..=100).contains(&i) {
                        let msg = "hsv360 s and v values should be between 0 and 100";
                        warn(ErrorKey::Colors).msg(msg).loc(t).push();
                    }
                } else {
                    warn(ErrorKey::Colors).msg("expected hsv360 value").loc(t).push();
                }
            } else if let Some(i) = t.get_integer() {
                if !(0..=255).contains(&i) {
                    let msg = "color values should be between 0 and 255";
                    warn(ErrorKey::Colors).msg(msg).loc(t).push();
                }
            } else if let Some(f) = t.get_number() {
                t.check_number();
                if !(0.0..=1.0).contains(&f) {
                    let msg = "color values should be between 0.0 and 1.0";
                    warn(ErrorKey::Colors).msg(msg).loc(t).push();
                }
            } else {
                warn(ErrorKey::Colors).msg("expected color value").loc(t).push();
            }
            count += 1;
        }
    }
    if count != 3 && count != 4 {
        warn(ErrorKey::Colors).msg("expected 3 or 4 color values").loc(block).push();
    }
}

pub fn validate_possibly_named_color(bv: &BV, data: &Everything) {
    match bv {
        BV::Value(token) => data.verify_exists(Item::NamedColor, token),
        BV::Block(block) => validate_color(block, data),
    }
}

/// Check some iterator fields *before* the list scope has opened.
pub fn precheck_iterator_fields(
    ltype: ListType,
    name: &str,
    block: &Block,
    data: &Everything,
    sc: &mut ScopeContext,
) {
    match ltype {
        ListType::Any => {
            if let Some(bv) = block.get_field("percent") {
                if let Some(token) = bv.get_value()
                    && let Some(num) = token.get_number()
                {
                    token.check_number();
                    if num > 1.0 {
                        let msg = "'percent' here needs to be between 0 and 1";
                        warn(ErrorKey::Range).msg(msg).loc(token).push();
                    }
                }
                validate_script_value(bv, data, sc);
            }
            if let Some(bv) = block.get_field("count") {
                match bv {
                    BV::Value(token) if token.is("all") => (),
                    bv => validate_script_value(bv, data, sc),
                }
            }
        }
        ListType::Ordered => {
            for field in &["min", "max"] {
                if let Some(bv) = block.get_field(field) {
                    validate_script_value(bv, data, sc);
                }
            }
            if let Some(bv) = block.get_field("position") {
                if let Some(token) = bv.get_value() {
                    if !token.is("end") {
                        validate_script_value(bv, data, sc);
                    }
                } else {
                    validate_script_value(bv, data, sc);
                }
            }
        }
        ListType::Random | ListType::Every | ListType::None => (),
    }

    // The `parent` filter of the container iterators is evaluated outside the list scope.
    if name == "container"
        && let Some(parent) = block.get_field_value("parent")
    {
        validate_target_ok_this(parent, data, sc, Scopes::non_primitive());
    }
}

/// This checks the fields that are only used in iterators.
/// It does not check "limit" because that is shared with the if/else blocks.
/// Returns true iff the iterator took care of its own tooltips
pub fn validate_iterator_fields(
    caller: &Lowercase,
    list_type: ListType,
    sc: &mut ScopeContext,
    vd: &mut Validator,
    tooltipped: &mut Tooltipped,
    is_svalue: bool,
) {
    // undocumented
    if list_type == ListType::None {
        vd.ban_field("custom", || "lists");
    } else if vd.field_item("custom", Item::Localization) {
        *tooltipped = Tooltipped::No;
    }

    // undocumented
    if list_type != ListType::None && list_type != ListType::Any {
        vd.multi_field_validated_block("alternative_limit", |b, data| {
            validate_trigger(b, data, sc, *tooltipped);
        });
    } else {
        vd.ban_field("alternative_limit", || "`every_`, `ordered_`, and `random_` lists");
    }

    if list_type == ListType::Any {
        vd.field_any_cmp("percent"); // prechecked
        vd.field_any_cmp("count"); // prechecked
    } else {
        vd.ban_field("percent", || "`any_` lists");
        if caller != "while" {
            vd.ban_field("count", || "`while` and `any_` lists");
        }
    }

    if list_type == ListType::Any {
        // undocumented, they control how the tooltip lists the scopes
        vd.field_bool("list_scopes");
        vd.field_bool("show_trigger_per_scope");
    } else {
        vd.ban_field("list_scopes", || "`any_` lists");
        vd.ban_field("show_trigger_per_scope", || "`any_` lists");
    }

    if list_type == ListType::Ordered {
        vd.field_script_value("order_by", sc);
        vd.field("position"); // prechecked
        vd.field("min"); // prechecked
        vd.field("max"); // prechecked
        vd.field_bool("check_range_bounds");
    } else {
        vd.ban_field("order_by", || "`ordered_` lists");
        vd.ban_field("position", || "`ordered_` lists");
        if caller != "random_list" && caller != "duel" && !is_svalue {
            vd.ban_field("min", || "`ordered_` lists, `random_list`, and `duel`");
            vd.ban_field("max", || "`ordered_` lists, `random_list`, and `duel`");
        }
        vd.ban_field("check_range_bounds", || "`ordered_` lists");
    }

    if list_type == ListType::Random {
        vd.field_validated_block_sc("weight", sc, validate_modifiers_with_base);
    } else {
        vd.ban_field("weight", || "`random_` lists");
    }
}

const VARIABLE_MAP_ITERATORS: &[&str] =
    &["key_in_variable_map", "key_in_local_variable_map", "key_in_global_variable_map"];

/// This checks the special fields for certain iterators, like `type =` in `every_relation`.
/// It doesn't check the generic ones like `limit` or the ordering ones for `ordered_*`.
pub fn validate_inside_iterator(
    name: &Lowercase,
    listtype: ListType,
    data: &Everything,
    sc: &mut ScopeContext,
    vd: &mut Validator,
) {
    // Docs say that all three can take either list or variable, but global and local lists must be variable lists.
    if name == "in_list" {
        vd.req_field_one_of(&["list", "variable"]);
        if let Some(token) = vd.field_value("list") {
            sc.expect_list(token, data);
            sc.replace_list_entry(token);
        }
        if let Some(token) = vd.field_value("variable") {
            let owner = sc.variable_owner_prev(data);
            data.verify_variable_read(VarKind::List, token, owner);
            let var = VarRef::new(VarKind::List, token.text().clone(), owner);
            sc.replace_variable(var, token);
        }
    } else if name == "in_local_list" {
        vd.req_field("variable");
        vd.ban_field("list", || format!("{listtype}_in_list"));
        if let Some(token) = vd.field_value("variable") {
            sc.expect_local_list(token, data);
            sc.replace_local_list_entry(token);
        }
    } else if name == "in_global_list" {
        vd.req_field("variable");
        vd.ban_field("list", || format!("{listtype}_in_list"));
        if let Some(token) = vd.field_value("variable") {
            data.verify_variable_exists(VarKind::GlobalList, token);
            let var = VarRef::global(VarKind::GlobalList, token.text().clone());
            sc.replace_variable(var, token);
        }
    } else if VARIABLE_MAP_ITERATORS.contains(&name.as_str()) {
        // The `variable` field is the name of the map; the iterated scope is its keys, which can
        // be of any type.
        vd.req_field("variable");
        vd.ban_field("list", || format!("{listtype}_in_list"));
        if let Some(token) = vd.field_value("variable") {
            validate_identifier(token, "variable map name", Severity::Error);
            if let Some(kind) = VarKind::from_key(name.as_str()) {
                data.verify_variable_read(kind, token, sc.variable_owner_prev(data));
            }
        }
    } else {
        vd.ban_field("list", || format!("{listtype}_in_list"));
        vd.ban_field("variable", || {
            format!(
                "`{listtype}_in_list`, `{listtype}_in_local_list`, or `{listtype}_in_global_list`"
            )
        });
    }

    if name == "container" {
        vd.field_identifier("tag", "tag");
        vd.field_validated_block("tags", |block, data| {
            let mut vd = Validator::new(block, data);
            for tag in vd.values() {
                validate_identifier(tag, "tag", Severity::Error);
            }
        });
        vd.field_value("parent"); // prechecked
    } else {
        let only_for = || format!("`{listtype}_container`");
        vd.ban_field("tag", only_for);
        vd.ban_field("tags", only_for);
        vd.ban_field("parent", only_for);
    }
}

pub fn validate_modifiers_with_base(block: &Block, data: &Everything, sc: &mut ScopeContext) {
    let mut vd = Validator::new(block, data);
    {
        vd.field_validated("base", validate_non_dynamic_script_value);
        vd.multi_field_script_value("add", sc);
        vd.multi_field_script_value("factor", sc);
        vd.multi_field_script_value("min", sc);
        vd.multi_field_script_value("max", sc);
    }
    validate_modifiers(&mut vd, sc);
    validate_scripted_modifier_calls(vd, data, sc);
}

pub fn validate_modifiers(vd: &mut Validator, sc: &mut ScopeContext) {
    let max_sev = vd.max_severity();
    vd.multi_field_validated_block("first_valid", |b, data| {
        let mut vd = Validator::new(b, data);
        vd.set_max_severity(max_sev);
        validate_modifiers(&mut vd, sc);
    });
    vd.multi_field_validated_block("modifier", |b, data| {
        let mut vd = Validator::new(b, data);
        vd.set_max_severity(max_sev);
        validate_trigger_internal(
            &Lowercase::new_unchecked("modifier"),
            ListType::None,
            b,
            data,
            sc,
            vd,
            Tooltipped::No,
            false,
        );
    });

    vd.multi_field_script_value("min", sc);
    vd.multi_field_script_value("max", sc);
}

pub fn validate_scripted_modifier_call(
    key: &Token,
    bv: &BV,
    modifier: &ScriptedModifier,
    data: &Everything,
    sc: &mut ScopeContext,
) {
    match bv {
        BV::Value(token) => {
            if !modifier.macro_parms().is_empty() {
                fatal(ErrorKey::Macro).msg("expected macro arguments").loc(token).push();
            } else if !token.is("yes") {
                warn(ErrorKey::Validation).msg("expected just modifier = yes").loc(token).push();
            }
            modifier.validate_call(key, data, sc);
        }
        BV::Block(block) => {
            let parms = modifier.macro_parms();
            if parms.is_empty() {
                fatal(ErrorKey::Macro)
                    .msg("this scripted modifier does not need macro arguments")
                    .info("you can just use it as modifier = yes")
                    .loc(block)
                    .push();
            } else {
                let mut vec = Vec::new();
                let mut vd = Validator::new(block, data);
                for parm in &parms {
                    if let Some(token) = vd.field_value(parm) {
                        vec.push(token.clone());
                    } else {
                        let msg = format!("this scripted modifier needs parameter {parm}");
                        err(ErrorKey::Macro).msg(msg).loc(block).push();
                        return;
                    }
                }
                vd.unknown_value_fields(|key, _value| {
                    let msg = format!("this scripted modifier does not need parameter {key}");
                    let info = "supplying an unneeded parameter often causes a crash";
                    fatal(ErrorKey::Macro).msg(msg).info(info).loc(key).push();
                });
                let args: Vec<_> = parms.into_iter().zip(vec).collect();
                modifier.validate_macro_expansion(key, &args, data, sc);
            }
        }
    }
}

pub fn validate_scripted_modifier_calls(
    mut vd: Validator,
    data: &Everything,
    sc: &mut ScopeContext,
) {
    vd.unknown_fields(|key, bv| {
        if let Some(modifier) = data.scripted_modifiers.get(key.as_str()) {
            validate_scripted_modifier_call(key, bv, modifier, data, sc);
        } else {
            let msg = format!("unknown field `{key}`");
            warn(ErrorKey::UnknownField).msg(msg).loc(key).push();
        }
    });
}

pub fn validate_ai_chance(bv: &BV, data: &Everything, sc: &mut ScopeContext) {
    match bv {
        BV::Value(t) => _ = t.expect_number(),
        BV::Block(b) => validate_modifiers_with_base(b, data, sc),
    }
}

/// Validate the left-hand part of a `target = { target_scope }` block.
///
/// The caller is expected to have done `sc.open_builder()` before calling and then do `sc.close()` after calling.
/// Returns true iff validation was complete.
/// `qeq` is true if the scope chain is to the left of a ?= operator.
pub fn validate_scope_chain(
    token: &Token,
    data: &Everything,
    sc: &mut ScopeContext,
    qeq: bool,
) -> bool {
    let part_vec = partition(token);
    for i in 0..part_vec.len() {
        let mut part_flags = PartFlags::empty();
        if i == 0 {
            part_flags |= PartFlags::First;
        }
        if i + 1 == part_vec.len() {
            part_flags |= PartFlags::Last;
        }
        if qeq {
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
                if let Some((prefix, arg)) = part.split_once(':') {
                    #[allow(clippy::if_same_then_else)] // cfg attributes give a false positive here
                    // known prefix
                    if let Some(entry) = scope_prefix(&prefix) {
                        validate_argument_scope(part_flags, entry, part, &prefix, &arg, data, sc);
                    } else {
                        let msg = format!("unknown prefix `{prefix}:`");
                        err(ErrorKey::Validation).msg(msg).loc(prefix).push();
                        return false;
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
                } else if let Some((inscopes, outscope)) = scope_to_scope(part, sc.scopes(data)) {
                    validate_inscopes(part_flags, part, inscopes, sc, data);
                    sc.replace_link(inscopes, outscope, part.text(), part, data);
                } else {
                    let msg = format!("unknown token `{part}`");
                    err(ErrorKey::UnknownField).msg(msg).loc(part).push();
                    return false;
                }
            }
        }
    }
    if qeq {
        sc.exists_place(&sc.this_place(), token);
    }
    true
}

/// Warn if a `type = { ... }` block does anything other than save the type as a scope.
///
/// `key` is the scope chain that opened `block`. Chains ending in `type` are checked too.
pub fn validate_type_scope_block(key: &Token, block: &Block) {
    let is_type = key.as_str().rsplit('.').next().is_some_and(|s| s.eq_ignore_ascii_case("type"));
    if !is_type {
        return;
    }
    let used_directly = block.iter_fields().map(|Field(field, _, _)| field).find(|field| {
        !field.lowercase_is("save_scope_as") && !field.lowercase_is("save_temporary_scope_as")
    });
    if let Some(field) = used_directly {
        let msg = format!("using `{field}` directly inside `{key} = {{ ... }}` is unreliable");
        let info = format!(
            "script run directly in the scope of `type` can behave unexpectedly. Save the type first: `{key} = {{ save_temporary_scope_as = my_type }}`, then use `scope:my_type = {{ ... }}`"
        );
        warn(ErrorKey::Bugs).msg(msg).info(info).loc(field).push();
    }
}

/// Check that every `else_if` and `else` in `block` directly follows an `if` or `else_if`.
///
/// `sev` is the severity for the ones that don't. They crash the game while loading if they are in
/// effects or triggers, but not if they are in script values (tested in 1.15.3).
pub fn validate_ifelse_sequence(
    block: &Block,
    key_if: &str,
    key_elseif: &str,
    key_else: &str,
    sev: Severity,
) {
    let mut seen_if = false;
    for item in block.iter_items() {
        let BlockItem::Field(Field(key, _, bv)) = item else {
            seen_if = false;
            continue;
        };
        if key.is(key_if) {
            seen_if = true;
        } else if key.is(key_elseif) || key.is(key_else) {
            if !seen_if {
                let msg = format!("`{key}` without preceding `{key_if}`");
                let mut info = format!("it must come directly after `{key_if}` or `{key_elseif}`");
                if sev == Severity::Fatal {
                    info.push_str(", otherwise the game crashes while loading");
                }
                report(ErrorKey::IfElse, sev).msg(msg).info(info).loc(key).push();
            }
            // `else` with a `limit`, followed by another `else`, does work.
            seen_if = key.is(key_elseif) || bv.get_block().is_some_and(|b| b.has_key("limit"));
        } else {
            seen_if = false;
        }
    }
}

pub fn validate_numeric_range(
    block: &Block,
    data: &Everything,
    min: f64,
    max: f64,
    sev: Severity,
    conf: Confidence,
) {
    let mut vd = Validator::new(block, data);
    let mut count = 0;
    let mut prev = 0.0;

    for token in vd.values() {
        if let Some(n) = token.expect_number() {
            count += 1;
            if !(min..=max).contains(&n) {
                let msg = format!("expected number between {min} and {max}");
                report(ErrorKey::Range, sev).conf(conf).msg(msg).loc(token).push();
            }
            if count == 1 {
                prev = n;
            } else if count == 2 && n < prev {
                let msg = "expected second number to be bigger than first number";
                report(ErrorKey::Range, sev).conf(conf).msg(msg).loc(token).push();
            } else if count == 3 {
                let msg = "expected exactly 2 numbers";
                report(ErrorKey::Range, sev).strong().msg(msg).loc(block).push();
            }
        }
    }
}

pub fn validate_identifier(token: &Token, kind: &str, sev: Severity) {
    if token.as_str().contains('.') || token.as_str().contains(':') {
        let msg = format!("expected a {kind} here");
        report(ErrorKey::Validation, sev).msg(msg).loc(token).push();
    }
}

/// Camera colors must be hsv, and value can be > 1
pub fn validate_camera_color(block: &Block, data: &Everything) {
    let mut count = 0;
    // Get the color tag, as in color = hsv { 0.5 1.0 1.0 }
    let tag = block.tag.as_deref().map_or("rgb", Token::as_str);
    if tag != "hsv" {
        let msg = "camera colors should be in hsv";
        warn(ErrorKey::Colors).msg(msg).loc(block).push();
        validate_color(block, data);
        return;
    }

    for item in block.iter_items() {
        if let Some(t) = item.get_value() {
            t.check_number();
            if let Some(f) = t.get_number() {
                if count <= 1 && !(0.0..=1.0).contains(&f) {
                    let msg = "h and s values should be between 0.0 and 1.0";
                    err(ErrorKey::Colors).msg(msg).loc(t).push();
                }
            } else {
                let msg = "expected hsv value";
                err(ErrorKey::Colors).msg(msg).loc(t).push();
            }
            count += 1;
        }
    }
    if count != 3 {
        let msg = "expected 3 color values";
        err(ErrorKey::Colors).msg(msg).loc(block).push();
    }
}
