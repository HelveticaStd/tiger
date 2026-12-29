//! Remembers where items are defined and referred to, so that an editor can look them up.

mod completion;
mod expression;
mod highlight;
mod usage;

use std::collections::hash_map::Entry;
use std::fmt::{Display, Formatter};
use std::mem::take;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use strum::IntoEnumIterator;

pub use crate::index::completion::{Completion, CompletionContext, Completions, OpenBlock};
pub use crate::index::highlight::{Highlight, HighlightKind, Script, ScriptBlock, ScriptWord};

use crate::dead_code::Body;
use crate::everything::Everything;
use crate::fileset::FileKind;
use crate::helpers::{TigerHashMap, TigerHashSet};
use crate::index::usage::{Usage, file_kind};
use crate::item::Item;
use crate::pathtable::{PathTable, PathTableIndex};
use crate::scope_hints::describe_scopes;
use crate::scopes::Scopes;
use crate::text::Text;
use crate::token::{Loc, Token};
use crate::variables::{VarKind, VarRef};

/// The kinds of things that have a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Symbol {
    Item(Item),
    Variable(VarKind),
}

impl Symbol {
    fn all() -> impl Iterator<Item = Self> {
        Item::iter().map(Symbol::Item).chain(VarKind::ALL.into_iter().map(Symbol::Variable))
    }
}

impl Display for Symbol {
    fn fmt(&self, f: &mut Formatter) -> std::fmt::Result {
        match self {
            Symbol::Item(itype) => itype.fmt(f),
            Symbol::Variable(kind) => kind.fmt(f),
        }
    }
}

/// A place in the mod that refers to something by name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Reference {
    /// Both start at 1, and the column counts characters.
    line: u32,
    column: u32,
    /// The number of characters.
    length: usize,
    symbol: Symbol,
    name: Text,
    /// Is `name` different from the text at this place? For example, it can have a suffix.
    implied: bool,
}

/// The references that were found during validation. It is `None` if they are not needed.
#[derive(Debug, Default)]
pub(crate) struct References(Option<Mutex<TigerHashSet<(PathTableIndex, Reference)>>>);

impl References {
    pub fn enable(&mut self) {
        self.0 = Some(Mutex::default());
    }

    /// Record that `token` refers to `name`.
    pub fn add(&self, symbol: Symbol, name: &str, token: &Token) {
        if let Some(references) = &self.0
            && token.loc.kind == FileKind::Mod
        {
            let implied = !token.is(name);
            let reference = Reference {
                line: token.loc.line,
                column: token.loc.column,
                length: token.as_str().chars().count(),
                symbol,
                name: if implied { name.to_owned().into() } else { token.text().clone() },
                implied,
            };
            references.lock().unwrap().insert((token.loc.idx, reference));
        }
    }

    pub fn clear(&self) {
        self.take();
    }

    fn take(&self) -> TigerHashSet<(PathTableIndex, Reference)> {
        self.0.as_ref().map(|references| take(&mut *references.lock().unwrap())).unwrap_or_default()
    }
}

/// What a script block consists of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockKind {
    Trigger,
    Effect,
}

type BlockMap<K> = TigerHashMap<K, (BlockKind, Scopes)>;

/// The kinds of the script blocks in the mod, with the scope types of `this`. They are found during
/// validation. It is `None` if they are not needed.
#[derive(Debug, Default)]
pub(crate) struct ScriptBlocks(Option<Mutex<BlockMap<(PathTableIndex, u32, u32)>>>);

impl ScriptBlocks {
    pub fn enable(&mut self) {
        self.0 = Some(Mutex::default());
    }

    /// Is the block at `loc` one to collect?
    pub fn wants(&self, loc: Loc) -> bool {
        self.0.is_some() && loc.kind == FileKind::Mod
    }

    /// A block can be validated more than once. The result has the scope types from all of those.
    pub fn add(&self, loc: Loc, kind: BlockKind, scopes: Scopes) {
        if let Some(blocks) = &self.0 {
            let mut blocks = blocks.lock().unwrap();
            let key = (loc.idx, loc.line, loc.column);
            blocks.entry(key).or_insert((kind, Scopes::empty())).1 |= scopes;
        }
    }

    pub fn clear(&self) {
        self.take();
    }

    fn take(&self) -> BlockMap<(PathTableIndex, u32, u32)> {
        self.0.as_ref().map(|blocks| take(&mut *blocks.lock().unwrap())).unwrap_or_default()
    }
}

/// A place where something is defined.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Definition<'a> {
    /// The full path of the file.
    pub path: &'a Path,
    /// The path inside the game or mod.
    pub local: &'a Path,
    /// Is it in the base game or a DLC?
    pub vanilla: bool,
    /// Both start at 1, and the column counts characters. The line is 0 for the file as a whole.
    pub line: u32,
    pub column: u32,
    /// The number of characters.
    pub length: usize,
}

/// What is known about an item or variable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SymbolInfo<'a> {
    /// For example `law type` or `global variable`.
    pub kind: String,
    pub name: String,
    /// The localization for the name.
    pub text: Option<&'a str>,
    /// The scope types of a variable's value.
    pub value: Option<&'a str>,
    /// The arguments and return type of a datafunction.
    pub signature: Option<String>,
    pub definitions: Vec<Definition<'a>>,
}

/// The definitions of all items and variables, and the references to them in the mod.
///
/// It doesn't depend on the [`Everything`] that it was made from, or on any global state.
#[derive(Debug, Default)]
pub struct Index {
    files: TigerHashMap<PathTableIndex, IndexedFile>,
    definitions: TigerHashMap<(Symbol, Text), Vec<Loc>>,
    /// The references in each file, in order.
    references: TigerHashMap<Arc<Path>, Vec<Reference>>,
    /// The text for each localization key, in one language.
    texts: TigerHashMap<Text, Text>,
    /// The scope types of the values of variables, if they are known.
    values: TigerHashMap<(VarKind, Text), String>,
    /// The script blocks in each file, by the line and column of the opening brace.
    blocks: TigerHashMap<Arc<Path>, BlockMap<(u32, u32)>>,
    /// What the values of fields with a certain key refer to, with the folders that have such fields.
    fields: TigerHashMap<String, TigerHashSet<(Arc<Path>, Symbol)>>,
    /// The fields and values that are used in the game and mod, by [`file_kind`].
    usage: TigerHashMap<String, Usage>,
}

#[derive(Debug)]
struct IndexedFile {
    full: Arc<Path>,
    local: Arc<Path>,
}

impl Index {
    /// Do this after validation. The references are only included if
    /// [`Everything::enable_references`] was called before it, and are moved out of `data`.
    pub fn new(data: &Everything) -> Self {
        let mut index = Self::default();
        for entry in data.fileset.ordered_files() {
            if let Some(idx) = entry.path_idx() {
                let (full, local) = (PathTable::lookup_fullpath(idx), PathTable::lookup_path(idx));
                index.files.insert(idx, IndexedFile { full, local });
                let name = entry.path().to_string_lossy().into_owned();
                index.define(Symbol::Item(Item::File), name.into(), entry.into());
            }
        }
        // The keys of files are only their filenames, so those were done above.
        for itype in Item::iter().filter(|&itype| itype != Item::File) {
            for key in data.iter_keys(itype) {
                index.define(Symbol::Item(itype), key.text().clone(), key.loc);
            }
        }
        for (kind, name, loc) in data.variables.iter_places() {
            index.define(Symbol::Variable(kind), name.clone(), loc);
            if let Entry::Vacant(entry) = index.values.entry((kind, name.clone())) {
                let var = VarRef::global(kind, name.clone());
                if let Some(scopes) = describe_scopes(data.variables.scopes(&var)) {
                    entry.insert(scopes);
                }
            }
        }

        for (key, text) in data.localization.iter_texts() {
            index.texts.entry(key.text().clone()).or_insert_with(|| text.text().clone());
        }

        for (idx, reference) in data.references.take() {
            if let Some(file) = index.files.get(&idx) {
                index.references.entry(Arc::clone(&file.full)).or_default().push(reference);
            }
        }
        for references in index.references.values_mut() {
            references.sort_unstable_by_key(|reference| (reference.line, reference.column));
        }
        for ((idx, line, column), block) in data.script_blocks.take() {
            if let Some(file) = index.files.get(&idx) {
                let blocks = index.blocks.entry(Arc::clone(&file.full)).or_default();
                blocks.insert((line, column), block);
            }
        }
        index.learn_fields();
        for body in data.code_graph().bodies() {
            if let Body::Block(block) = body
                && let Some(file) = index.files.get(&block.loc.idx)
                && let Some(kind) = file_kind(&file.local)
            {
                let is_gui = kind == "gui";
                index.usage.entry(kind).or_default().learn("", block, is_gui);
            }
        }
        index
    }

    fn learn_fields(&mut self) {
        for (path, references) in &self.references {
            // Localization files don't have fields
            let is_script = path.extension().is_some_and(|ext| ext != "yml");
            let Some(folder) = path.parent().filter(|_| is_script) else { continue };
            let folder: Arc<Path> = folder.into();
            for Reference { symbol, name, implied, .. } in references {
                let is_call = [Item::ScriptedEffect, Item::ScriptedTrigger]
                    .map(Symbol::Item)
                    .contains(symbol);
                if !implied
                    && !is_call
                    && let Some(field) = field_before(name.preceding())
                {
                    let used = self.fields.entry(field.to_owned()).or_default();
                    used.insert((Arc::clone(&folder), *symbol));
                }
            }
        }
    }

    fn define(&mut self, symbol: Symbol, name: Text, loc: Loc) {
        // Tiger's own data is not in a file that can be opened
        if self.files.contains_key(&loc.idx) {
            let locs = self.definitions.entry((symbol, name)).or_default();
            // Every language has the same localization keys. One of them is enough.
            if locs.is_empty() || symbol != Symbol::Item(Item::Localization) {
                locs.push(loc);
            }
        }
    }

    /// Find the definitions of what the text at this location refers to. `line` and `column` start
    /// at 1, and `column` counts characters.
    ///
    /// Not all references are known. If there is none at the location, then this returns the
    /// definitions of everything with the name `word`.
    pub fn find_definitions(
        &self,
        path: &Path,
        line: u32,
        column: u32,
        word: &str,
    ) -> Vec<Definition<'_>> {
        self.definitions_of(self.find_symbols(path, line, column, word))
    }

    /// Describe what the text at this location refers to. The parameters are the same as for
    /// [`Self::find_definitions`].
    pub fn describe(&self, path: &Path, line: u32, column: u32, word: &str) -> Vec<SymbolInfo<'_>> {
        let mut symbols = self.find_symbols(path, line, column, word);
        // The localization is shown as part of the other symbols.
        let is_localization = |symbol| symbol == Symbol::Item(Item::Localization);
        if symbols.iter().any(|&(symbol, _)| !is_localization(symbol)) {
            symbols.retain(|&(symbol, _)| !is_localization(symbol));
        }
        symbols
            .into_iter()
            .map(|(symbol, name)| SymbolInfo {
                kind: symbol.to_string(),
                name: name.to_string(),
                text: self.texts.get(&name).map(Text::as_str),
                value: match symbol {
                    Symbol::Variable(kind) => {
                        self.values.get(&(kind, name.clone())).map(String::as_str)
                    }
                    Symbol::Item(_) => None,
                },
                signature: None,
                definitions: self.definitions_of([(symbol, name)]),
            })
            .collect()
    }

    /// Return the names that the location refers to, if they have a definition.
    fn find_symbols(&self, path: &Path, line: u32, column: u32, word: &str) -> Vec<(Symbol, Text)> {
        let references = self.references_at(path, line, column);
        for implied in [false, true] {
            let found: Vec<_> = references
                .iter()
                .filter(|reference| reference.implied == implied)
                .map(|reference| (reference.symbol, reference.name.clone()))
                .filter(|key| self.definitions.contains_key(key))
                .collect();
            if !found.is_empty() {
                return found;
            }
        }
        let word = Text::from(word.to_owned());
        Symbol::all()
            .map(|symbol| (symbol, word.clone()))
            .filter(|key| self.definitions.contains_key(key))
            .collect()
    }

    /// Return the references that contain the location. If they start in different places, then only
    /// return the ones that start last, because those are the most specific.
    fn references_at(&self, path: &Path, line: u32, column: u32) -> &[Reference] {
        let Some(all) = self.references.get(path) else { return &[] };
        let end = all.partition_point(|r| (r.line, r.column) <= (line, column));
        let Some(last) = all[..end].last().filter(|r| r.line == line) else { return &[] };
        let start = all.partition_point(|r| (r.line, r.column) < (last.line, last.column));
        let found = &all[start..end];
        // The location just after the text counts too, because that's where the cursor is after typing.
        let contains = |r: &Reference| (column - r.column) as usize <= r.length;
        if found.iter().any(contains) { found } else { &[] }
    }

    fn definitions_of<I: IntoIterator<Item = (Symbol, Text)>>(
        &self,
        names: I,
    ) -> Vec<Definition<'_>> {
        let mut found = Vec::new();
        for key in names {
            for loc in self.definitions.get(&key).into_iter().flatten() {
                if let Some(IndexedFile { full, local }) = self.files.get(&loc.idx) {
                    let length = if loc.line == 0 { 0 } else { key.1.chars().count() };
                    found.push(Definition {
                        path: full,
                        local,
                        vanilla: loc.kind.counts_as_vanilla(),
                        line: loc.line,
                        column: loc.column,
                        length,
                    });
                }
            }
        }
        found.sort_unstable_by_key(|def| (def.path, def.line, def.column));
        found.dedup();
        found
    }
}

/// Return the key of the field that has its value, or a list with its value, right after `script`.
fn field_before(script: &str) -> Option<&str> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut script = script.trim_end_matches('"').trim_end();
    if !script.ends_with('=') {
        // Skip the earlier values in the list
        script = script.trim_end_matches(|c: char| is_word(c) || c.is_whitespace() || c == '"');
        script = script.strip_suffix('{')?.trim_end();
    }
    let script = script.strip_suffix('=')?.trim_end_matches(['?', '!', '<', '>']).trim_end();
    let field = &script[script.trim_end_matches(is_word).len()..];
    (!field.is_empty()).then_some(field)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> Index {
        let path = Path::new("/index");
        let mut loc = Loc::for_file(path, FileKind::Mod, path);
        let mut index = Index::default();
        index.files.insert(loc.idx, IndexedFile { full: path.into(), local: path.into() });
        for (line, itype, name) in [
            (1, Item::LawType, "law"),
            (2, Item::Country, "GBR"),
            (3, Item::Localization, "law_desc"),
        ] {
            loc.line = line;
            index.define(Symbol::Item(itype), name.into(), loc);
        }
        // Places for `c:GBR.x` at column 1, `GBR` at column 3, and `law` on the next line.
        let reference = |line, column, length, itype, name: &'static str, implied| Reference {
            line,
            column,
            length,
            symbol: Symbol::Item(itype),
            name: name.into(),
            implied,
        };
        let references = vec![
            reference(5, 1, 7, Item::LawType, "law", false),
            reference(5, 3, 3, Item::Country, "GBR", false),
            reference(6, 1, 3, Item::LawType, "missing", false),
            reference(6, 1, 3, Item::Localization, "law_desc", true),
        ];
        index.references.insert(path.into(), references);
        index.texts.insert("law".into(), "The Law".into());
        index.texts.insert("law_desc".into(), "About the law".into());
        index
    }

    fn lines(line: u32, column: u32, word: &str) -> Vec<u32> {
        let index = index();
        let found = index.find_definitions(Path::new("/index"), line, column, word);
        found.iter().map(|definition| definition.line).collect()
    }

    #[test]
    fn the_most_specific_reference_is_used() {
        assert_eq!(lines(5, 2, ""), [1]);
        assert_eq!(lines(5, 3, ""), [2]);
        assert_eq!(lines(5, 6, ""), [2]);
    }

    #[test]
    fn fields_are_found_from_their_values() {
        assert_eq!(field_before("a = 1\nb ?= "), Some("b"));
        assert_eq!(field_before("b = \""), Some("b"));
        assert_eq!(field_before("b = {\n\tone two\n\t"), Some("b"));
        assert_eq!(field_before("b = { c = d "), None);
        assert_eq!(field_before("b = law_type:"), None);
    }

    #[test]
    fn descriptions_have_the_localization() {
        let mut index = index();
        let (path, idx) = (Path::new("/index"), *index.files.keys().next().unwrap());
        let loc = Loc { idx, kind: FileKind::Mod, line: 4, column: 1, link_idx: None };
        index.define(Symbol::Item(Item::Localization), "law".into(), loc);
        let describe = |line, word| {
            let found = index.describe(path, line, 1, word);
            found.iter().map(|info| (info.kind.clone(), info.text)).collect::<Vec<_>>()
        };
        assert_eq!(describe(9, "law"), [("law type".to_owned(), Some("The Law"))]);
        assert_eq!(describe(6, ""), [("localization".to_owned(), Some("About the law"))]);
    }

    #[test]
    fn other_names_are_used_if_there_is_no_definition() {
        assert_eq!(lines(6, 1, "law"), [3]);
        assert_eq!(lines(7, 1, "law"), [1]);
        assert_eq!(lines(7, 1, "unknown"), [0; 0]);
    }
}
