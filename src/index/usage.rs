//! Learns which fields and values are used in which kinds of files, from the files themselves.

use std::path::Path;

use crate::block::{BV, Block, BlockItem, Field};
use crate::helpers::{TigerHashMap, TigerHashSet};

/// If a field has more different values than this, then it's probably not a choice from a list.
const MAX_CHOICES: usize = 30;

/// The names that are used in one kind of file.
#[derive(Debug, Default)]
pub(super) struct Usage {
    /// The keys of the fields inside a block, by the key of the block in lowercase. The key is empty
    /// for the block of a whole item.
    keys: TigerHashMap<String, TigerHashSet<String>>,
    /// The values of a field, by its key in lowercase.
    values: TigerHashMap<String, TigerHashSet<String>>,
}

impl Usage {
    pub fn learn(&mut self, parent: &str, block: &Block, is_gui: bool) {
        for item in block.iter_items() {
            match item {
                BlockItem::Field(Field(key, _, bv)) => {
                    let key_lc = key.as_str().to_ascii_lowercase();
                    if is_word(key.as_str()) {
                        add(&mut self.keys, parent, key.as_str(), usize::MAX);
                        if let BV::Value(value) = bv
                            && is_word(value.as_str())
                        {
                            add(&mut self.values, &key_lc, value.as_str(), MAX_CHOICES + 1);
                        }
                    }
                    if let BV::Block(block) = bv {
                        // Most gui fields can be used in any widget, and widgets can have any name.
                        self.learn(if is_gui { "" } else { &key_lc }, block, is_gui);
                    }
                }
                BlockItem::Block(block) => self.learn(parent, block, is_gui),
                BlockItem::Value(_) => (),
            }
        }
    }

    pub fn keys_in(&self, parent: &str) -> impl Iterator<Item = &str> {
        self.keys.get(parent).into_iter().flatten().map(String::as_str)
    }

    /// Return the values of a field that is a choice from a list.
    pub fn choices(&self, key: &str) -> impl Iterator<Item = &str> {
        let values = self.values.get(key).filter(|values| values.len() <= MAX_CHOICES);
        values.into_iter().flatten().map(String::as_str)
    }
}

fn add(names: &mut TigerHashMap<String, TigerHashSet<String>>, key: &str, name: &str, max: usize) {
    // Nearly all names are known already, so avoid making new strings for those.
    if !names.contains_key(key) {
        names.insert(key.to_owned(), TigerHashSet::default());
    }
    if let Some(names) = names.get_mut(key)
        && names.len() < max
        && !names.contains(name)
    {
        names.insert(name.to_owned());
    }
}

fn is_word(name: &str) -> bool {
    name.starts_with(|c: char| c.is_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// Return the part of the path that determines what kind of file it is, for example `common/laws`.
/// The path can be relative to the mod or not. Return `None` if it's not a known kind.
pub(super) fn file_kind(path: &Path) -> Option<String> {
    let folders: Vec<_> = path.parent()?.iter().map(|part| part.to_string_lossy()).collect();
    let is_main = |name: &str| matches!(name, "common" | "events" | "gfx" | "gui" | "map_data");
    let start = folders.iter().rposition(|name| is_main(name))?;
    match &*folders[start] {
        main @ ("events" | "gui") => Some(main.to_owned()),
        _ => Some(folders[start..].join("/")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::pdxfile::parse_pdx_internal;

    #[test]
    fn names_are_learned_by_block_and_field() {
        let block =
            parse_pdx_internal("a = { b = one 1 = x } A = { c = { b = two } } b = c:X", "test");
        let mut usage = Usage::default();
        usage.learn("", &block, false);
        let sorted = |names: Vec<&str>| {
            let mut names: Vec<_> = names.into_iter().map(str::to_owned).collect();
            names.sort();
            names.join(" ")
        };
        assert_eq!(sorted(usage.keys_in("a").collect()), "b c");
        assert_eq!(sorted(usage.choices("b").collect()), "one two");
        assert_eq!(usage.keys_in("unknown").count(), 0);
    }

    #[test]
    fn kinds_are_the_same_in_the_game_and_mod() {
        let kind = |path: &str| file_kind(Path::new(path));
        let laws = Some("common/laws".to_owned());
        assert_eq!(kind("common/laws/a.txt"), laws);
        assert_eq!(kind("/steamapps/common/Victoria 3/game/common/laws/a.txt"), laws);
        assert_eq!(kind("/mod/gui/panels/a.gui"), Some("gui".to_owned()));
        assert_eq!(kind("/mod/a.txt"), None);
    }
}
