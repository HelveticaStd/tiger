//! Finds out what the words in a script are, so that an editor can highlight them.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::effect::Effect;
use crate::index::completion::{
    ITERATOR_PREFIXES, OpenBlock, Surroundings, argument_symbols, is_link, outer_block,
};
use crate::index::expression::has_expressions;
use crate::index::{BlockKind, Index, Symbol};
use crate::item::Item;
use crate::text::Text;
use crate::trigger::Trigger;
use crate::vic3::tables::effects::find_effect;
use crate::vic3::tables::iterators::find_iterator;
use crate::vic3::tables::modifs::is_builtin_modif;
use crate::vic3::tables::targets::scope_prefix;
use crate::vic3::tables::triggers::find_trigger;

/// The words and blocks of a script file.
#[derive(Debug, Deserialize)]
pub struct Script {
    /// The full path of the file.
    pub path: PathBuf,
    /// Every block comes after the one that contains it.
    pub blocks: Vec<ScriptBlock>,
    pub words: Vec<ScriptWord>,
}

#[derive(Debug, Deserialize)]
pub struct ScriptBlock {
    /// The index of the block that contains this one.
    pub parent: Option<usize>,
    #[serde(flatten)]
    pub block: OpenBlock,
}

#[derive(Debug, Deserialize)]
pub struct ScriptWord {
    /// The index of the block that contains the field.
    pub block: Option<usize>,
    /// The key of the field, if the word is its value or is in a list that is its value. Otherwise
    /// the word is itself a key.
    pub field: Option<String>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HighlightKind {
    /// A part of a scope chain
    Scope,
    /// A trigger or effect of the game
    Builtin,
    /// A scripted effect, trigger, value, list or modifier
    Scripted,
    /// An iterator, or a trigger or effect that contains others
    Control,
    Field,
    Item,
    Variable,
    /// A name that was made with `save_scope_as`
    NamedScope,
    /// One of a fixed list of values
    Choice,
    Localization,
    /// Text in a datafunction expression that is not a known name
    Text,
}

/// What a word or a part of it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Highlight {
    /// The index in [`Script::words`].
    pub word: usize,
    /// The start and length of the part, in bytes.
    pub start: usize,
    pub length: usize,
    pub kind: HighlightKind,
    /// Is this where the name is defined?
    pub definition: bool,
}

/// The parts of one word, with their start and length.
pub(super) type Parts = Vec<(usize, usize, HighlightKind)>;

impl Index {
    /// Describe the words of a script. Unknown names are left out.
    pub fn highlight(&self, script: &Script) -> Vec<Highlight> {
        let known = self.blocks.get(&*script.path);
        let mut places: Vec<Surroundings> = Vec::with_capacity(script.blocks.len());
        for ScriptBlock { parent, block } in &script.blocks {
            let place = match known.and_then(|blocks| blocks.get(&(block.line, block.column))) {
                Some(&(kind, scopes)) => Surroundings::Script(kind, scopes),
                None => match parent.and_then(|parent| places.get(parent)) {
                    Some(parent) => self.enter(parent, &block.key),
                    None => outer_block(&script.path),
                },
            };
            places.push(place);
        }

        let unknown = Surroundings::Unknown;
        let mut found = Vec::new();
        for (index, ScriptWord { block, field, text }) in script.words.iter().enumerate() {
            let place = block.and_then(|block| places.get(block)).unwrap_or(&unknown);
            let mut definition = false;
            let parts = if text.contains('[') && has_expressions(&script.path) {
                self.highlight_expressions(text)
            } else if let Some(field) = field {
                let block = block.and_then(|block| script.blocks.get(block));
                let block_key = block.map_or("", |block| &block.block.key);
                self.value_parts(place, &script.path, block_key, field, text)
            } else if block.is_some() {
                self.key_parts(place, text)
            } else {
                let parts = self.definition_parts(text);
                definition = !parts.is_empty();
                if definition { parts } else { whole(text, HighlightKind::Field) }
            };
            found.extend(parts.into_iter().map(|(start, length, kind)| {
                let definition = definition && kind != HighlightKind::Control;
                Highlight { word: index, start, length, kind, definition }
            }));
        }
        found
    }

    pub(super) fn is_defined(&self, symbol: Symbol, name: &str) -> bool {
        self.definitions.contains_key(&(symbol, Text::from(name.to_owned())))
    }

    fn is_scripted(&self, name: &str) -> bool {
        [Item::ScriptedEffect, Item::ScriptedTrigger, Item::ScriptValue, Item::ScriptedModifier]
            .into_iter()
            .any(|itype| self.is_defined(Symbol::Item(itype), name))
    }

    /// Describe the key of a whole item. It can have a prefix such as `REPLACE:`.
    fn definition_parts(&self, text: &str) -> Parts {
        let start = text.find(':').map_or(0, |i| i + 1);
        let name = &text[start..];
        let kind = if self.is_scripted(name) {
            HighlightKind::Scripted
        } else {
            let name = Text::from(name.to_owned());
            let is_item = Symbol::all().any(|symbol| {
                matches!(symbol, Symbol::Item(itype)
                    if itype != Item::Localization && itype != Item::File)
                    && self.definitions.contains_key(&(symbol, name.clone()))
            });
            if !is_item {
                return Vec::new();
            }
            HighlightKind::Item
        };
        let mut parts = vec![(start, name.len(), kind)];
        if start > 0 {
            parts.push((0, start - 1, HighlightKind::Control));
        }
        parts
    }

    fn key_parts(&self, place: &Surroundings, text: &str) -> Parts {
        let name = text.to_ascii_lowercase();
        if let Surroundings::Script(kind, _) = place {
            if self.is_scripted(text) {
                return whole(text, HighlightKind::Scripted);
            }
            let is_control = match kind {
                BlockKind::Trigger => {
                    find_trigger(&name).map(|(_, trigger)| matches!(trigger, Trigger::Control))
                }
                BlockKind::Effect => find_effect(&name).map(|(_, effect)| {
                    matches!(effect, Effect::Control | Effect::ControlOrLabel | Effect::Vbc(_))
                }),
            };
            if name == "limit" || name == "filter" || is_control == Some(true) {
                return whole(text, HighlightKind::Control);
            }
            if is_control == Some(false) {
                return whole(text, HighlightKind::Builtin);
            }
        }
        if self.is_iterator(&name) {
            return whole(text, HighlightKind::Control);
        }
        if self.is_defined(Symbol::Item(Item::GuiType), text) {
            return whole(text, HighlightKind::Item);
        }
        // Outside of script, a field can have the same name as a scope.
        if matches!(place, Surroundings::Script(..)) || text.contains([':', '.']) {
            let parts = self.chain_parts(text);
            if !parts.is_empty() {
                return parts;
            }
        }
        whole(text, HighlightKind::Field)
    }

    fn is_iterator(&self, name_lc: &str) -> bool {
        ITERATOR_PREFIXES.iter().filter_map(|prefix| name_lc.strip_prefix(prefix)).any(|name| {
            // Such as `every_country_in_europe`
            let region = name.split_once("_in_").map(|(_, region)| region);
            find_iterator(name).is_some()
                || self.is_defined(Symbol::Item(Item::ScriptedList), name)
                || region.is_some_and(|region| {
                    self.is_defined(Symbol::Item(Item::GeographicRegionShortKey), region)
                })
        })
    }

    fn value_parts(
        &self,
        place: &Surroundings,
        path: &Path,
        block_key: &str,
        field: &str,
        text: &str,
    ) -> Parts {
        let field_lc = field.to_ascii_lowercase();
        if text.eq_ignore_ascii_case("yes") || text.eq_ignore_ascii_case("no") {
            return whole(text, HighlightKind::Choice);
        }
        if field_lc == "save_scope_as" || field_lc == "save_temporary_scope_as" {
            return whole(text, HighlightKind::NamedScope);
        }
        // The name can be new, for example in `set_variable = { name = x }`.
        if field_lc == "name" && block_key.to_ascii_lowercase().contains("variable") {
            return whole(text, HighlightKind::Variable);
        }
        let accepts = self.accepted(place, path, field);
        for &symbol in &accepts.symbols {
            if self.is_defined(symbol, text) {
                return whole(text, symbol_kind(symbol));
            }
        }
        if accepts.words.contains(&text) {
            return whole(text, HighlightKind::Choice);
        }
        if accepts.targets || text.contains(':') || is_link(first_part(text)) {
            let parts = self.chain_parts(text);
            if !parts.is_empty() {
                return parts;
            }
        }
        let usage = self.usage_near(path);
        if usage.is_some_and(|usage| usage.choices(&field_lc).any(|choice| choice == text)) {
            return whole(text, HighlightKind::Choice);
        }
        Vec::new()
    }

    /// Describe the parts of a scope chain such as `root.law_type:law_monarchy`, or a single name.
    fn chain_parts(&self, text: &str) -> Parts {
        // Some names have a dot in them.
        if !text.contains(':') && !is_link(first_part(text)) {
            return self.last_part_kind(text).map(|kind| whole(text, kind)).unwrap_or_default();
        }
        let mut parts = Vec::new();
        let mut start = 0;
        for part in text.split('.') {
            if let Some((prefix, arguments)) = part.split_once(':') {
                let prefix_lc = prefix.to_ascii_lowercase();
                if scope_prefix(&prefix_lc).is_some() {
                    parts.push((start, prefix.len(), HighlightKind::Scope));
                }
                let mut start = start + prefix.len() + 1;
                for (position, argument) in arguments.split('|').enumerate() {
                    if let Some(kind) = self.argument_kind(&prefix_lc, position, argument) {
                        parts.push((start, argument.len(), kind));
                    }
                    start += argument.len() + 1;
                }
            } else if is_link(part) {
                parts.push((start, part.len(), HighlightKind::Scope));
            } else if let Some(kind) = self.last_part_kind(part) {
                parts.push((start, part.len(), kind));
            }
            start += part.len() + 1;
        }
        parts
    }

    /// Describe a name that can be at the end of a scope chain.
    fn last_part_kind(&self, name: &str) -> Option<HighlightKind> {
        if self.is_defined(Symbol::Item(Item::ScriptValue), name) {
            Some(HighlightKind::Scripted)
        } else {
            find_trigger(&name.to_ascii_lowercase()).map(|_| HighlightKind::Builtin)
        }
    }

    /// Describe a name after `prefix:`. `position` is the number of arguments before this one.
    fn argument_kind(&self, prefix: &str, position: usize, name: &str) -> Option<HighlightKind> {
        if prefix == "scope" {
            return Some(HighlightKind::NamedScope);
        }
        if prefix == "modifier" {
            let is_modif = is_builtin_modif(name)
                || self.is_defined(Symbol::Item(Item::ModifierTypeDefinition), name);
            return is_modif.then_some(HighlightKind::Field);
        }
        // Local variables are not in the index.
        if prefix == "local_var" {
            return Some(HighlightKind::Variable);
        }
        argument_symbols(prefix, position)
            .into_iter()
            .find(|&symbol| self.is_defined(symbol, name))
            .map(symbol_kind)
    }
}

fn whole(text: &str, kind: HighlightKind) -> Parts {
    vec![(0, text.len(), kind)]
}

fn first_part(text: &str) -> &str {
    text.split('.').next().unwrap_or_default()
}

pub(super) fn symbol_kind(symbol: Symbol) -> HighlightKind {
    match symbol {
        Symbol::Variable(_) => HighlightKind::Variable,
        Symbol::Item(Item::Localization) => HighlightKind::Localization,
        Symbol::Item(
            Item::ScriptedEffect
            | Item::ScriptedTrigger
            | Item::ScriptValue
            | Item::ScriptedList
            | Item::ScriptedModifier,
        ) => HighlightKind::Scripted,
        Symbol::Item(_) => HighlightKind::Item,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fileset::FileKind;
    use crate::index::IndexedFile;
    use crate::scopes::Scopes;
    use crate::token::Loc;

    const PATH: &str = "/mod/common/laws/test.txt";

    /// Describe one word in the known effect block, or outside of all blocks.
    fn highlight(is_inside: bool, field: Option<&str>, text: &str) -> Vec<(String, HighlightKind)> {
        let path = Path::new(PATH);
        let loc = Loc::for_file(path, FileKind::Mod, path);
        let mut index = Index::default();
        index.files.insert(loc.idx, IndexedFile { full: path.into(), local: path.into() });
        for (itype, name) in [
            (Item::LawType, "law_test"),
            (Item::Localization, "law_test"),
            (Item::ScriptedEffect, "test_effect"),
        ] {
            index.define(Symbol::Item(itype), name.into(), loc);
        }
        let block = (BlockKind::Effect, Scopes::Country);
        index.blocks.entry(path.into()).or_default().insert((2, 5), block);

        let block = OpenBlock { key: "effect".to_owned(), line: 2, column: 5 };
        let word = ScriptWord {
            block: is_inside.then_some(0),
            field: field.map(str::to_owned),
            text: text.to_owned(),
        };
        let script = Script {
            path: path.into(),
            blocks: vec![ScriptBlock { parent: None, block }],
            words: vec![word],
        };
        let found = index.highlight(&script);
        found.iter().map(|h| (text[h.start..h.start + h.length].to_owned(), h.kind)).collect()
    }

    #[test]
    fn keys_are_described_by_their_use() {
        use HighlightKind::{Builtin, Control, Field, Scope, Scripted};
        for (text, kind) in [
            ("activate_law", Builtin),
            ("if", Control),
            ("every_scope_state", Control),
            ("capital", Scope),
            ("test_effect", Scripted),
            ("unknown", Field),
        ] {
            assert_eq!(highlight(true, None, text), [(text.to_owned(), kind)]);
        }
    }

    #[test]
    fn chains_are_split() {
        let expected = [
            ("root".to_owned(), HighlightKind::Scope),
            ("law_type".to_owned(), HighlightKind::Scope),
            ("law_test".to_owned(), HighlightKind::Item),
        ];
        assert_eq!(highlight(true, Some("activate_law"), "root.law_type:law_test"), expected);
        // The law doesn't exist
        let found = highlight(true, Some("activate_law"), "law_type:law_tset");
        assert_eq!(found, [("law_type".to_owned(), HighlightKind::Scope)]);
    }

    #[test]
    fn definitions_can_have_a_prefix() {
        let expected = [
            ("law_test".to_owned(), HighlightKind::Item),
            ("REPLACE".to_owned(), HighlightKind::Control),
        ];
        assert_eq!(highlight(false, None, "REPLACE:law_test"), expected);
        assert_eq!(
            highlight(false, None, "namespace"),
            [("namespace".to_owned(), HighlightKind::Field)]
        );
    }
}
