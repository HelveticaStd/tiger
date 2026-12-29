//! Completes, highlights and describes datafunction expressions such as `[GetPlayer.GetName|v]`.
//!
//! The expressions are being edited, so they can be incomplete. That's why this doesn't use the parser
//! for localization, which reports errors.

use std::path::Path;
use std::str::FromStr;

use tiger_tables::datatype::{Arg, Args, Datatype, FUNCTIONS_VIC3, PROMOTES_VIC3, Vic3Datatype};

use crate::index::completion::{Completion, Completions, limit};
use crate::index::highlight::{HighlightKind, Parts, symbol_kind};
use crate::index::{Index, Symbol, SymbolInfo};
use crate::item::Item;
use crate::variables::VarKind;
use crate::vic3::tables::datafunctions::{
    CONST_ARGS_SET, FUNCTIONS_MAP, GLOBAL_FUNCTIONS_MAP, GLOBAL_PROMOTES_MAP, ITEM_TYPES_MAP,
    MUTABLE_ARGS_SET, NEEDS_MUTABLE_SET, PROMOTES_MAP, RETURNS_CONST_SET,
};
use crate::vic3::tables::defines::DEFINES_MAP;

/// Don't describe more functions than this, if the type that the function is used on is not known.
const MAX_SIGNATURES: usize = 5;

/// Can this file have datafunction expressions?
pub(super) fn has_expressions(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "gui" || ext == "yml")
}

/// A function call that has an argument at the current place.
#[derive(Clone, Debug)]
struct Call<'a> {
    name: &'a str,
    owner: Option<Datatype>,
    /// The arguments before this one, with `None` for the ones that are not a literal.
    earlier: Vec<Option<&'a str>>,
}

#[derive(Debug)]
enum PartKind<'a> {
    /// The name of a promote or function. `owner` is the type that it's used on, or `None` if it's at
    /// the start of a chain. `is_step` is true if something is used on its result.
    Name { owner: Option<Datatype>, is_step: bool },
    /// The text between single quotes
    Literal(Option<Call<'a>>),
    /// The formatting code after `|`
    Format,
}

#[derive(Debug)]
struct Part<'a> {
    /// The offset in bytes
    start: usize,
    text: &'a str,
    kind: PartKind<'a>,
}

/// The chain that is being read, inside an expression or an argument.
#[derive(Debug, Default)]
struct Chain<'a> {
    /// The call that this is an argument of.
    call: Option<Call<'a>>,
    owner: Option<Datatype>,
    /// The index of the name that was read last, and what it returns.
    name: Option<(usize, Datatype)>,
    literal: Option<&'a str>,
}

/// A promote or function.
#[derive(Clone, Copy, Debug)]
struct Signature<'a> {
    name: &'a str,
    owner: Option<Datatype>,
    args: Args,
    rtype: Datatype,
    is_promote: bool,
}

impl Signature<'_> {
    fn kind(&self) -> &'static str {
        if self.is_promote { "promote" } else { "function" }
    }

    fn describe(&self) -> String {
        let owner = self.owner.unwrap_or(Datatype::Unknown);
        let args = match self.args {
            Args::Unknown => "(...)".to_owned(),
            Args::Args([]) => String::new(),
            Args::Args(args) => {
                let args = args.iter().enumerate().map(|(i, arg)| {
                    let key = (self.name, owner, i);
                    let constness = if CONST_ARGS_SET.contains(&key) {
                        "read-only "
                    } else if MUTABLE_ARGS_SET.contains(&key) {
                        "modifiable "
                    } else {
                        ""
                    };
                    let arg = match arg {
                        Arg::DType(Datatype::Unknown) => "?".to_owned(),
                        Arg::DType(dtype) => dtype.to_string(),
                        Arg::IType(itype) => format!("'{itype}'"),
                        Arg::Choice(choices) => format!("'{}'", choices.join("' or '")),
                    };
                    format!("{constness}{arg}")
                });
                format!("({})", args.collect::<Vec<_>>().join(", "))
            }
        };
        let key = (self.name, owner);
        let rtype = if let Some(types) = ITEM_TYPES_MAP.get(&(owner, self.name)) {
            let types: Vec<_> = types.iter().map(Datatype::to_string).collect();
            format!("list of {}", types.join(" or "))
        } else if self.rtype == Datatype::Unknown {
            "?".to_owned()
        } else if RETURNS_CONST_SET.contains(&key) {
            format!("read-only {}", self.rtype)
        } else {
            self.rtype.to_string()
        };
        let prefix = self.owner.map_or_else(String::new, |owner| format!("{owner}."));
        let note = if NEEDS_MUTABLE_SET.contains(&key) {
            format!("\nOnly works on a modifiable {owner}")
        } else {
            String::new()
        };
        format!("{prefix}{}{args}: {rtype}{note}", self.name)
    }
}

/// Return the promotes and functions with this name. There is one for each type that has it, if
/// `owner` is `Unknown`.
fn lookup(name: &str, owner: Option<Datatype>) -> Vec<Signature<'_>> {
    let mut found: Vec<Signature> = Vec::new();
    let mut add = |signature: Signature<'static>| {
        // Many promotes are functions too. One of them can lack the return type.
        let same = found.iter_mut().find(|s| s.owner == signature.owner);
        match same {
            Some(same) if same.rtype == Datatype::Unknown => {
                *same = Signature { is_promote: same.is_promote, ..signature }
            }
            Some(_) => (),
            None => found.push(signature),
        }
    };
    if let Some(owner) = owner {
        for (map, is_promote) in [(&PROMOTES_MAP, true), (&FUNCTIONS_MAP, false)] {
            if let Some((&name, entries)) = map.get_key_value(name) {
                for &(from, args, rtype) in entries {
                    if owner == from || owner == Datatype::Unknown {
                        add(Signature { name, owner: Some(from), args, rtype, is_promote });
                    }
                }
            }
        }
    } else {
        for (map, is_promote) in [(&GLOBAL_PROMOTES_MAP, true), (&GLOBAL_FUNCTIONS_MAP, false)] {
            if let Some((&name, &(args, rtype))) = map.get_key_value(name) {
                add(Signature { name, owner: None, args, rtype, is_promote });
            }
        }
    }
    found
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Index {
    /// Return the type that a promote returns, or `Unknown`.
    fn promote_type(&self, name: &str, owner: Option<Datatype>) -> Datatype {
        let found = lookup(name, owner);
        if let Some(first) = found.first() {
            let is_same = found.iter().all(|signature| signature.rtype == first.rtype);
            return if is_same { first.rtype } else { Datatype::Unknown };
        }
        if owner.is_some() {
            return Datatype::Unknown;
        }
        // A type takes its value from the gui context, and country tags can be used directly.
        Datatype::from_str(name).unwrap_or_else(|_| {
            if self.is_defined(Symbol::Item(Item::Country), name) {
                Datatype::Vic3(Vic3Datatype::Country)
            } else {
                Datatype::Unknown
            }
        })
    }

    /// Split the expressions in `text` into parts. If the last expression ends where a name should
    /// be, then the last part is an empty name.
    fn expression_parts<'a>(&self, text: &'a str) -> Vec<Part<'a>> {
        let mut parts: Vec<Part> = Vec::new();
        // The chains that contain the current place, outermost first. It's empty outside of `[ ]`.
        let mut chains: Vec<Chain> = Vec::new();
        let mut offset = 0;
        while let Some(c) = text[offset..].chars().next() {
            let rest = &text[offset..];
            let mut length = c.len_utf8();
            let is_argument = chains.len() > 1;
            if let Some(chain) = chains.last_mut() {
                match c {
                    ']' => chains.clear(),
                    '|' => {
                        length = rest.find(']').unwrap_or(rest.len());
                        let kind = PartKind::Format;
                        parts.push(Part { start: offset + 1, text: &rest[1..length], kind });
                    }
                    '\'' => {
                        let literal = rest[1..].split('\'').next().unwrap_or_default();
                        length = (literal.len() + 2).min(rest.len());
                        chain.literal = Some(literal);
                        let kind = PartKind::Literal(chain.call.clone());
                        parts.push(Part { start: offset + 1, text: literal, kind });
                    }
                    '.' => {
                        let (index, dtype) = chain.name.take().unzip();
                        chain.owner = Some(dtype.unwrap_or(Datatype::Unknown));
                        if let Some(PartKind::Name { is_step, .. }) =
                            index.and_then(|i| parts.get_mut(i)).map(|part| &mut part.kind)
                        {
                            *is_step = true;
                        }
                    }
                    '(' => {
                        let call = chain.name.map(|(index, _)| Call {
                            name: parts[index].text,
                            owner: chain.owner,
                            earlier: Vec::new(),
                        });
                        chains.push(Chain { call, ..Chain::default() });
                    }
                    ')' if is_argument => {
                        chains.pop();
                    }
                    ',' => {
                        let mut call = chain.call.take();
                        if let Some(call) = &mut call {
                            call.earlier.push(chain.literal);
                        }
                        *chain = Chain { call, ..Chain::default() };
                    }
                    c if is_name_char(c) => {
                        length = rest.find(|c| !is_name_char(c)).unwrap_or(rest.len());
                        let name = &rest[..length];
                        chain.name = Some((parts.len(), self.promote_type(name, chain.owner)));
                        let kind = PartKind::Name { owner: chain.owner, is_step: false };
                        parts.push(Part { start: offset, text: name, kind });
                    }
                    _ => (),
                }
            } else if c == '[' {
                chains.push(Chain::default());
            }
            offset += length;
        }
        if let Some(chain) = chains.last()
            && chain.name.is_none()
            && chain.literal.is_none()
        {
            let kind = PartKind::Name { owner: chain.owner, is_step: false };
            parts.push(Part { start: text.len(), text: "", kind });
        }
        parts
    }

    /// Return the names that fit at the end of `typed`. Return `None` if that's not in an expression.
    pub(super) fn complete_expression(&self, typed: &str) -> Option<Completions<'_>> {
        let bracket = typed.rfind('[')?;
        if typed[bracket..].contains(']') {
            return None;
        }
        let mut found = Vec::new();
        let parts = self.expression_parts(typed);
        let Some(part) = parts.last().filter(|part| part.start + part.text.len() == typed.len())
        else {
            return Some(Completions { start: typed.chars().count(), items: found });
        };
        let (mut start, mut last) = (part.start, part.text);
        match &part.kind {
            PartKind::Name { owner, .. } => self.add_datafunctions(&mut found, *owner),
            PartKind::Literal(Some(call)) => self.add_literals(&mut found, call),
            PartKind::Literal(None) => (),
            PartKind::Format => {
                // Every character is a separate code.
                (start, last) = (typed.len(), "");
                self.add_symbols(&mut found, &[Symbol::Item(Item::TextFormat)]);
                found.retain(|item| item.name.len() == 1);
            }
        }
        Some(limit(found, typed[..start].chars().count(), last))
    }

    fn add_datafunctions<'a>(&'a self, found: &mut Vec<Completion<'a>>, owner: Option<Datatype>) {
        let mut add = |name: &'static str, owner, args, rtype, is_promote| {
            let signature = Signature { name, owner, args, rtype, is_promote };
            found.push(Completion {
                name: name.into(),
                kind: signature.kind().into(),
                text: None,
                signature: Some(signature.describe()),
            });
        };
        if let Some(owner) = owner {
            for (entries, is_promote) in [(PROMOTES_VIC3, true), (FUNCTIONS_VIC3, false)] {
                for &(name, from, args, rtype) in entries {
                    if from == owner {
                        add(name, Some(owner), args, rtype, is_promote);
                    }
                }
            }
            return;
        }
        for (map, is_promote) in [(&GLOBAL_PROMOTES_MAP, true), (&GLOBAL_FUNCTIONS_MAP, false)] {
            for (&name, &(args, rtype)) in map.iter() {
                add(name, None, args, rtype, is_promote);
            }
        }
        // The types that have functions. Their value comes from the gui context.
        let mut types: Vec<_> = FUNCTIONS_VIC3.iter().map(|&(_, owner, _, _)| owner).collect();
        types.sort_unstable_by_key(Datatype::to_string);
        types.dedup();
        found.extend(types.into_iter().filter(|t| matches!(t, Datatype::Vic3(_))).map(|dtype| {
            Completion {
                name: dtype.to_string().into(),
                kind: "datatype".into(),
                text: None,
                signature: None,
            }
        }));
        self.add_symbols(found, &[Symbol::Item(Item::GameConcept)]);
    }

    fn add_literals<'a>(&'a self, found: &mut Vec<Completion<'a>>, call: &Call) {
        let mut add = |name: &'static str, kind: &'static str| {
            found.push(Completion {
                name: name.into(),
                kind: kind.into(),
                text: None,
                signature: None,
            });
        };
        if call.name == "GetDefine" {
            for (group, name) in DEFINES_MAP.keys().filter_map(|key| key.split_once('|')) {
                match call.earlier[..] {
                    [] => add(group, "define group"),
                    [Some(earlier)] if earlier == group => add(name, "define"),
                    _ => (),
                }
            }
            return;
        }
        for signature in lookup(call.name, call.owner) {
            if let Args::Args(args) = signature.args
                && let Some(Arg::Choice(choices)) = args.get(call.earlier.len())
            {
                choices.iter().for_each(|choice| add(choice, "value"));
            }
        }
        self.add_symbols(found, &literal_symbols(call));
    }

    /// Describe the parts of the expressions in `text`. Unknown names are left out.
    pub(super) fn highlight_expressions(&self, text: &str) -> Parts {
        let describe = |part: &Part| match &part.kind {
            PartKind::Name { owner, is_step } => {
                let is_datatype = owner.is_none() && Datatype::from_str(part.text).is_ok();
                if !lookup(part.text, *owner).is_empty() {
                    Some(if *is_step { HighlightKind::Scope } else { HighlightKind::Builtin })
                } else if is_datatype || (owner.is_none() && self.is_named_directly(part.text)) {
                    Some(HighlightKind::Item)
                } else {
                    None
                }
            }
            PartKind::Literal(call) => {
                let symbols = call.as_ref().map(literal_symbols).unwrap_or_default();
                let symbol = symbols.into_iter().find(|&s| self.is_defined(s, part.text));
                Some(symbol.map_or(HighlightKind::Text, symbol_kind))
            }
            PartKind::Format => Some(HighlightKind::Control),
        };
        let parts = self.expression_parts(text);
        let parts = parts.iter().filter(|part| !part.text.is_empty());
        parts.filter_map(|part| Some((part.start, part.text.len(), describe(part)?))).collect()
    }

    /// Is this a game concept or country tag? Those can be used without a function.
    fn is_named_directly(&self, name: &str) -> bool {
        let concept = name.strip_suffix("_desc").unwrap_or(name);
        self.is_defined(Symbol::Item(Item::GameConcept), concept)
            || self.is_defined(Symbol::Item(Item::Country), name)
    }

    /// Describe the name at the end of `expression`, which starts at its `[`. The result is empty if
    /// it's not a promote, function or datatype.
    pub fn describe_expression(&self, expression: &str) -> Vec<SymbolInfo<'_>> {
        let parts = self.expression_parts(expression);
        let Some(Part { text: name, kind: PartKind::Name { owner, .. }, .. }) = parts.last() else {
            return Vec::new();
        };
        let info = |kind: &str, signature| SymbolInfo {
            kind: kind.to_owned(),
            name: (*name).to_owned(),
            text: None,
            value: None,
            signature,
            definitions: Vec::new(),
        };
        let found = lookup(name, *owner);
        if found.is_empty() && owner.is_none() && Datatype::from_str(name).is_ok() {
            return vec![info("datatype", None)];
        }
        let found = found.iter().take(MAX_SIGNATURES);
        found.map(|signature| info(signature.kind(), Some(signature.describe()))).collect()
    }
}

/// Return the kinds of names that a literal argument can be.
fn literal_symbols(call: &Call) -> Vec<Symbol> {
    match call.name {
        "Var" | "GetVariable" => return vec![Symbol::Variable(VarKind::Variable)],
        "GetGlobalVariable" => return vec![Symbol::Variable(VarKind::GlobalVariable)],
        "Localize" => return vec![Symbol::Item(Item::Localization)],
        "GetCustom" => return vec![Symbol::Item(Item::CustomLocalization)],
        _ => (),
    }
    let mut symbols = Vec::new();
    for signature in lookup(call.name, call.owner) {
        if let Args::Args(args) = signature.args
            && let Some(Arg::IType(itype)) = args.get(call.earlier.len())
            && !symbols.contains(&Symbol::Item(*itype))
        {
            symbols.push(Symbol::Item(*itype));
        }
    }
    symbols
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fileset::FileKind;
    use crate::index::IndexedFile;
    use crate::token::Loc;

    fn index() -> Index {
        let path = Path::new("/mod/gui/test.gui");
        let loc = Loc::for_file(path, FileKind::Mod, path);
        let mut index = Index::default();
        index.files.insert(loc.idx, IndexedFile { full: path.into(), local: path.into() });
        for (itype, name) in [
            (Item::ScriptedGui, "test_sgui"),
            (Item::TextFormat, "V"),
            (Item::TextFormat, "title"),
            (Item::Country, "GBR"),
        ] {
            index.define(Symbol::Item(itype), name.into(), loc);
        }
        index
    }

    /// Return the position and the names of the completions.
    fn complete(typed: &str) -> (usize, Vec<String>) {
        let index = index();
        let found = index.complete_expression(typed).unwrap();
        (found.start, found.items.into_iter().map(|item| item.name.into_owned()).collect())
    }

    fn has(typed: &str, name: &str) -> bool {
        complete(typed).1.iter().any(|found| found == name)
    }

    #[test]
    fn names_fit_the_type_before_them() {
        assert!(has("[GetPlayer.IsAtW", "IsAtWarWith"));
        assert!(has("[GBR.IsAtW", "IsAtWarWith"));
        assert!(!has("[GetPlayer.GetCapital.IsAtW", "IsAtWarWith"));
        assert!(!has("[IsAtW", "IsAtWarWith"));
        assert!(has("a [b] [Not(GetPlayer.IsAtWarWith(GetPl", "GetPlayer"));
        assert!(has("[Count", "Country"));
        assert_eq!(complete("é [GetPlayer.Is").0, 13);
        assert!(index().complete_expression("[GetPlayer] Get").is_none());
    }

    #[test]
    fn literals_fit_the_argument() {
        assert_eq!(complete("[GetScriptedGui('te"), (17, vec!["test_sgui".to_owned()]));
        assert!(has("[GetDefine('NA", "NAI"));
        assert!(has("[GetDefine('NAI', 'AI_CAPITULATE_BASE", "AI_CAPITULATE_BASE_VALUE"));
        assert!(!has("[GetDefine('NPops', 'AI_CAPITULATE_BASE", "AI_CAPITULATE_BASE_VALUE"));
        assert_eq!(complete("[GetPlayer.GetName|0"), (20, vec!["V".to_owned()]));
    }

    #[test]
    fn every_part_is_highlighted() {
        use HighlightKind::{Builtin, Control, Item, Scope, Text};
        let text = "x [Country.IsAtWarWith(GetPlayer.Self)|v] [Nonsense.GetName] ['a']";
        let found = index().highlight_expressions(text);
        let found: Vec<_> = found.iter().map(|&(i, len, kind)| (&text[i..i + len], kind)).collect();
        let expected = [
            ("Country", Item),
            ("IsAtWarWith", Builtin),
            ("GetPlayer", Scope),
            ("Self", Builtin),
            ("v", Control),
            ("GetName", Builtin),
            ("a", Text),
        ];
        assert_eq!(found, expected);
    }

    #[test]
    fn signatures_have_the_types() {
        let index = index();
        let describe = |text| {
            let found = index.describe_expression(text);
            found.into_iter().map(|info| info.signature.unwrap_or(info.kind)).collect::<Vec<_>>()
        };
        let expected = "Country.IsAtWarWith(read-only Country): bool";
        assert_eq!(describe("[GetPlayer.IsAtWarWith"), [expected]);
        assert_eq!(describe("[GetPlayer"), ["GetPlayer: read-only Country"]);
        assert_eq!(describe("[Country"), ["datatype"]);
        assert_eq!(describe("[GetPlayer.Nonsense"), Vec::<String>::new());
        assert_eq!(describe("[GetScriptedGui('GetPlayer"), Vec::<String>::new());
    }
}
