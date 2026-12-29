//! Finds out what is being typed, and converts tiger's suggestions to LSP completions.

use std::collections::BTreeSet;
use std::path::Path;

use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionList, CompletionTextEdit, Documentation,
    Position, Range, TextEdit,
};

use crate::check::{Completion, CompletionContext, Completions, OpenBlock};
use crate::definition::{checked_place, has_expressions, offset, open_expression};
use crate::script::{Token, TokenKind, Tokens};
use crate::shift::{Change, advance};

/// The word before the cursor.
#[derive(Debug, PartialEq, Eq)]
pub struct Typed {
    start: Position,
    text: String,
}

/// Return what tiger needs to know about the script before `position`. `checked` is the text that
/// tiger knows, if it's different. Return `None` if nothing can be completed there.
pub fn context<'a>(
    path: &'a Path,
    text: &'a str,
    checked: Option<&str>,
    position: Position,
) -> Option<(Typed, CompletionContext<'a>)> {
    let before = &text[..offset(text, position)];
    if has_expressions(path) {
        let line = before.rsplit('\n').next().unwrap_or_default();
        if let Some(typed) = open_expression(line).filter(|_| !line.trim_start().starts_with('#')) {
            let start = advance(Position::default(), &before[..before.len() - typed.len()]);
            let context = CompletionContext { path, blocks: Vec::new(), field: None, typed };
            return Some((Typed { start, text: typed.to_owned() }, context));
        }
    }
    // The format of localization files is different.
    if !path.extension().is_some_and(|ext| ext == "txt" || ext == "gui") {
        return None;
    }
    let cursor = Cursor::new(before)?;
    let change = checked.map(|checked| Change::between(text, checked));
    let blocks = cursor
        .blocks
        .iter()
        .map(|&(key, offset)| {
            let brace = advance(Position::default(), &text[..offset]);
            let brace = change.as_ref().map_or(Some(brace), |change| change.map(brace));
            let (line, column) = checked_place(path, checked.unwrap_or(text), brace);
            OpenBlock { key, line, column }
        })
        .collect();
    let start = advance(Position::default(), &text[..cursor.start]);
    let typed = Typed { start, text: cursor.typed.to_owned() };
    let context = CompletionContext { path, blocks, field: cursor.field, typed: cursor.typed };
    Some((typed, context))
}

/// If the word is a named scope such as `scope:target`, then return the names used in this file.
pub fn named_scopes(text: &str, typed: &Typed) -> Option<Completions> {
    let start = typed.text.rfind("scope:").map(|i| i + "scope:".len())?;
    let is_whole_prefix =
        typed.text[..start - "scope:".len()].chars().last().is_none_or(|c| c == '.');
    if !is_whole_prefix || typed.text[start..].contains('.') {
        return None;
    }
    let cursor = offset(text, typed.start);
    let mut names = BTreeSet::new();
    // Leave out the word that is being typed.
    for part in [&text[..cursor], &text[cursor + typed.text.len()..]] {
        for before in ["scope:", "save_scope_as", "save_temporary_scope_as"] {
            for (i, _) in part.match_indices(before) {
                let after = &part[i + before.len()..];
                let after = after.trim_start_matches([' ', '\t', '=']);
                let end = after.find(|c: char| !c.is_alphanumeric() && c != '_');
                names.insert(&after[..end.unwrap_or(after.len())]);
            }
        }
    }
    names.remove("");
    let item = |name: &str| Completion {
        name: name.to_owned(),
        kind: "named scope".to_owned(),
        text: None,
        signature: None,
    };
    let start = typed.text[..start].chars().count();
    Some(Completions { start, items: names.into_iter().map(item).collect() })
}

/// The items replace the whole word, because editors differ in whether a word can contain `:` and `.`.
/// Some editors only show the items that match the whole word.
pub fn completion_list(found: Completions, typed: &Typed) -> CompletionList {
    let mut kept: String = typed.text.chars().take(found.start).collect();
    let end = advance(typed.start, &typed.text);
    let mut start = typed.start;
    let part = typed.text[kept.len()..].to_lowercase();
    if typed.text.starts_with('[') {
        // Only replace the last chain of names in the expression.
        let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
        let chain = kept.trim_end_matches(is_word).len();
        start = advance(start, &kept[..chain]);
        kept.drain(..chain);
    }
    let range = Range::new(start, end);
    let items =
        found.items.into_iter().map(|item| completion_item(item, &kept, &part, range)).collect();
    // The order depends on what was typed, so the editor should ask again when that changes.
    CompletionList { is_incomplete: true, items }
}

/// `kept` is the part of the word before the name, and `part` is what was typed of the name, in
/// lowercase.
fn completion_item(item: Completion, kept: &str, part: &str, range: Range) -> CompletionItem {
    let Completion { name, kind, text, signature } = item;
    let word = format!("{kept}{name}");
    // Editors can match the typed letters anywhere in the name, so put the closest matches first.
    let rank = match name.to_lowercase().find(part) {
        Some(0) => 0,
        Some(_) => 1,
        None => 2,
    };
    let icon = match kind.as_str() {
        "effect" | "trigger" | "iterator" | "scripted effect" | "scripted trigger" | "promote"
        | "function" => CompletionItemKind::FUNCTION,
        "datatype" => CompletionItemKind::CLASS,
        "field" => CompletionItemKind::FIELD,
        "value" => CompletionItemKind::KEYWORD,
        "scope" | "named scope" => CompletionItemKind::REFERENCE,
        "localization" => CompletionItemKind::TEXT,
        kind if kind.contains("variable") => CompletionItemKind::VARIABLE,
        _ => CompletionItemKind::VALUE,
    };
    // The detail is shown on one line, so notes after the signature go in the documentation.
    let signature = signature.unwrap_or(kind);
    let (detail, note) = signature.split_once('\n').unwrap_or((&signature, ""));
    let text = text.or_else(|| (!note.is_empty()).then(|| note.to_owned()));
    CompletionItem {
        // Some editors insert the label instead of applying the edit, so it has to be the whole word.
        // An editor can show this instead of the label, if it's configured to.
        data: Some(name.clone().into()),
        label: word.clone(),
        kind: Some(icon),
        detail: Some(detail.to_owned()),
        documentation: text.map(|text| Documentation::String(text.replace("\\n", "\n"))),
        sort_text: Some(format!("{rank}{name}")),
        filter_text: Some(word.clone()),
        text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(range, word))),
        ..CompletionItem::default()
    }
}

/// What the text before the cursor means.
#[derive(Debug, Default)]
struct Cursor<'a> {
    /// The keys of the blocks that contain the cursor, and the offsets of their braces.
    blocks: Vec<(&'a str, usize)>,
    /// The key of the field, if the cursor is at its value.
    field: Option<&'a str>,
    typed: &'a str,
    /// The offset of `typed`.
    start: usize,
}

impl<'a> Cursor<'a> {
    /// Return `None` if the cursor is in a comment.
    fn new(before: &'a str) -> Option<Self> {
        let mut blocks = Vec::new();
        // The latest word that isn't a value, and whether there is an operator after it.
        let mut key = None;
        let mut is_value = false;
        let mut start = before.len();
        for Token { kind, offset, text } in Tokens::new(before) {
            let is_at_cursor = offset + text.len() == before.len();
            match kind {
                TokenKind::Comment if is_at_cursor => return None,
                TokenKind::Comment => (),
                TokenKind::Open => {
                    blocks.push((key.filter(|_| is_value).unwrap_or_default(), offset));
                    (key, is_value) = (None, false);
                }
                TokenKind::Close => {
                    blocks.pop();
                    (key, is_value) = (None, false);
                }
                TokenKind::Operator => is_value = key.is_some(),
                TokenKind::Word | TokenKind::Unfinished if is_at_cursor => start = offset,
                TokenKind::Word | TokenKind::Quoted | TokenKind::Unfinished => {
                    key = if is_value { None } else { Some(text) };
                    is_value = false;
                }
            }
        }
        let field = key.filter(|_| is_value);
        Some(Self { blocks, field, typed: &before[start..], start })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursor(before: &str) -> (Vec<&str>, Option<&str>, &str) {
        let Cursor { blocks, field, typed, .. } = Cursor::new(before).unwrap();
        (blocks.into_iter().map(|(key, _)| key).collect(), field, typed)
    }

    #[test]
    fn the_cursor_is_at_a_key_or_a_value() {
        assert_eq!(cursor("a = {\n\tb = yes\n\tc"), (vec!["a"], None, "c"));
        assert_eq!(cursor("a = {\n\tb = yes\n\tc ?= "), (vec!["a"], Some("c"), ""));
        assert_eq!(
            cursor("a = { b = { c = 1 } d = law_type:x"),
            (vec!["a"], Some("d"), "law_type:x")
        );
        assert_eq!(cursor("a = { { b >= \"c d"), (vec!["a", ""], Some("b"), "c d"));
        assert_eq!(cursor("a = { x y "), (vec!["a"], None, ""));
    }

    #[test]
    fn comments_and_strings_are_skipped() {
        assert_eq!(cursor("# {\na = \"{\"\nb = "), (vec![], Some("b"), ""));
        assert_eq!(cursor("a = \"{\nb").0.len(), 1);
        assert!(Cursor::new("a = b # c").is_none());
    }

    #[test]
    fn close_matches_come_first() {
        let rank = |name: &str| {
            let (name, kind) = (name.to_owned(), String::new());
            let item = Completion { name, kind, text: None, signature: None };
            completion_item(item, "root.", "cap", Range::default()).sort_text.unwrap()
        };
        assert!(rank("capital") < rank("a_capital"));
        assert!(rank("a_capital") < rank("a_c_a_p"));
    }

    #[test]
    fn the_last_chain_of_an_expression_is_replaced() {
        let text = "l_english:\n k: \"[A] [Not(GetPlayer.Is";
        let at = Position::new(1, 26);
        let (typed, context) = context(Path::new("/a.yml"), text, None, at).unwrap();
        assert_eq!(context.typed, "[Not(GetPlayer.Is");
        let (name, kind) = ("IsAtWar".to_owned(), "function".to_owned());
        let signature = Some("Country.IsAtWar: bool\nNote".to_owned());
        let items = vec![Completion { name, kind, text: None, signature }];
        let list = completion_list(Completions { start: 15, items }, &typed);
        let range = Range::new(Position::new(1, 14), at);
        let edit = TextEdit::new(range, "GetPlayer.IsAtWar".to_owned());
        assert_eq!(list.items[0].text_edit, Some(CompletionTextEdit::Edit(edit)));
        assert_eq!(list.items[0].detail.as_deref(), Some("Country.IsAtWar: bool"));
        let note = Documentation::String("Note".to_owned());
        assert_eq!(list.items[0].documentation, Some(note));
    }

    #[test]
    fn the_whole_word_is_replaced() {
        let text = "save_scope_as = one\nx = scope:two.a\ny = root.scope:t";
        let at = Position::new(2, 16);
        let (typed, context) = context(Path::new("/a.txt"), text, None, at).unwrap();
        assert_eq!(context.typed, "root.scope:t");
        let list = completion_list(named_scopes(text, &typed).unwrap(), &typed);
        let labels: Vec<_> = list.items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["root.scope:one", "root.scope:two"]);
        let expected = Range::new(Position::new(2, 4), at);
        let edit = TextEdit::new(expected, "root.scope:one".to_owned());
        assert_eq!(list.items[0].filter_text.as_deref(), Some("root.scope:one"));
        assert_eq!(list.items[0].data, Some("one".into()));
        assert_eq!(list.items[0].text_edit, Some(CompletionTextEdit::Edit(edit)));
    }
}
