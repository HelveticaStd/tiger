use std::mem::take;

use crate::text::Text;
use crate::token::{Loc, Token};

/// Copy on boundary type used for when a token may cross multiple parts of the input.
#[derive(Clone, Debug, Default)]
pub(crate) enum Cob {
    #[default]
    Uninit,
    Borrowed(Text, usize, usize, Loc),
    Owned(String, Loc),
}

impl Cob {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub(crate) fn set(&mut self, text: Text, index: usize, loc: Loc) {
        *self = Self::Borrowed(text, index, index, loc);
    }

    /// **ASSERT**: the char must match the char starting at the end index of the borrowed string (if applicable).
    pub(crate) fn add_char(&mut self, c: char) {
        match self {
            Self::Uninit => unreachable!(),
            Self::Borrowed(text, start, end, loc) if *end == text.len() => {
                let mut string = text[*start..].to_owned();
                string.push(c);
                *self = Self::Owned(string, *loc);
            }
            Self::Borrowed(_, _, end, _) => {
                // ASSERT: text[*end..].starts_with(c)
                *end += c.len_utf8();
            }
            Self::Owned(string, _) => string.push(c),
        }
    }

    pub(crate) fn make_owned(&mut self) {
        match self {
            Self::Uninit => unreachable!(),
            Self::Borrowed(text, start, end, loc) => {
                *self = Self::Owned(text[*start..*end].to_owned(), *loc);
            }
            Self::Owned(_, _) => (),
        }
    }

    pub(crate) fn take_to_token(&mut self) -> Token {
        match take(self) {
            Cob::Uninit => unreachable!(),
            Cob::Borrowed(text, start, end, loc) => Token::from_text(text.slice(start..end), loc),
            Cob::Owned(string, loc) => Token::from_text(string.into(), loc),
        }
    }
}
