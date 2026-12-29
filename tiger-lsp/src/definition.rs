//! Converts between editor positions and the places that `vic3-tiger` uses for definitions.

use std::path::Path;

use lsp_types::{Location, Position, Range};

use crate::check::{Definition, Place};
use crate::diagnostics::{column_includes_bom, utf16_column};
use crate::shift::Change;
use crate::uri::path_to_uri;

/// Return the place to look up for `position` in `text`. `checked` is the text that tiger knows, if
/// it's different.
pub fn place<'a>(
    path: &'a Path,
    text: &'a str,
    checked: Option<&str>,
    position: Position,
) -> Place<'a> {
    let (word, expression) = word_at(path, text, position);
    let (text, position) = match checked {
        Some(checked) => (checked, Change::between(text, checked).map(position)),
        None => (text, Some(position)),
    };
    // Line 0 has no references, so then only the word is used.
    let (line, column) = checked_place(path, text, position);
    Place { path, line, column, word, expression }
}

/// Return the line and column that tiger uses for `position` in `text`. They are 0 for `None`.
pub fn checked_place(path: &Path, text: &str, position: Option<Position>) -> (u32, u32) {
    position.map_or((0, 0), |position| {
        let line = text.lines().nth(position.line as usize).unwrap_or_default();
        place_in_line(path, line, position)
    })
}

/// Like [`checked_place`], if the text of the line is already known.
pub fn place_in_line(path: &Path, line: &str, position: Position) -> (u32, u32) {
    let bom = position.line == 0 && column_includes_bom(path);
    let column = char_column(line, position.character) + 1 + usize::from(bom);
    (position.line + 1, u32::try_from(column).unwrap_or(u32::MAX))
}

/// Return the offset in bytes of `position`. It is limited to the end of the line.
pub fn offset(text: &str, position: Position) -> usize {
    let mut start = 0;
    for _ in 0..position.line {
        let Some(newline) = text[start..].find('\n') else { return text.len() };
        start += newline + 1;
    }
    let line = text[start..].lines().next().unwrap_or_default();
    let column = char_column(line, position.character);
    start + line.char_indices().nth(column).map_or(line.len(), |(offset, _)| offset)
}

/// `checked` is the text of the file that tiger knows, and `current` is the text that it has now.
pub fn location(definition: &Definition, checked: &str, current: &str) -> Option<Location> {
    let uri = path_to_uri(&definition.path)?;
    let Some(line) = definition.line.checked_sub(1) else {
        return Some(Location::new(uri, Range::default()));
    };
    let text = checked.lines().nth(line as usize).unwrap_or_default();
    let bom = line == 0 && column_includes_bom(&definition.path);
    let start = definition.column.saturating_sub(1 + usize::from(bom));
    let start_position = Position::new(line, utf16_column(text, start));
    let end_position = Position::new(line, utf16_column(text, start + definition.length));
    let change = Change::between(checked, current);
    // If the name itself was edited then the old position is still close.
    let start_position = change.map(start_position).unwrap_or(start_position);
    let end_position = change.map(end_position).unwrap_or(start_position).max(start_position);
    Some(Location::new(uri, Range::new(start_position, end_position)))
}

/// Convert a UTF-16 count to a character count. It is limited to the end of the line.
fn char_column(line: &str, character: u32) -> usize {
    let mut units = 0;
    line.chars()
        .take_while(|c| {
            units += if c.len_utf16() == 2 { 2 } else { 1 };
            units <= character
        })
        .count()
}

/// Return the word that contains the position or ends there. If it's in a datafunction expression,
/// also return the text from the `[` to the end of the word.
fn word_at<'a>(path: &Path, text: &'a str, position: Position) -> (&'a str, Option<&'a str>) {
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    let line = text.lines().nth(position.line as usize).unwrap_or_default();
    let column = char_column(line, position.character);
    let offset = line.char_indices().nth(column).map_or(line.len(), |(offset, _)| offset);
    let (before, after) = line.split_at(offset);
    let start = before.trim_end_matches(is_word).len();
    let end = line.len() - after.trim_start_matches(is_word).len();
    let expression = has_expressions(path).then(|| open_expression(&line[..end])).flatten();
    (&line[start..end], expression)
}

/// Can this file have datafunction expressions such as `[GetPlayer.GetName]`?
pub fn has_expressions(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "gui" || ext == "yml")
}

/// If `before` ends inside a datafunction expression, return the expression from its `[`.
pub fn open_expression(before: &str) -> Option<&str> {
    before.rfind('[').map(|start| &before[start..]).filter(|text| !text.contains(']'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_contains_the_position() {
        let text = "\na = 😀c:law_x.y\n";
        let path = Path::new("/file.txt");
        let word = |character| word_at(path, text, Position::new(1, character)).0;
        assert_eq!(word(8), "law_x");
        assert_eq!(word(13), "law_x");
        assert_eq!(word(14), "y");
        assert_eq!(word(99), "y");
        assert_eq!(word_at(path, text, Position::new(9, 0)).0, "");
    }

    #[test]
    fn expressions_end_at_the_word() {
        let text = "k: \"[A.B] [C.Def(E)] f\"";
        let find = |path, character| word_at(Path::new(path), text, Position::new(0, character)).1;
        assert_eq!(find("/a.yml", 14), Some("[C.Def"));
        assert_eq!(find("/a.yml", 21), None);
        assert_eq!(find("/a.txt", 14), None);
    }

    #[test]
    fn places_are_in_the_checked_text() {
        let path = Path::new("/file.txt");
        let (checked, text) = ("é😀 = law\n", "new = 1\né😀 = law\n");
        let found = place(path, text, Some(checked), Position::new(1, 7));
        assert_eq!((found.line, found.column, found.word), (1, 7, "law"));
        let found = place(path, text, Some(checked), Position::new(0, 1));
        assert_eq!((found.line, found.word), (0, "new"));
    }

    #[cfg(not(windows))]
    #[test]
    fn locations_are_in_the_current_text() {
        let definition = Definition {
            path: "/file.txt".into(),
            local: "file.txt".into(),
            vanilla: false,
            line: 1,
            column: 3,
            length: 3,
        };
        let (checked, text) = ("😀 law = {\n", "new = 1\n😀 law = {\n");
        let range = |current| location(&definition, checked, current).unwrap().range;
        assert_eq!(range(checked), Range::new(Position::new(0, 3), Position::new(0, 6)));
        assert_eq!(range(text), Range::new(Position::new(1, 3), Position::new(1, 6)));
    }
}
