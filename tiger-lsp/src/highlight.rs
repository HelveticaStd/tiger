//! Converts what tiger knows about the words in a script to LSP semantic tokens.

use std::path::Path;

use lsp_types::{
    Position, SemanticToken, SemanticTokenModifier, SemanticTokenType, SemanticTokens,
    SemanticTokensLegend,
};

use crate::check::{Highlight, HighlightKind, OpenBlock, Script, ScriptBlock, ScriptWord};
use crate::definition::place_in_line;
use crate::script::{Token, TokenKind, Tokens};
use crate::shift::{Change, advance, utf16_len};

const TYPES: [SemanticTokenType; 12] = [
    SemanticTokenType::NAMESPACE,
    SemanticTokenType::FUNCTION,
    SemanticTokenType::MACRO,
    SemanticTokenType::KEYWORD,
    SemanticTokenType::PROPERTY,
    SemanticTokenType::TYPE,
    SemanticTokenType::VARIABLE,
    SemanticTokenType::PARAMETER,
    SemanticTokenType::ENUM_MEMBER,
    SemanticTokenType::STRING,
    SemanticTokenType::NUMBER,
    SemanticTokenType::COMMENT,
];
/// The bit for the only modifier in the legend.
const DEFINITION: u32 = 1;

/// These come before the name of what they define, without an operator.
const GUI_KEYWORDS: [&str; 6] =
    ["types", "type", "local_type", "template", "local_template", "layer"];

pub fn legend() -> SemanticTokensLegend {
    SemanticTokensLegend {
        token_types: TYPES.to_vec(),
        token_modifiers: vec![SemanticTokenModifier::DEFINITION],
    }
}

/// The highlighting of a script, until tiger has described its words.
#[derive(Debug, Default)]
pub struct Highlighting {
    /// The tokens that don't depend on tiger.
    tokens: Vec<Painted>,
    /// The words that tiger was asked about.
    words: Vec<Word>,
}

#[derive(Debug)]
struct Word {
    start: Position,
    text: String,
    is_quoted: bool,
}

#[derive(Debug)]
struct Painted {
    start: Position,
    length: u32,
    token_type: SemanticTokenType,
    modifiers: u32,
}

/// Split `text` into words for tiger to describe. `checked` is the text that tiger knows, if it's
/// different. Return `None` if the file is not a script.
pub fn analyze<'a>(
    path: &'a Path,
    text: &'a str,
    checked: Option<&str>,
) -> Option<(Highlighting, Script<'a>)> {
    let is_gui = path.extension().is_some_and(|ext| ext == "gui");
    if path.extension().is_some_and(|ext| ext == "yml") {
        return Some(analyze_localization(path, text));
    }
    if !is_gui && path.extension().is_none_or(|ext| ext != "txt") {
        return None;
    }
    let change = checked.map(|checked| Change::between(text, checked));
    let checked_lines: Vec<&str> = checked.unwrap_or(text).lines().collect();

    let mut result = Highlighting::default();
    let mut script = Script { path, blocks: Vec::new(), words: Vec::new() };
    // The indexes of the blocks that contain the current token.
    let mut open: Vec<usize> = Vec::new();
    let mut key = None;
    let mut is_value = false;
    let (mut position, mut offset) = (Position::default(), 0);
    let mut tokens = Tokens::new(text).peekable();
    while let Some(Token { kind, offset: start, text: word }) = tokens.next() {
        position = advance(position, &text[offset..start]);
        offset = start;
        match kind {
            TokenKind::Comment => result.paint(position, word, SemanticTokenType::COMMENT),
            TokenKind::Operator => is_value = key.is_some(),
            TokenKind::Close => {
                open.pop();
                (key, is_value) = (None, false);
            }
            TokenKind::Open => {
                let brace = change.as_ref().map_or(Some(position), |change| change.map(position));
                let (line, column) = brace.map_or((0, 0), |brace| {
                    let line = checked_lines.get(brace.line as usize).copied();
                    place_in_line(path, line.unwrap_or_default(), brace)
                });
                let key_of_block = key.filter(|_| is_value).unwrap_or_default();
                let block = OpenBlock { key: key_of_block, line, column };
                script.blocks.push(ScriptBlock { parent: open.last().copied(), block });
                open.push(script.blocks.len() - 1);
                (key, is_value) = (None, false);
            }
            TokenKind::Word | TokenKind::Quoted | TokenKind::Unfinished => {
                let block = open.last().copied();
                let next = tokens.peek().map(|token| token.kind);
                // Where the word is, and the field that it's a value of.
                let role = if is_value {
                    Some((block, key))
                } else if next == Some(TokenKind::Operator) {
                    Some((block, None))
                } else {
                    // It's in a list, such as `tags = { a b c }`.
                    let list = block.map(|i| &script.blocks[i]);
                    list.filter(|list| !list.block.key.is_empty())
                        .map(|list| (list.parent, Some(list.block.key)))
                };
                let is_quoted = kind != TokenKind::Word;
                if is_gui
                    && role.is_none_or(|(_, field)| field.is_some())
                    && !is_value
                    && GUI_KEYWORDS.contains(&word)
                {
                    result.paint(position, word, SemanticTokenType::KEYWORD);
                } else if is_gui && word.contains('[') {
                    let block = open.last().copied();
                    script.words.push(ScriptWord { block, field: key, text: word });
                    let text = word.to_owned();
                    result.words.push(Word { start: position, text, is_quoted });
                } else if !result.paint_simple(position, word)
                    && !word.is_empty()
                    && !word.contains(|c: char| c.is_whitespace() || c == '[')
                    && let Some((block, field)) = role
                {
                    script.words.push(ScriptWord { block, field, text: word });
                    let text = word.to_owned();
                    result.words.push(Word { start: position, text, is_quoted });
                } else if is_quoted {
                    result.paint(position, word, SemanticTokenType::STRING);
                }
                key = if is_value { None } else { Some(word) };
                is_value = false;
            }
        }
    }
    Some((result, script))
}

/// Only the datafunction expressions in localization are highlighted.
fn analyze_localization<'a>(path: &'a Path, text: &'a str) -> (Highlighting, Script<'a>) {
    let mut result = Highlighting::default();
    let mut script = Script { path, blocks: Vec::new(), words: Vec::new() };
    for (number, line) in (0..).zip(text.lines()) {
        if line.trim_start().starts_with('#') {
            continue;
        }
        for (start, expression) in expressions(line) {
            let start = Position::new(number, utf16_len(&line[..start]));
            script.words.push(ScriptWord { block: None, field: None, text: expression });
            let text = expression.to_owned();
            result.words.push(Word { start, text, is_quoted: false });
        }
    }
    (result, script)
}

/// Return the parts of `text` between `[` and `]`, including those, with their offsets.
fn expressions(text: &str) -> Vec<(usize, &str)> {
    let mut found = Vec::new();
    let mut offset = 0;
    while let Some(start) = text[offset..].find('[').map(|i| offset + i) {
        let end = text[start..].find(']').map_or(text.len(), |i| start + i + 1);
        found.push((start, &text[start..end]));
        offset = end;
    }
    found
}

impl Highlighting {
    fn paint(&mut self, start: Position, text: &str, token_type: SemanticTokenType) {
        self.tokens.push(Painted { start, length: utf16_len(text), token_type, modifiers: 0 });
    }

    /// Paint a number, a reader variable such as `@name`, or the macro parameters in a word such as
    /// `prefix_$NAME$`. Return false if it's something else.
    fn paint_simple(&mut self, start: Position, word: &str) -> bool {
        if is_number(word) {
            self.paint(start, word, SemanticTokenType::NUMBER);
        } else if word.starts_with('@') {
            self.paint(start, word, SemanticTokenType::VARIABLE);
        } else if word.contains('$') {
            let mut offset = 0;
            for (i, part) in word.split('$').enumerate() {
                let end = offset + part.len();
                // Every second part is between two dollar signs.
                if i % 2 == 1 && end < word.len() {
                    let start = advance(start, &word[..offset - 1]);
                    self.paint(start, &word[offset - 1..=end], SemanticTokenType::PARAMETER);
                }
                offset = end + 1;
            }
        } else {
            return false;
        }
        true
    }

    /// Add what tiger found, and return all tokens.
    pub fn finish(mut self, found: &[Highlight]) -> SemanticTokens {
        let words = std::mem::take(&mut self.words);
        let mut is_found = vec![false; words.len()];
        for &Highlight { word: index, start, length, kind, definition } in found {
            let Some(word) = words.get(index) else { continue };
            let Some(part) = word.text.get(start..start + length) else { continue };
            is_found[index] = true;
            self.paint(advance(word.start, &word.text[..start]), part, token_type(kind));
            if definition && let Some(token) = self.tokens.last_mut() {
                token.modifiers = DEFINITION;
            }
        }
        for (word, is_found) in words.iter().zip(is_found) {
            if word.is_quoted && word.text.contains('[') {
                // Paint the text around the expressions.
                let mut offset = 0;
                let end = (word.text.len(), "");
                for (start, expression) in expressions(&word.text).into_iter().chain([end]) {
                    let position = advance(word.start, &word.text[..offset]);
                    let text = &word.text[offset..start];
                    self.paint(position, text, SemanticTokenType::STRING);
                    offset = start + expression.len();
                }
            } else if word.is_quoted && !is_found {
                self.paint(word.start, &word.text, SemanticTokenType::STRING);
            }
        }
        SemanticTokens { result_id: None, data: self.encode() }
    }

    /// Every position is relative to the previous token.
    fn encode(mut self) -> Vec<SemanticToken> {
        self.tokens.retain(|token| token.length > 0);
        self.tokens.sort_by_key(|token| token.start);
        let mut previous = Position::default();
        let encode = |token: Painted| {
            let delta_line = token.start.line - previous.line;
            let base = if delta_line == 0 { previous.character } else { 0 };
            previous = token.start;
            let token_type = TYPES.iter().position(|t| *t == token.token_type);
            SemanticToken {
                delta_line,
                delta_start: token.start.character - base,
                length: token.length,
                token_type: token_type.and_then(|i| u32::try_from(i).ok()).unwrap_or_default(),
                token_modifiers_bitset: token.modifiers,
            }
        };
        self.tokens.into_iter().map(encode).collect()
    }
}

fn token_type(kind: HighlightKind) -> SemanticTokenType {
    match kind {
        HighlightKind::Scope => SemanticTokenType::NAMESPACE,
        HighlightKind::Builtin => SemanticTokenType::FUNCTION,
        HighlightKind::Scripted => SemanticTokenType::MACRO,
        HighlightKind::Control => SemanticTokenType::KEYWORD,
        HighlightKind::Field => SemanticTokenType::PROPERTY,
        HighlightKind::Item => SemanticTokenType::TYPE,
        HighlightKind::Variable => SemanticTokenType::VARIABLE,
        HighlightKind::NamedScope => SemanticTokenType::PARAMETER,
        HighlightKind::Choice => SemanticTokenType::ENUM_MEMBER,
        HighlightKind::Localization | HighlightKind::Text => SemanticTokenType::STRING,
    }
}

/// Dates such as `1836.1.1` count too, and so do percentages.
fn is_number(word: &str) -> bool {
    let word = word.strip_suffix('%').unwrap_or(word);
    let word = word.strip_prefix('-').unwrap_or(word);
    word.starts_with(|c: char| c.is_ascii_digit())
        && word.chars().all(|c| c.is_ascii_digit() || c == '.')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<(Option<usize>, Option<&str>, &str)> {
        let (_, script) = analyze(Path::new("/a.txt"), text, None).unwrap();
        script.words.iter().map(|word| (word.block, word.field, word.text)).collect()
    }

    #[test]
    fn words_know_their_block_and_field() {
        let expected = [(None, None, "a"), (Some(0), None, "b"), (Some(0), Some("b"), "x")];
        assert_eq!(words("a = { b >= x }"), expected);
        let expected = [(None, None, "a"), (None, Some("a"), "x"), (None, Some("a"), "y")];
        assert_eq!(words("a = { x \"y\" 1 } # b = c"), expected);
    }

    #[test]
    fn blocks_have_their_place_in_the_checked_text() {
        let (text, checked) = ("new = 1\na = {\n\tb = {", "a = {\n\tb = {");
        let (_, script) = analyze(Path::new("/a.txt"), text, Some(checked)).unwrap();
        let blocks: Vec<_> =
            script.blocks.iter().map(|b| (b.parent, b.block.line, b.block.column)).collect();
        assert_eq!(blocks, [(None, 1, 5), (Some(0), 2, 6)]);
    }

    #[test]
    fn expressions_are_words() {
        let find = |path, text| {
            let (highlighting, script) = analyze(Path::new(path), text, None).unwrap();
            let words: Vec<_> = script.words.iter().map(|word| word.text.to_owned()).collect();
            let tokens = highlighting.finish(&[]).data;
            (words, tokens.iter().map(|t| (t.delta_start, t.length)).collect::<Vec<_>>())
        };
        let (words, tokens) = find("/a.gui", "text = \"a [B.C('d e')] f\"");
        assert_eq!(words, ["text", "a [B.C('d e')] f"]);
        assert_eq!(tokens, [(8, 2), (14, 2)]);
        let (words, tokens) = find("/a.yml", "# [X]\n k: \"a [B|v] [C\"");
        assert_eq!(words, ["[B|v]", "[C\""]);
        assert_eq!(tokens, Vec::new());
    }

    #[test]
    fn tokens_are_relative_and_in_utf16_units() {
        let text = "😀 = x.law\n\"s\" = -1.5 p_$A$";
        let (highlighting, script) = analyze(Path::new("/a.txt"), text, None).unwrap();
        assert_eq!(script.words[1].text, "x.law");
        let kind = HighlightKind::Item;
        let found = [Highlight { word: 1, start: 2, length: 3, kind, definition: true }];
        let tokens: Vec<_> = highlighting
            .finish(&found)
            .data
            .into_iter()
            .map(|t| {
                let token_type = TYPES[t.token_type as usize].clone();
                (t.delta_line, t.delta_start, t.length, token_type, t.token_modifiers_bitset)
            })
            .collect();
        let expected = [
            (0, 7, 3, SemanticTokenType::TYPE, DEFINITION),
            (1, 1, 1, SemanticTokenType::STRING, 0),
            (0, 5, 4, SemanticTokenType::NUMBER, 0),
            (0, 7, 3, SemanticTokenType::PARAMETER, 0),
        ];
        assert_eq!(tokens, expected);
    }
}
