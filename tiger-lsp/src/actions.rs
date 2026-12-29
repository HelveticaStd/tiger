//! Converts the fixes from tiger to LSP code actions.

use std::collections::HashMap;

use lsp_types::{
    CodeAction, CodeActionKind, Diagnostic, Position, Range, TextEdit, Uri, WorkspaceEdit,
};

use crate::check::Fix;
use crate::definition::offset;
use crate::script::{Token, TokenKind, Tokens};
use crate::shift::advance;

const INJECT: &str = "tiger-inject";

/// Return the fixes for the diagnostics that touch `range`. `text` is the contents of the file.
pub fn quick_fixes(
    uri: &Uri,
    text: &str,
    diagnostics: Vec<Diagnostic>,
    range: Range,
) -> Vec<CodeAction> {
    let text = text.trim_start_matches('\u{feff}');
    let mut fixes: Vec<(TextEdit, Vec<Diagnostic>)> = Vec::new();
    for diagnostic in diagnostics {
        if diagnostic.range.start > range.end || diagnostic.range.end < range.start {
            continue;
        }
        let fix = diagnostic.data.clone().and_then(|data| serde_json::from_value(data).ok());
        let Some(Fix::AnnotateInject(totals)) = fix else { continue };
        let Some(edit) = annotate_inject(text, diagnostic.range.start, &totals) else { continue };
        // The problems in one modifier block have the same fix.
        if let Some((_, solved)) = fixes.iter_mut().find(|(other, _)| *other == edit) {
            solved.push(diagnostic);
        } else {
            fixes.push((edit, vec![diagnostic]));
        }
    }
    fixes
        .into_iter()
        .map(|(edit, solved)| CodeAction {
            title: format!("Add the current totals to a `#{INJECT}` annotation"),
            kind: Some(CodeActionKind::QUICKFIX),
            diagnostics: Some(solved),
            edit: Some(WorkspaceEdit::new(HashMap::from([(uri.clone(), vec![edit])]))),
            is_preferred: Some(true),
            ..CodeAction::default()
        })
        .collect()
}

/// Annotate the modifier block that contains the modifier at `position`. Return `None` if the text
/// there is not one of the modifiers in `totals`.
fn annotate_inject(
    text: &str,
    position: Position,
    totals: &[(String, String)],
) -> Option<TextEdit> {
    let modifier = offset(text, position);
    let (key, annotation) = enclosing_block(text, modifier)?;
    let name = Tokens::new(&text[modifier..]).next()?.text;
    if !totals.iter().any(|(other, _)| other == name) {
        return None;
    }

    let listed: Vec<&str> = annotation
        .iter()
        .flat_map(|(_, values)| values.split(','))
        .filter_map(|value| Some(value.split_once('=')?.0.trim()))
        .collect();
    let missing: Vec<String> = totals
        .iter()
        .filter(|(name, _)| !listed.contains(&name.as_str()))
        .map(|(name, total)| format!("{name} = {total}"))
        .collect();
    if missing.is_empty() {
        return None;
    }
    let missing = missing.join(", ");

    if let Some((start, values)) = annotation {
        let values = values.trim_end();
        let separator = if values.is_empty() { "" } else { ", " };
        return Some(insertion(text, start + values.len(), format!("{separator}{missing}")));
    }
    let before = text[..key].rsplit('\n').next()?;
    let code = before.trim_start();
    let indent = &before[..before.len() - code.len()];
    // The annotation has to be on the line before the key, so split the line if necessary.
    let newline = if code.is_empty() { String::new() } else { format!("\n{indent}") };
    Some(insertion(text, key, format!("{newline}#{INJECT}({missing})\n{indent}")))
}

fn insertion(text: &str, offset: usize, new_text: String) -> TextEdit {
    let position = advance(Position::default(), &text[..offset]);
    TextEdit::new(Range::new(position, position), new_text)
}

/// An annotation's text between the parentheses, and the offset of that.
type Annotation<'a> = (usize, &'a str);

/// Return the offset of the key of the innermost block around `offset`, and the block's annotation.
fn enclosing_block(text: &str, offset: usize) -> Option<(usize, Option<Annotation<'_>>)> {
    let mut blocks = Vec::new();
    let mut key = None;
    let mut after_operator = false;
    // The latest annotation that no code has followed yet
    let mut pending = None;
    // The latest annotation that was followed by code, and the offset of that code
    let mut applied: Option<(usize, Annotation)> = None;
    for token in Tokens::new(text).take_while(|token| token.offset < offset) {
        if token.kind == TokenKind::Comment {
            pending = annotation(&token).or(pending);
            continue;
        }
        if let Some(annotation) = pending.take() {
            applied = Some((token.offset, annotation));
        }
        match token.kind {
            TokenKind::Word if !after_operator => {
                // An annotation is for the whole line that follows it.
                let annotation = applied
                    .filter(|&(start, _)| !text[start..token.offset].contains('\n'))
                    .map(|(_, annotation)| annotation);
                key = Some((token.offset, annotation));
            }
            TokenKind::Open => blocks.push(key.take()),
            TokenKind::Close => {
                blocks.pop();
                key = None;
            }
            _ => (),
        }
        after_operator = token.kind == TokenKind::Operator;
    }
    blocks.pop()?
}

fn annotation<'a>(comment: &Token<'a>) -> Option<Annotation<'a>> {
    let (directive, rest) = comment.text.split_once('(')?;
    let (values, _) = rest.split_once(')')?;
    let is_inject = directive.strip_prefix('#')?.trim() == INJECT;
    is_inject.then_some((comment.offset + directive.len() + 1, values))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Apply the fix for the last occurrence of `foo`.
    fn fixed(text: &str) -> Option<String> {
        let position = advance(Position::default(), &text[..text.rfind("foo").unwrap()]);
        let totals = [("foo", "3"), ("bar", "-0.5")];
        let totals = totals.map(|(name, total)| (name.to_owned(), total.to_owned()));
        let edit = annotate_inject(text, position, &totals)?;
        let at = offset(text, edit.range.start);
        Some(format!("{}{}{}", &text[..at], edit.new_text, &text[at..]))
    }

    #[test]
    fn annotation_is_inserted_before_the_block() {
        assert_eq!(
            fixed("a = { b = c }\nINJECT:x = {\n\tfoo = 1\n}\n").unwrap(),
            "a = { b = c }\n#tiger-inject(foo = 3, bar = -0.5)\nINJECT:x = {\n\tfoo = 1\n}\n"
        );
        assert_eq!(
            fixed("INJECT:x = {\n\ticon = \"é\"\n\tmodifier = {\n\t\tfoo = 1\n").unwrap(),
            "INJECT:x = {\n\ticon = \"é\"\n\t#tiger-inject(foo = 3, bar = -0.5)\n\tmodifier = {\n\t\tfoo = 1\n"
        );
    }

    #[test]
    fn line_is_split_before_the_block() {
        assert_eq!(
            fixed("INJECT:x = { modifier = { foo = 1 } }").unwrap(),
            "INJECT:x = { \n#tiger-inject(foo = 3, bar = -0.5)\nmodifier = { foo = 1 } }"
        );
    }

    #[test]
    fn existing_annotation_is_extended() {
        assert_eq!(
            fixed("# tiger-inject(bar = 1 ) note\n# other\nINJECT:x = {\n\tfoo = 1\n}").unwrap(),
            "# tiger-inject(bar = 1, foo = 3 ) note\n# other\nINJECT:x = {\n\tfoo = 1\n}"
        );
        // This one is for another block
        assert_eq!(
            fixed("#tiger-inject(z = 1)\nINJECT:x = {\n\tfoo = 1\n}\nINJECT:y = {\n\tfoo = 1\n}")
                .unwrap(),
            "#tiger-inject(z = 1)\nINJECT:x = {\n\tfoo = 1\n}\n#tiger-inject(foo = 3, bar = -0.5)\nINJECT:y = {\n\tfoo = 1\n}"
        );
    }

    #[test]
    fn no_fix_for_changed_text() {
        assert_eq!(fixed("INJECT:x = {\n\tfood = 1\n}"), None);
        assert_eq!(fixed("#tiger-inject(foo = 3, bar = 1)\nINJECT:x = {\n\tfoo = 1\n}"), None);
    }
}
