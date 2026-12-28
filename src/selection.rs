//! Limits validation to the items from one file.

use crate::block::Block;
use crate::pathtable::PathTableIndex;
use crate::report::ErrorLoc;
use crate::token::Token;

/// Which items to validate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    All,
    /// Only the items that are at least partly defined in this file.
    File(PathTableIndex),
}

impl Selection {
    /// Is the item with its key at `eloc` one to validate?
    pub fn has<E: ErrorLoc>(self, eloc: E) -> bool {
        match self {
            Selection::All => true,
            Selection::File(idx) => eloc.into_loc().idx == idx,
        }
    }

    /// Like [`Self::has`], for items that can have contents from more than one file.
    pub fn has_part(self, key: &Token, block: &Block) -> bool {
        self.has(key) || block.iter_items().any(|item| self.has(item))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::block::{BV, Comparator, Eq::Single};
    use crate::fileset::FileKind;
    use crate::token::Loc;

    #[test]
    fn items_with_contents_from_the_file_are_selected() {
        let token = |file: &str| {
            Token::new("key", Loc::for_file(Path::new(file), FileKind::Mod, Path::new(file)))
        };
        let (key, injected, other) = (token("a"), token("b"), token("c"));
        let mut block = Block::new(key.loc);
        let value = BV::Value(injected.clone());
        block.add_key_bv(injected.clone(), Comparator::Equals(Single), value);
        for (loc, expected) in [(key.loc, true), (injected.loc, true), (other.loc, false)] {
            assert_eq!(Selection::File(loc.idx).has_part(&key, &block), expected);
        }
        assert!(Selection::All.has_part(&key, &block));
    }
}
