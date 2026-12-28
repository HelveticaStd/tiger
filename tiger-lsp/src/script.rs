//! Splits script into words and punctuation. The script can have syntax errors, because it's being
//! edited.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Comment,
    /// An opening brace
    Open,
    /// A closing brace
    Close,
    /// One character of an operator
    Operator,
    Word,
    /// The text between two quotes
    Quoted,
    /// The text after a quote at the end of the script
    Unfinished,
}

#[derive(Clone, Copy, Debug)]
pub struct Token<'a> {
    pub kind: TokenKind,
    /// The offset of `text`.
    pub offset: usize,
    pub text: &'a str,
}

/// An iterator over the tokens in a script.
#[derive(Debug)]
pub struct Tokens<'a> {
    script: &'a str,
    offset: usize,
}

impl<'a> Tokens<'a> {
    pub fn new(script: &'a str) -> Self {
        Self { script, offset: 0 }
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        let is_separator = |c: char| c.is_whitespace() || "={}<>!?\"#".contains(c);
        loop {
            let offset = self.offset;
            let rest = &self.script[offset..];
            let c = rest.chars().next()?;
            let (kind, len) = match c {
                '#' => (TokenKind::Comment, rest.find('\n').unwrap_or(rest.len())),
                '{' => (TokenKind::Open, 1),
                '}' => (TokenKind::Close, 1),
                '"' => {
                    let line = rest[1..].split('\n').next().unwrap_or_default();
                    let (kind, text) = if let Some(end) = line.find('"') {
                        self.offset += end + 2;
                        (TokenKind::Quoted, &line[..end])
                    } else if line.len() + 1 == rest.len() {
                        self.offset = self.script.len();
                        (TokenKind::Unfinished, line)
                    } else {
                        // The closing quote is missing
                        self.offset += 1;
                        continue;
                    };
                    return Some(Token { kind, offset: offset + 1, text });
                }
                c if c.is_whitespace() => {
                    self.offset += c.len_utf8();
                    continue;
                }
                c if is_separator(c) => (TokenKind::Operator, 1),
                _ => (TokenKind::Word, rest.find(is_separator).unwrap_or(rest.len())),
            };
            self.offset += len;
            return Some(Token { kind, offset, text: &rest[..len] });
        }
    }
}
