//! A string type for pieces of the loaded files.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::fmt::{Debug, Display, Formatter};
use std::hash::{Hash, Hasher};
use std::ops::{Deref, Range};
use std::sync::Arc;

/// An immutable string that is cheap to clone and to take substrings of.
///
/// It is usually a part of a file. It shares ownership of the file's contents, which are freed when
/// nothing refers to them anymore.
#[derive(Clone)]
pub struct Text(Repr);

#[derive(Clone)]
enum Repr {
    /// Text that is built into tiger.
    Static(&'static str),
    /// The part of the string from the first offset up to the second.
    Shared(Arc<str>, u32, u32),
}

impl Text {
    pub const fn from_static(s: &'static str) -> Self {
        Self(Repr::Static(s))
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            Repr::Static(s) => s,
            Repr::Shared(s, start, end) => &s[*start as usize..*end as usize],
        }
    }

    /// Return a part of this text, without copying the string.
    ///
    /// # Panics
    /// Panics if the range is out of bounds or not on character boundaries, like slicing a `str`.
    #[must_use]
    pub fn slice(&self, range: Range<usize>) -> Self {
        // This does the checks
        let _ = &self.as_str()[range.clone()];
        match &self.0 {
            Repr::Static(s) => Self(Repr::Static(&s[range])),
            Repr::Shared(s, start, _) => {
                // These fit, because they are not greater than the existing end offset.
                #[allow(clippy::cast_possible_truncation)]
                let (from, to) = (start + range.start as u32, start + range.end as u32);
                Self(Repr::Shared(Arc::clone(s), from, to))
            }
        }
    }

    /// Return the part of the file before this text. It's empty if that's not known.
    pub fn preceding(&self) -> &str {
        match &self.0 {
            Repr::Static(_) => "",
            Repr::Shared(s, start, _) => &s[..*start as usize],
        }
    }

    /// Return the ASCII lowercase version of this text. It's only a copy if there's a difference.
    #[must_use]
    pub fn lowercased(&self) -> Self {
        if self.as_str().bytes().any(|c| c.is_ascii_uppercase()) {
            self.as_str().to_ascii_lowercase().into()
        } else {
            self.clone()
        }
    }

    /// Like [`str::lines`], but the lines share ownership of the string.
    pub fn split_lines(&self) -> Vec<Self> {
        let start = self.as_str().as_ptr() as usize;
        self.as_str()
            .lines()
            .map(|line| {
                let offset = line.as_ptr() as usize - start;
                self.slice(offset..offset + line.len())
            })
            .collect()
    }
}

impl From<String> for Text {
    /// # Panics
    /// Panics if the string is larger than 4 GB.
    fn from(s: String) -> Self {
        let len = u32::try_from(s.len()).expect("text is larger than 4 GB");
        Self(Repr::Shared(s.into(), 0, len))
    }
}

/// This is only for text that is built into tiger, so that strings are not copied by accident.
/// Convert to a `String` first if a copy is needed.
impl From<&'static str> for Text {
    fn from(s: &'static str) -> Self {
        Self::from_static(s)
    }
}

impl From<&Text> for Text {
    fn from(s: &Text) -> Self {
        s.clone()
    }
}

impl Default for Text {
    fn default() -> Self {
        Self::from_static("")
    }
}

impl Deref for Text {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl Borrow<str> for Text {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for Text {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for Text {}

impl PartialOrd for Text {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Text {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

/// This must be the same as for `str`, so that a `str` can be used to look up a `Text`.
impl Hash for Text {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl Debug for Text {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        Debug::fmt(self.as_str(), f)
    }
}

impl Display for Text {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        Display::fmt(self.as_str(), f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slices_are_relative_to_the_text() {
        for text in [Text::from("key = value".to_owned()), Text::from("key = value")] {
            let value = text.slice(6..11);
            assert_eq!(value.as_str(), "value");
            assert_eq!(value.slice(1..3).as_str(), "al");
        }
    }

    #[test]
    fn contents_are_freed_with_the_last_slice() {
        let contents: Arc<str> = "key = value".into();
        let weak = Arc::downgrade(&contents);
        let text = Text(Repr::Shared(contents, 0, 11));
        let key = text.slice(0..3);
        drop(text);
        assert!(weak.upgrade().is_some());
        drop(key);
        assert!(weak.upgrade().is_none());
    }
}
