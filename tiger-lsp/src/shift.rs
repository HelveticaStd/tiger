//! Moves diagnostics along with the text when it's edited.

use lsp_types::{Diagnostic, Position, Range};

/// The part of a text that was replaced, as positions in the old and new text.
#[derive(Debug)]
pub struct Change {
    start: Position,
    old_end: Position,
    new_end: Position,
}

impl Change {
    /// Find the smallest part that contains all the differences.
    pub fn between(old: &str, new: &str) -> Self {
        let same = |(a, b): &(char, char)| a == b;
        let length = |(c, _): (char, char)| c.len_utf8();
        let prefix: usize = old.chars().zip(new.chars()).take_while(same).map(length).sum();
        let (old_rest, new_rest) = (&old[prefix..], &new[prefix..]);
        let suffix: usize =
            old_rest.chars().rev().zip(new_rest.chars().rev()).take_while(same).map(length).sum();
        let start = advance(Position::default(), &old[..prefix]);
        Self {
            start,
            old_end: advance(start, &old_rest[..old_rest.len() - suffix]),
            new_end: advance(start, &new_rest[..new_rest.len() - suffix]),
        }
    }

    /// Move the diagnostics to where their text is now. Drop the ones whose text was changed.
    pub fn apply(&self, diagnostics: &mut Vec<Diagnostic>) {
        diagnostics.retain_mut(|diagnostic| {
            let Range { start, end } = diagnostic.range;
            if end <= self.start {
                return true;
            }
            diagnostic.range = Range::new(self.shift(start), self.shift(end));
            start >= self.old_end
        });
    }

    /// Return where a position in the old text is now, or `None` if the text there was replaced.
    pub fn map(&self, position: Position) -> Option<Position> {
        if position <= self.start {
            Some(position)
        } else {
            (position >= self.old_end).then(|| self.shift(position))
        }
    }

    /// `position` must not be before the end of the change.
    fn shift(&self, position: Position) -> Position {
        let line = (position.line + self.new_end.line).saturating_sub(self.old_end.line);
        if position.line == self.old_end.line {
            let character = position.character + self.new_end.character;
            Position::new(line, character.saturating_sub(self.old_end.character))
        } else {
            Position::new(line, position.character)
        }
    }
}

/// Return the position after `text`, if it starts at `position`.
pub fn advance(position: Position, text: &str) -> Position {
    let Some(newline) = text.rfind('\n') else {
        return Position::new(position.line, position.character + utf16_len(text));
    };
    let lines = text.bytes().filter(|&c| c == b'\n').count();
    let lines = u32::try_from(lines).unwrap_or(u32::MAX);
    Position::new(position.line.saturating_add(lines), utf16_len(&text[newline + 1..]))
}

pub fn utf16_len(text: &str) -> u32 {
    text.chars().map(|c| if c.len_utf16() == 2 { 2 } else { 1 }).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Return the range of the only occurrence of `word`.
    fn range_of(text: &str, word: &str) -> Range {
        let (before, _) = text.split_once(word).unwrap();
        let start = advance(Position::default(), before);
        Range::new(start, advance(start, word))
    }

    fn shifted(old: &str, new: &str, word: &str) -> Option<Range> {
        let mut diagnostics = vec![Diagnostic::new_simple(range_of(old, word), String::new())];
        Change::between(old, new).apply(&mut diagnostics);
        diagnostics.pop().map(|diagnostic| diagnostic.range)
    }

    #[test]
    fn diagnostics_follow_their_text() {
        let old = "a = {\n\tb = é😀 word\n\tlast = 1\n}\n";
        for new in [
            "a = {\n\tb = é😀 word\n\tlast = 23\n}\n",
            "a = {\n\n\tx = 1\n\tb = é😀 word\n\tlast = 1\n}\n",
            "a = { b = word\n\tlast = 1\n}\n",
            "a = {\n\tb = 😀😀\n word\n\tlast = 1\n}\n",
        ] {
            assert_eq!(shifted(old, new, "word"), Some(range_of(new, "word")), "{new}");
        }
    }

    #[test]
    fn diagnostics_on_changed_text_are_dropped() {
        assert_eq!(shifted("a = word", "a = ward", "word"), None);
        assert_eq!(shifted("a = word\nb = 1", "b = 1", "word"), None);
    }
}
