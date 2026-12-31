//! Validator for the `[ ... ]` code blocks in localization and gui files.
//! The main entry points are the [`validate_datatypes`] function and the [`Datatype`] enum.

use std::borrow::Cow;
use std::str::FromStr;
use std::sync::LazyLock;

pub use tiger_tables::datatype::Datatype;
use tiger_tables::datatype::*;

use crate::context::ScopeContext;
use crate::data::customloca::CustomLocalization;
use crate::data::localization::Language;
use crate::data::scripted_guis::ScriptedGui;
use crate::datacontext::DataContext;
use crate::everything::Everything;
use crate::helpers::BiTigerHashMap;
use crate::item::Item;
use crate::report::err;
use crate::report::{ErrorKey, warn};
use crate::scopes::Scopes;
use crate::token::Token;
use crate::variables::VarKind;

/// A [`CodeChain`] represents the full string between `[` and `]` in gui and localization (except for
/// the trailing format).
/// It consists of a series of codes separated by dots.
///
/// "code" is my name for the things separated by dots. They don't have an official name.
/// They should be a series of "promotes" followed by a final "function",
/// each of which can possibly take arguments. The first code should be "global", meaning it
/// doesn't need a [`Datatype`] from the previous code as input.
///
/// There are a few exceptions that don't take a "function" at the end and are just a list of "promotes".
///
/// A `CodeChain` can also be very simple and consist of a single identifier, which should be a
/// global function because it both starts and ends the chain.
#[derive(Clone, Debug, Default)]
pub struct CodeChain {
    pub codes: Box<[Code]>,
}

/// Most codes are just a name followed by another dot or by the end of the code chain.
/// Some have comma-separated arguments between parentheses.
/// Those arguments can be single-quoted strings or other code chains.
#[derive(Clone, Debug)]
pub struct Code {
    pub name: Token,
    pub arguments: Vec<CodeArg>,
}

/// `CodeArg` represents a single argument of a [`Code`].
#[derive(Clone, Debug)]
pub enum CodeArg {
    /// An argument that is itself a [`CodeChain`], though it doesn't need the `[` `]` around it.
    Chain(CodeChain),
    /// An argument that is a literal string between single quotes. The literal can start with a
    /// datatype in front of it between parentheses, such as `'(int32)0'`. If it doesn't start
    /// with a datatype, the literal's type will be `CString`.
    Literal(Token),
}

impl CodeChain {}

/// Result from looking up a name in the promotes or functions tables.
#[derive(Copy, Clone, Debug)]
enum LookupResult {
    /// The name didn't occur in the table at all.
    NotFound,
    /// The name was in the table, but not associated with the given [`Datatype`].
    WrongType,
    /// Found a matching entry.
    /// Returns the expected arguments for this promote or function, and its return type.
    Found(Args, Datatype),
}

/// Internal function for validating a reference to a custom localization.
///
/// * `token`: The name of the localization.
/// * `scopes`: The scope type of the value being passed in to the custom localization.
/// * `lang`: The language being validated, can be `None` when not applicable (such as in gui files).
///   Many custom localizations are only meant for one language, and the keys they use only need
///   to exist in that language.
fn validate_custom(token: &Token, data: &Everything, scopes: Scopes, lang: Option<Language>) {
    data.verify_exists(Item::CustomLocalization, token);
    if let Some((key, block)) = data.get_key_block(Item::CustomLocalization, token.as_str()) {
        CustomLocalization::validate_custom_call(key, block, data, token, scopes, lang, "", None);
    }
}

/// Deduce the scope type that a datafunction chain like `GetPlayer.MakeScope` evaluates to.
/// It's made a bit tricky by the `MakeScope` at the end, which transforms the actual scope type
/// into just a `Datatype::Scope`, so leave that off the chain.
// TODO: handle MakeScopeValue calls
pub(crate) fn deduce_scope(
    codes: &[Code],
    data: &Everything,
    context_sc: &mut ScopeContext,
    dc: &DataContext,
) -> Scopes {
    if let Some((last, rest)) = codes.split_last()
        && last.name.is("MakeScope")
    {
        let chain = CodeChain { codes: Box::from(rest) };
        let rtype =
            validate_datatypes(&chain, data, context_sc, dc, Datatype::Unknown, None, None, true);
        scope_from_datatype(rtype).unwrap_or(Scopes::all())
    } else {
        Scopes::all()
    }
}

/// Add the named scopes from the `AddScope('name', scope)` (and `End`) links in `codes` to `sc`.
///
/// Returns false if the links are malformed. If `report_shape` is true, it also reports links
/// that are neither `AddScope` nor `End`.
pub(crate) fn add_gui_scopes(
    sc: &mut ScopeContext,
    codes: &[Code],
    data: &Everything,
    context_sc: &mut ScopeContext,
    dc: &DataContext,
    report_shape: bool,
) -> bool {
    for code in codes {
        if code.name.is("AddScope") {
            if code.arguments.len() != 2 {
                // The caller already warns about this
                return false;
            }
            let scopes = if let CodeArg::Chain(chain) = &code.arguments[1] {
                deduce_scope(&chain.codes, data, context_sc, dc)
            } else {
                Scopes::all()
            };
            match &code.arguments[0] {
                CodeArg::Literal(name) => sc.define_name(name.text(), scopes, name),
                CodeArg::Chain(_) => sc.set_strict_scopes(false),
            }
        } else if !code.name.is("End") {
            if report_shape {
                warn(ErrorKey::Gui).msg("expected AddScope or End").loc(&code.name).push();
            }
            return false;
        }
    }
    true
}

/// Build the `ScopeContext` that a scope-valued chain prefix (the part before a `.ScriptValue`)
/// runs script in, if the chain fully determines it. Returns `None` otherwise.
///
/// * `GuiScope.SetRoot(root).AddScope('name', scope).End` gives a fresh context rooted at `root`
///   with just the added named scopes. `SetRoot`, `AddScope` and `End` are all optional.
/// * In vic3, `X.MakeScope` gives a fresh context rooted at X's scope type with no named scopes,
///   because it's made from a non-scope datacontext.
fn scope_context_from_chain(
    codes: &[Code],
    data: &Everything,
    context_sc: &mut ScopeContext,
    dc: &DataContext,
) -> Option<ScopeContext> {
    let first = codes.first()?;
    if first.name.is("GuiScope") {
        let mut rest = &codes[1..];
        let mut sc = if let Some(set_root) = rest.first()
            && set_root.name.is("SetRoot")
        {
            rest = &rest[1..];
            let root = if let Some(CodeArg::Chain(chain)) = set_root.arguments.first() {
                deduce_scope(&chain.codes, data, context_sc, dc)
            } else {
                Scopes::all()
            };
            ScopeContext::new(root, &set_root.name)
        } else {
            ScopeContext::new_unrooted(Scopes::all(), &first.name)
        };
        // The text or widget may only be visible where the links that it uses exist
        sc.set_unknown_guards();
        return add_gui_scopes(&mut sc, rest, data, context_sc, dc, false).then_some(sc);
    }

    if codes.len() > 1
        && let Some(last) = codes.last()
        && last.name.is("MakeScope")
    {
        let root = deduce_scope(codes, data, context_sc, dc);
        let mut sc = ScopeContext::new(root, &last.name);
        sc.set_unknown_guards();
        return Some(sc);
    }

    None
}

/// Internal function for validating an argument to a datatype code.
/// If the argument is iself a code chain, this will end up calling `validate_datatypes` recursively.
///
/// * `arg`: The actual argument being supplied.
/// * `sc`: The available named scopes.
/// * `expect_arg`: The form of argument expected by the promote or function.
/// * `lang`: The language of the localization file in which this code appears. This is just passed through.
/// * `format`: The formatting code for this code chain. This just passed through.
fn validate_argument(
    arg: &CodeArg,
    data: &Everything,
    sc: &mut ScopeContext,
    dc: &DataContext,
    expect_arg: Arg,
    lang: Option<Language>,
    format: Option<&Token>,
) {
    match expect_arg {
        Arg::DType(expect_type) => {
            match arg {
                CodeArg::Chain(chain) => {
                    validate_datatypes(chain, data, sc, dc, expect_type, lang, format, false);
                }
                CodeArg::Literal(token) => {
                    if token.as_str().starts_with('(') && token.as_str().contains(')') {
                        // These unwraps are safe because of the checks in the if condition
                        let dtype =
                            token.as_str().split(')').next().unwrap().strip_prefix('(').unwrap();
                        if dtype == "hex" {
                            if expect_type != Datatype::Unknown && expect_type != Datatype::int32 {
                                let msg = format!("expected {expect_type}, got {dtype}");
                                warn(ErrorKey::Datafunctions).msg(msg).loc(token).push();
                            }
                        } else if let Ok(dtype) = Datatype::from_str(dtype) {
                            if expect_type != Datatype::Unknown && expect_type != dtype {
                                let msg = format!("expected {expect_type}, got {dtype}");
                                warn(ErrorKey::Datafunctions).msg(msg).loc(token).push();
                            }
                        } else {
                            let msg = format!("unrecognized datatype {dtype}");
                            warn(ErrorKey::Datafunctions).msg(msg).loc(token).push();
                        }
                    } else if expect_type != Datatype::Unknown && expect_type != Datatype::CString {
                        let msg = format!("expected {expect_type}, got CString");
                        warn(ErrorKey::Datafunctions).msg(msg).loc(token).push();
                    }
                }
            }
        }
        Arg::IType(itype) => match arg {
            CodeArg::Chain(chain) => {
                validate_datatypes(chain, data, sc, dc, Datatype::CString, lang, format, false);
            }
            CodeArg::Literal(token) => {
                data.verify_exists(itype, token);
            }
        },
        Arg::Choice(choices) => match arg {
            CodeArg::Chain(chain) => {
                validate_datatypes(chain, data, sc, dc, Datatype::CString, lang, format, false);
            }
            CodeArg::Literal(token) => {
                if !choices.contains(&token.as_str()) {
                    let msg = format!("expected one of {}", choices.join(", "));
                    err(ErrorKey::Choice).weak().msg(msg).loc(token).push();
                }
            }
        },
    }
}

/// Validate the formatting code after the `|` in a [ ] expression.
///
/// The game reads it one character at a time. Digits, `%`, `=`, `+` and so on affect how numbers are
/// shown. A letter without its own meaning applies the text format with that name. Other characters
/// are ignored.
pub fn validate_format_suffix(format: &Token, data: &Everything) {
    /// The letters that have a meaning of their own.
    const SPECIAL: &[u8] = b"DdKkOUlq";

    if format.as_str().trim().is_empty() {
        let msg = "empty formatting code after `|`";
        let info = "the game does not accept the [ ] expression";
        warn(ErrorKey::Datafunctions).msg(msg).info(info).loc(format).push();
        return;
    }
    for c in format.as_str().bytes() {
        if c.is_ascii_alphabetic() && !SPECIAL.contains(&c) && !data.gui.textformat_letter_exists(c)
        {
            let msg = format!("text format `{}` is not defined", char::from(c));
            warn(ErrorKey::MissingItem).weak().msg(msg).loc(format).push();
        }
    }
}

/// Validate a datafunction chain, which is the stuff between [ ] in localization.
/// * `chain` is the parsed datafunction structure.
/// * `sc` is a `ScopeContext` used to evaluate scope references in the datafunctions.
///   If nothing is known about the scope, just pass an empty `ScopeContext` with `set_strict_types(false)`.
/// * `expect_type` is the datatype that should be returned by this chain, can be `Datatype::Unknown` in many cases.
/// * `lang` is set to a specific language if `Custom` references in this chain only need to be defined for one language.
///   It can just be `None` otherwise.
/// * `format` is the formatting code given after `|` in the datatype expression.
/// * `expect_promote` is true iff the chain is expected to end on a promote rather than on a function.
///   Promotes and functions are very similar but they are defined separately in the datafunction tables
///   and usually only a function can end a chain.
#[allow(clippy::too_many_arguments)] // Can't really cut anything
pub fn validate_datatypes(
    chain: &CodeChain,
    data: &Everything,
    sc: &mut ScopeContext,
    dc: &DataContext,
    expect_type: Datatype,
    lang: Option<Language>,
    format: Option<&Token>,
    expect_promote: bool,
) -> Datatype {
    let mut curtype = Datatype::Unknown;
    // Set if the object so far is known to be const.
    let mut const_from: Option<ConstSource> = None;
    let mut codes = Cow::from(&chain.codes[..]);
    let mut macro_count = 0;
    // Have to loop with `while` instead of `for` because the array can mutate during the loop because of macro substitution
    let mut i = 0;
    while i < codes.len() {
        while let Some(binding) = data.data_bindings.get(codes[i].name.as_str()) {
            if let Some(replacement) = binding.replace(&codes[i]) {
                macro_count += 1;
                if macro_count > 255 {
                    let msg = format!("substituted data bindings {macro_count} times, giving up");
                    err(ErrorKey::Macro).msg(msg).loc(&codes[i].name).push();
                    return Datatype::Unknown;
                }
                codes.to_mut().splice(i..=i, replacement.codes);
            } else {
                return Datatype::Unknown;
            }
        }

        let code = &codes[i];
        let is_first = i == 0;
        let is_last = i == codes.len() - 1;
        let mut args = Args::Args(&[]);
        let mut rtype = Datatype::Unknown;

        if code.name.is("") {
            // TODO: verify if the game engine is okay with this
            warn(ErrorKey::Datafunctions).msg("empty fragment").loc(&code.name).push();
            return Datatype::Unknown;
        }

        let lookup_gf = lookup_global_function(code.name.as_str());
        let lookup_gp = lookup_global_promote(code.name.as_str());
        let lookup_f = lookup_function(code.name.as_str(), curtype);
        let lookup_p = lookup_promote(code.name.as_str(), curtype);

        let gf_found = lookup_gf.is_some();
        let gp_found = lookup_gp.is_some();
        let f_found = !matches!(lookup_f, LookupResult::NotFound);
        let p_found = !matches!(lookup_p, LookupResult::NotFound);

        let mut found = false;

        if is_first && is_last && !expect_promote {
            if let Some((xargs, xrtype)) = lookup_gf {
                found = true;
                args = xargs;
                rtype = xrtype;
            }
        } else if is_first && (!is_last || expect_promote) {
            if let Some((xargs, xrtype)) = lookup_gp {
                found = true;
                args = xargs;
                rtype = xrtype;
            }
        } else if !is_first && (!is_last || expect_promote) {
            match lookup_p {
                LookupResult::Found(xargs, xrtype) => {
                    found = true;
                    args = xargs;
                    rtype = xrtype;
                }
                LookupResult::WrongType => {
                    let msg = format!("{} cannot follow a {curtype} promote", code.name);
                    warn(ErrorKey::Datafunctions).msg(msg).loc(&code.name).push();
                    return Datatype::Unknown;
                }
                LookupResult::NotFound => (),
            }
        } else if !is_first && is_last && !expect_promote {
            match lookup_f {
                LookupResult::Found(xargs, xrtype) => {
                    found = true;
                    args = xargs;
                    rtype = xrtype;
                }
                LookupResult::WrongType => {
                    let msg = format!("{} cannot follow a {curtype} promote", code.name);
                    warn(ErrorKey::Datafunctions).msg(msg).loc(&code.name).push();
                    return Datatype::Unknown;
                }
                LookupResult::NotFound => (),
            }
        }

        if !found {
            // Properly reporting these errors is tricky because `code.name`
            // might be found in any or all of the functions and promotes tables.
            if is_first && (p_found || f_found) && !gp_found && !gf_found {
                let msg = format!("{} cannot be the first in a chain", code.name);
                warn(ErrorKey::Datafunctions).msg(msg).loc(&code.name).push();
                return Datatype::Unknown;
            }
            if is_last && (gp_found || p_found) && !gf_found && !f_found && !expect_promote {
                let msg = format!("{} cannot be last in a chain", code.name);
                warn(ErrorKey::Datafunctions).msg(msg).loc(&code.name).push();
                return Datatype::Unknown;
            }
            if expect_promote && (gf_found || f_found) {
                let msg = format!("{} cannot be used in this field", code.name);
                warn(ErrorKey::Datafunctions).msg(msg).loc(&code.name).push();
                return Datatype::Unknown;
            }
            if !is_first && (gp_found || gf_found) && !p_found && !f_found {
                let msg = format!("{} must be the first in a chain", code.name);
                warn(ErrorKey::Datafunctions).msg(msg).loc(&code.name).push();
                return Datatype::Unknown;
            }
            if !is_last && (gf_found || f_found) && !gp_found && !p_found {
                let msg = format!("{} must be last in the chain", code.name);
                warn(ErrorKey::Datafunctions).msg(msg).loc(&code.name).push();
                return Datatype::Unknown;
            }
            // A catch-all condition if none of the above match
            if gp_found || gf_found || p_found || f_found {
                let msg = format!("{} is improperly used here", code.name);
                warn(ErrorKey::Datafunctions).msg(msg).loc(&code.name).push();
                return Datatype::Unknown;
            }
        }

        // Vic3 allows the three-letter country codes to be used unadorned as datatypes.
        if !found && is_first && data.item_exists(Item::Country, code.name.as_str()) {
            found = true;
            args = Args::Args(&[]);
            rtype = Datatype::Vic3(Vic3Datatype::Country);
        }

        // In vic3, game concepts are unadorned, like [concept_ideology]
        // Each concept also generates a [concept_ideology_desc]
        if !found && is_first && is_last && code.name.as_str().starts_with("concept_") {
            found = true;
            if let Some(concept) = code.name.as_str().strip_suffix("_desc") {
                data.verify_exists_implied(Item::GameConcept, concept, &code.name);
            } else {
                data.verify_exists(Item::GameConcept, &code.name);
            }
            args = Args::Args(&[]);
            rtype = Datatype::CString;
        }

        // See if it's a passed-in scope.
        // It may still be a passed-in scope even if this check doesn't pass, because sc might be a non-strict scope
        // where the scope names are not known. That's handled heuristically below.
        if !found
            && is_first
            && let Some(scopes) = sc.is_name_defined(code.name.text(), data)
        {
            found = true;
            args = Args::Args(&[]);
            rtype = datatype_from_scopes(scopes);
        }

        // If `code.name` is not found yet, then it can be some passed-in scope we don't know about.
        // Unfortunately we don't have a complete list of those, so accept any id that starts
        // with a lowercase letter or a number. This is not a foolproof check though.
        // TODO: it's in theory possible to build a complete list of possible scope variable names
        let first_char = code.name.as_str().chars().next().unwrap();
        if !found
            && is_first
            && !sc.is_strict()
            && (first_char.is_lowercase() || first_char.is_ascii_digit())
        {
            found = true;
            args = Args::Args(&[]);
            // TODO: this could in theory be reduced to just the scope types.
            // That would be valuable for checks because it will find
            // the common mistake of using .Var directly after one.
            rtype = Datatype::Unknown;
        }

        // If it's still not found, warn and exit.
        if !found {
            // TODO: If there is a Custom of the same name, suggest that
            let msg = format!("unknown datafunction {}", code.name);
            if let Some(alternative) = lookup_alternative(code.name.as_str()) {
                let info = format!("did you mean {alternative}?");
                warn(ErrorKey::Datafunctions).msg(msg).info(info).loc(&code.name).push();
            } else {
                warn(ErrorKey::Datafunctions).msg(msg).loc(&code.name).push();
            }
            return Datatype::Unknown;
        }

        // This `if let` skips this check if args is `Args::Unknown`
        if let Args::Args(a) = args
            && a.len() != code.arguments.len()
        {
            let msg = format!(
                "{} takes {} arguments but was given {} here",
                code.name,
                a.len(),
                code.arguments.len()
            );
            warn(ErrorKey::Datafunctions).msg(msg).loc(&code.name).push();
            return Datatype::Unknown;
        }

        // TODO: handle the case where there is a previous `datacontext = [GetScriptedGui(...)]`
        if is_first {
            let name = if code.name.is("GetScriptedGui") {
                // Get the name from GetScriptedGui('name')
                if let Some(CodeArg::Literal(name)) = code.arguments.first() {
                    Some(name)
                } else {
                    None
                }
            } else if code.name.is("ScriptedGui") {
                // Get the name from a previously declared datacontext property
                dc.sgui_name()
            } else {
                None
            };
            if let Some(name) = name {
                // Get the operation on the scriptedgui ScriptedGui.Execute(...) or similar.
                if let Some(code) = codes.get(1)
                    && let Some((key, block, kind)) =
                        data.get_item::<ScriptedGui>(Item::ScriptedGui, name.as_str())
                {
                    kind.validate_guicall(key, block, data, sc, dc, code);
                }
            }
        }

        if code.name.is("GetCustom")
            && code.arguments.len() == 1
            && let CodeArg::Literal(ref token) = code.arguments[0]
        {
            if let Some(scopes) = scope_from_datatype(curtype) {
                validate_custom(token, data, scopes, lang);
            } else if curtype == Datatype::Unknown
                || curtype == Datatype::AnyScope
                || curtype == Datatype::TopScope
            {
                // TODO: is a TopScope even valid to pass to .GetCustom? verify
                validate_custom(token, data, Scopes::all(), lang);
            }
        }

        // TODO: handle GetDefineAtIndex too. No examples in vanilla.
        if code.name.is("GetDefine")
            && code.arguments.len() == 2
            && let CodeArg::Literal(ref token1) = code.arguments[0]
            && let CodeArg::Literal(ref token2) = code.arguments[1]
        {
            let key = format!("{token1}|{token2}");
            if data.defines.get_bv(&key).is_none() {
                let msg = format!("{key} not defined in common/defines/");
                err(ErrorKey::MissingItem).msg(msg).loc(token2).push();
            } else if let Some(dtype) =
                crate::vic3::tables::datafunctions::DEFINE_TYPES_MAP.get(key.as_str())
            {
                rtype = *dtype;
            }
        }

        for arg in &code.arguments {
            if let CodeArg::Literal(token) = arg {
                data.variables.mark_mentioned(token);
            }
        }
        if code.arguments.len() == 1
            && let CodeArg::Literal(ref token) = code.arguments[0]
        {
            if code.name.is("Var") || code.name.is("GetVariable") {
                data.verify_variable_exists(VarKind::Variable, token);
            } else if code.name.is("GetGlobalVariable") {
                data.verify_variable_exists(VarKind::GlobalVariable, token);
            }
        }

        // TODO: vic3 docs say that `Localize` can take a `CustomLocalization` as well
        if code.name.is("Localize")
            && code.arguments.len() == 1
            && let CodeArg::Literal(ref token) = code.arguments[0]
        {
            // The is_ascii check is to weed out some localizations (looking at you, Russian)
            // that do a lot of Localize on already localized strings. There's no reason for
            // it, but I guess it makes them happy.
            if token.as_str().is_ascii() {
                data.localization.verify_exists_lang(token, lang);
            }
        }

        if let Args::Args(a) = args {
            for (i, arg) in a.iter().enumerate() {
                // Handle |E that contain a SelectLocalization that chooses between two gameconcepts
                if code.name.is("SelectLocalization")
                    && i > 0
                    && let CodeArg::Chain(chain) = &code.arguments[i]
                    && chain.codes.len() == 1
                    && chain.codes[0].arguments.is_empty()
                    && data.item_exists(Item::GameConcept, chain.codes[0].name.as_str())
                {
                    continue;
                }
                validate_argument(&code.arguments[i], data, sc, dc, *arg, lang, format);
                if let Arg::DType(dtype) = *arg
                    && let CodeArg::Chain(chain) = &code.arguments[i]
                {
                    validate_argument_constness(&code.name, curtype, i, dtype, chain, data);
                }
            }
        }

        // `SCOPE.sCountry('name')` and the like become empty text if `scope:name` is not set.
        if lang.is_some()
            && i == 1
            && codes[0].name.is("SCOPE")
            && (code.name.starts_with("s") || code.name.starts_with("gs"))
            && code.arguments.len() == 1
            && let CodeArg::Literal(ref name) = code.arguments[0]
        {
            sc.expect_scope_in_text(name);
        }

        // `X.ScriptValue('name')` evaluates the script value in the scope context built by X.
        // When X fully determines that context, check the script value's scope requirements.
        if found
            && !is_first
            && (code.name.is("ScriptValue") || code.name.is("GetScriptValueDesc"))
            && code.arguments.len() == 1
            && let CodeArg::Literal(ref token) = code.arguments[0]
            && let Some(mut sv_sc) = scope_context_from_chain(&codes[..i], data, sc, dc)
        {
            data.script_values.validate_call(token, data, &mut sv_sc);
        }

        const_from = validate_constness(&code.name, curtype, is_first, const_from.as_ref());
        curtype = rtype;

        if is_last
            && curtype != Datatype::Unknown
            && expect_type != Datatype::Unknown
            && curtype != expect_type
        {
            if expect_type == Datatype::AnyScope {
                if scope_from_datatype(curtype).is_none() {
                    let msg =
                        format!("{} returns {curtype} but a scope type is needed here", code.name);
                    warn(ErrorKey::Datafunctions).msg(msg).loc(&code.name).push();
                    return Datatype::Unknown;
                }
            } else {
                let msg =
                    format!("{} returns {curtype} but a {expect_type} is needed here", code.name);
                warn(ErrorKey::Datafunctions).msg(msg).loc(&code.name).push();
                return Datatype::Unknown;
            }
        }

        i += 1;
    }
    curtype
}

/// The promote that returned a const object.
struct ConstSource {
    name: Token,
    /// A promote that returns a mutable object instead.
    mutable_version: Option<String>,
}

/// Check that `name` can be used if the object of type `ltype` before it is const.
/// Returns where the constness comes from if the result of `name` is const too.
fn validate_constness(
    name: &Token,
    ltype: Datatype,
    is_first: bool,
    const_from: Option<&ConstSource>,
) -> Option<ConstSource> {
    use crate::vic3::tables::datafunctions::{
        KEEPS_CONST_SET, NEEDS_MUTABLE_SET, RETURNS_CONST_SET,
    };

    if ltype == Datatype::Unknown && !is_first {
        return None;
    }
    let key = (name.as_str(), ltype);
    let exists = |name: &str| {
        if is_first {
            lookup_global_promote(name).is_some()
        } else {
            matches!(lookup_promote(name, ltype), LookupResult::Found(_, _))
                || matches!(lookup_function(name, ltype), LookupResult::Found(_, _))
        }
    };

    if let Some(source) = const_from
        && NEEDS_MUTABLE_SET.contains(&key)
    {
        let const_version = if name.is("AccessSelf") {
            Some("Self".to_owned())
        } else {
            name.as_str().strip_prefix("Access").map(|rest| format!("Get{rest}"))
        }
        .filter(|alt| exists(alt) && !NEEDS_MUTABLE_SET.contains(&(alt.as_str(), ltype)));
        let info = match (const_version, &source.mutable_version) {
            (Some(alt), _) => format!("use {alt} instead"),
            (None, Some(alt)) => format!("use {alt} instead of {}", source.name),
            (None, None) => String::new(),
        };
        let msg = format!("{name} does not work on a read-only {ltype}");
        warn(ErrorKey::Datafunctions)
            .msg(msg)
            .info(info)
            .loc(name)
            .loc_msg(&source.name, "this returns a read-only object")
            .push();
        return None;
    }

    let is_const = RETURNS_CONST_SET.contains(&key)
        || (const_from.is_some() && KEEPS_CONST_SET.contains(&key));
    is_const.then(|| {
        let mutable_version = name
            .as_str()
            .strip_prefix("Get")
            .map(|rest| format!("Access{rest}"))
            .filter(|alt| const_from.is_none() && exists(alt))
            .filter(|alt| !RETURNS_CONST_SET.contains(&(alt.as_str(), ltype)));
        ConstSource { name: name.clone(), mutable_version }
    })
}

/// Check that the argument `chain` is const or mutable, whichever the promote or function `name` needs.
/// * `ltype` is the type that `name` is used on, or `Unknown` if it is first in its chain.
/// * `argnr` is the position of the argument, counting from 0.
/// * `expect_type` is the type that the argument should have. Other types are reported elsewhere.
fn validate_argument_constness(
    name: &Token,
    ltype: Datatype,
    argnr: usize,
    expect_type: Datatype,
    chain: &CodeChain,
    data: &Everything,
) {
    use crate::vic3::tables::datafunctions::{CONST_ARGS_SET, MUTABLE_ARGS_SET, RETURNS_CONST_SET};

    let key = (name.as_str(), ltype, argnr);
    let needs_const = CONST_ARGS_SET.contains(&key);
    if !needs_const && !MUTABLE_ARGS_SET.contains(&key) {
        return;
    }

    let codes = substitute_bindings(chain, data);
    let Some((last, rest)) = codes.split_last() else { return };
    let owner = promotes_type(rest, data);
    let result_type = |name: &str| {
        if rest.is_empty() {
            lookup_global_function(name).map(|(_, rtype)| rtype)
        } else if let LookupResult::Found(_, rtype) = lookup_function(name, owner) {
            Some(rtype)
        } else {
            None
        }
    };
    if !rest.is_empty() && owner == Datatype::Unknown
        || result_type(last.name.as_str()) != Some(expect_type)
    {
        return;
    }

    let returns_const = |name: &str| RETURNS_CONST_SET.contains(&(name, owner));
    let last_name = last.name.as_str();
    let is_const = if last_name == "Self" || returns_const(last_name) {
        true
    } else if last_name.starts_with("Access") {
        false
    } else {
        // It's not known.
        return;
    };
    if is_const == needs_const {
        return;
    }

    let alternative = if last_name == "Self" {
        // `AccessSelf` does not work on a const object.
        let owner_is_const = rest.split_last().is_none_or(|(code, rest)| {
            RETURNS_CONST_SET.contains(&(code.name.as_str(), promotes_type(rest, data)))
        });
        (!owner_is_const).then(|| "AccessSelf".to_owned())
    } else if last_name == "AccessSelf" {
        Some("Self".to_owned())
    } else if is_const {
        last_name
            .strip_prefix("Get")
            .map(|rest| format!("Access{rest}"))
            .filter(|alt| result_type(alt) == Some(expect_type) && !returns_const(alt))
    } else {
        last_name
            .strip_prefix("Access")
            .map(|rest| format!("Get{rest}"))
            .filter(|alt| result_type(alt) == Some(expect_type) && returns_const(alt))
    };
    let msg = if needs_const {
        format!("{name} needs a read-only {expect_type}, but {last_name} returns a modifiable one")
    } else {
        format!("{name} needs a modifiable {expect_type}, but {last_name} returns a read-only one")
    };
    let info = alternative.map_or_else(String::new, |alt| format!("use {alt} instead"));
    warn(ErrorKey::Datafunctions).msg(msg).info(info).loc(&last.name).push();
}

/// Return the codes in `chain`, with the data binding macros substituted.
fn substitute_bindings<'a>(chain: &'a CodeChain, data: &Everything) -> Cow<'a, [Code]> {
    let mut codes = Cow::from(&chain.codes[..]);
    let mut macro_count = 0;
    let mut i = 0;
    while i < codes.len() {
        if macro_count < 255
            && let Some(binding) = data.data_bindings.get(codes[i].name.as_str())
            && let Some(replacement) = binding.replace(&codes[i])
        {
            macro_count += 1;
            codes.to_mut().splice(i..=i, replacement.codes);
        } else {
            i += 1;
        }
    }
    codes
}

/// Return the type of a series of promotes, without validating them.
fn promotes_type(codes: &[Code], data: &Everything) -> Datatype {
    let Some((first, rest)) = codes.split_first() else { return Datatype::Unknown };
    let mut curtype = if let Some((_, rtype)) = lookup_global_promote(first.name.as_str()) {
        rtype
    } else if data.item_exists(Item::Country, first.name.as_str()) {
        Datatype::Vic3(Vic3Datatype::Country)
    } else {
        return Datatype::Unknown;
    };
    for code in rest {
        curtype = match lookup_promote(code.name.as_str(), curtype) {
            LookupResult::Found(_, rtype) if curtype != Datatype::Unknown => rtype,
            _ => return Datatype::Unknown,
        };
    }
    curtype
}

/// Return the type of a chain that ends in a promote, without validating it.
pub fn chain_type(chain: &CodeChain, data: &Everything) -> Datatype {
    promotes_type(&substitute_bindings(chain, data), data)
}

/// Return which function the items in a `datamodel` come from, and the type it is a function of.
/// The type is `Unknown` for global functions. Returns `None` if the type can't be determined.
pub fn datamodel_source(chain: &CodeChain, data: &Everything) -> Option<(Datatype, Token)> {
    let codes = substitute_bindings(chain, data);
    let (last, rest) = codes.split_last()?;
    // Functions like `DataModelFirst(datamodel, count)` return a part of another datamodel.
    if last.name.starts_with("DataModel") {
        return last.arguments.iter().find_map(|arg| match arg {
            CodeArg::Chain(chain) => datamodel_source(chain, data),
            CodeArg::Literal(_) => None,
        });
    }
    if rest.is_empty() {
        return Some((Datatype::Unknown, last.name.clone()));
    }
    let owner = promotes_type(rest, data);
    (owner != Datatype::Unknown).then(|| (owner, last.name.clone()))
}

/// Add the types that `chain` takes from the gui context to `uses`.
pub fn context_uses(chain: &CodeChain, data: &Everything, uses: &mut Vec<(Datatype, Token)>) {
    use crate::vic3::tables::datafunctions::{GLOBAL_FUNCTIONS_MAP, GLOBAL_PROMOTES_MAP};

    let codes = substitute_bindings(chain, data);
    if let Some(first) = codes.first()
        && !GLOBAL_PROMOTES_MAP.contains_key(first.name.as_str())
        && !GLOBAL_FUNCTIONS_MAP.contains_key(first.name.as_str())
        && let Ok(dtype) = Datatype::from_str(first.name.as_str())
    {
        uses.push((dtype, first.name.clone()));
    }
    for arg in codes.iter().flat_map(|code| &code.arguments) {
        if let CodeArg::Chain(chain) = arg {
            context_uses(chain, data, uses);
        }
    }
}

fn lookup_global_promote(lookup_name: &str) -> Option<(Args, Datatype)> {
    let global_promotes_map = &crate::vic3::tables::datafunctions::GLOBAL_PROMOTES_MAP;

    if let result @ Some(_) = global_promotes_map.get(lookup_name).copied() {
        return result;
    }

    // Datatypes can be used directly as global promotes, taking their value from the gui context.
    if let Ok(dtype) = Datatype::from_str(lookup_name) {
        return Some((Args::Args(&[]), dtype));
    }

    None
}

fn lookup_global_function(lookup_name: &str) -> Option<(Args, Datatype)> {
    let global_functions_map = &crate::vic3::tables::datafunctions::GLOBAL_FUNCTIONS_MAP;
    global_functions_map.get(lookup_name).copied()
}

fn lookup_promote_or_function(ltype: Datatype, vec: &[(Datatype, Args, Datatype)]) -> LookupResult {
    let mut possible_args = None;
    let mut possible_rtype = None;

    for (intype, args, rtype) in vec.iter().copied() {
        if ltype == Datatype::Unknown {
            if possible_rtype.is_none() {
                possible_args = Some(args);
                possible_rtype = Some(rtype);
            } else {
                if possible_rtype != Some(rtype) {
                    possible_rtype = Some(Datatype::Unknown);
                }
                if possible_args != Some(args) {
                    possible_args = Some(Args::Unknown);
                }
            }
        } else if ltype == intype {
            return LookupResult::Found(args, rtype);
        }
    }

    if ltype == Datatype::Unknown {
        LookupResult::Found(possible_args.unwrap(), possible_rtype.unwrap())
    } else {
        // If it was the right type, it would already have been returned as `Found`, above.
        LookupResult::WrongType
    }
}

fn lookup_promote(lookup_name: &str, ltype: Datatype) -> LookupResult {
    let promotes_map = &crate::vic3::tables::datafunctions::PROMOTES_MAP;

    promotes_map
        .get(lookup_name)
        .map_or(LookupResult::NotFound, |x| lookup_promote_or_function(ltype, x))
}

fn lookup_function(lookup_name: &str, ltype: Datatype) -> LookupResult {
    let functions_map = &crate::vic3::tables::datafunctions::FUNCTIONS_MAP;

    functions_map
        .get(lookup_name)
        .map_or(LookupResult::NotFound, |x| lookup_promote_or_function(ltype, x))
}

/// Find an alternative datafunction to suggest when `lookup_name` has not been found.
/// This is a fairly expensive lookup.
/// Currently it only looks for different-case variants.
// TODO: make it consider misspellings as well
fn lookup_alternative(lookup_name: &str) -> Option<&'static str> {
    let lowercase_datatypes = &crate::vic3::tables::datafunctions::LOWERCASE_DATATYPES_MAP;

    lowercase_datatypes.get(&lookup_name.to_ascii_lowercase()).copied()
}

fn datatype_and_scope_map() -> &'static LazyLock<BiTigerHashMap<Datatype, Scopes>> {
    &crate::vic3::tables::datafunctions::DATATYPE_AND_SCOPE_MAP
}

/// Return the scope type that best matches `dtype`, or `None` if there is no match.
/// Nearly every scope type has a matching datatype, but there are far more datatypes than scope types.
pub fn scope_from_datatype(dtype: Datatype) -> Option<Scopes> {
    datatype_and_scope_map().get_by_left(&dtype).copied()
}

/// Return the datatype that best matches `scopes`, or `Datatype::Unknown` if there is no match.
/// Nearly every scope type has a matching datatype, but there are far more datatypes than scope types.
/// Note that only `Scopes` values that are narrowed down to a single scope type can be matched.
fn datatype_from_scopes(scopes: Scopes) -> Datatype {
    datatype_and_scope_map().get_by_right(&scopes).copied().unwrap_or(Datatype::Unknown)
}
