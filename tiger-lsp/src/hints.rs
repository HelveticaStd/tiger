//! Converts the scope types from tiger to LSP inlay hints.

use lsp_types::{InlayHint, InlayHintKind, InlayHintLabel, Position, Range};

use crate::check::ScopeHint;
use crate::diagnostics::utf16_column;

/// Return the hints in `range`. `text` is the contents of the file.
pub fn inlay_hints(hints: &[ScopeHint], text: &str, range: Range) -> Vec<InlayHint> {
    let lines: Vec<&str> = text.trim_start_matches('\u{feff}').lines().collect();
    hints
        .iter()
        .filter_map(|hint| {
            let line = hint.line.checked_sub(1)?;
            let text = lines.get(line as usize)?;
            // The text can be different from what was checked, if unsaved changes are ignored.
            if text.chars().nth(hint.column.checked_sub(1)?) != Some('{') {
                return None;
            }
            let position = Position::new(line, utf16_column(text, hint.column));
            (range.start <= position && position <= range.end).then(|| InlayHint {
                position,
                label: InlayHintLabel::String(hint.scopes.clone()),
                kind: Some(InlayHintKind::TYPE),
                text_edits: None,
                tooltip: None,
                padding_left: Some(true),
                padding_right: Some(true),
                data: None,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn positions(text: &str, range: Range) -> Vec<Position> {
        let hint = |line, column| ScopeHint { line, column, scopes: "country".to_owned() };
        let hints = [hint(1, 5), hint(2, 6), hint(3, 1)];
        inlay_hints(&hints, text, range).into_iter().map(|hint| hint.position).collect()
    }

    #[test]
    fn hints_follow_the_brace() {
        let everything = Range::new(Position::new(0, 0), Position::new(9, 0));
        let text = "\u{feff}a = {\n😀 = {\n}";
        assert_eq!(positions(text, everything), [Position::new(0, 5)]);
        let text = "a = {\n😀b = {\n}";
        assert_eq!(positions(text, everything), [Position::new(0, 5), Position::new(1, 7)]);
        let second_line = Range::new(Position::new(1, 0), Position::new(2, 0));
        assert_eq!(positions(text, second_line), [Position::new(1, 7)]);
    }
}
