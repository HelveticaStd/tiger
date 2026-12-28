use std::mem::take;
use std::path::PathBuf;

use crate::block::Block;
use crate::context::ScopeContext;
use crate::dead_code::CodeGraph;
use crate::everything::Everything;
use crate::fileset::{FileEntry, FileHandler};
use crate::helpers::{
    BANNED_NAMES, TigerHashMap, identical_override_untidy, limited_item_prefix_should_insert,
};
use crate::item::Item;
use crate::macros::{MACRO_MAP, MacroCache};
use crate::parse::ParserMemory;
use crate::pdxfile::PdxFile;
use crate::report::{ErrorKey, err};
use crate::scopes::Scopes;
use crate::selection::Selection;
use crate::text::Text;
use crate::token::Token;
use crate::tooltipped::Tooltipped;
use crate::validate::{validate_modifiers, validate_scripted_modifier_calls};
use crate::validator::Validator;
use crate::variables::Variables;

#[derive(Debug, Default)]
pub struct ScriptedModifiers {
    scripted_modifiers: TigerHashMap<Text, ScriptedModifier>,
    /// Items with a prefix such as `REPLACE:`, to be loaded after all the others.
    prefixed: Vec<(Token, Block)>,
}

impl ScriptedModifiers {
    fn load_item(&mut self, key: Token, block: Block) {
        if BANNED_NAMES.contains(&key.as_str()) {
            let msg = "scripted modifier has the same name as an important builtin";
            err(ErrorKey::NameConflict).strong().msg(msg).loc(key).push();
        } else if let Some(name) =
            limited_item_prefix_should_insert(Item::ScriptedModifier, key, |key| {
                // TODO: here and in triggers and effects, get rid of the clone somehow.
                self.scripted_modifiers.get(key).map(|entry| &entry.key)
            })
        {
            if block.source.is_some() {
                MACRO_MAP.insert_or_get_loc(name.loc);
            }
            if let Some(other) = self.scripted_modifiers.get(name.as_str()) {
                let identical = other.block.equivalent(&block);
                identical_override_untidy(&name, &other.key, identical, "scripted modifier");
            }
            self.scripted_modifiers.insert(name.text().clone(), ScriptedModifier::new(name, block));
        }
    }

    pub fn scan_variables(&self, registry: &mut Variables) {
        for item in self.scripted_modifiers.values() {
            registry.scan(&item.block);
        }
    }

    pub fn add_to_graph<'a>(&'a self, graph: &mut CodeGraph<'a>) {
        for item in self.scripted_modifiers.values() {
            graph.add_item(Item::ScriptedModifier, &item.key, [&item.block]);
        }
    }

    /// Forget the results of earlier validation.
    pub fn clear_caches(&self) {
        for item in self.scripted_modifiers.values() {
            item.cache.clear();
        }
    }

    pub fn exists(&self, key: &str) -> bool {
        self.scripted_modifiers.contains_key(key)
    }

    pub fn iter_keys(&self) -> impl Iterator<Item = &Token> {
        self.scripted_modifiers.values().map(|item| &item.key)
    }

    pub fn get(&self, key: &str) -> Option<&ScriptedModifier> {
        self.scripted_modifiers.get(key)
    }

    pub fn validate(&self, data: &Everything, selection: Selection) {
        for item in self.scripted_modifiers.values().filter(|item| selection.has(&item.key)) {
            item.validate(data);
        }
    }
}

impl FileHandler<Block> for ScriptedModifiers {
    fn subpath(&self) -> PathBuf {
        PathBuf::from("common/scripted_modifiers")
    }

    fn load_file(&self, entry: &FileEntry, parser: &ParserMemory) -> Option<Block> {
        if !entry.filename().to_string_lossy().ends_with(".txt") {
            return None;
        }

        PdxFile::read(entry, parser)
    }

    fn handle_file(&mut self, _entry: &FileEntry, mut block: Block) {
        for (key, block) in block.drain_definitions_warn() {
            if key.as_str().contains(':') {
                self.prefixed.push((key, block));
            } else {
                self.load_item(key, block);
            }
        }
    }

    fn finalize(&mut self) {
        for (key, block) in take(&mut self.prefixed) {
            self.load_item(key, block);
        }
    }
}

#[derive(Debug)]
pub struct ScriptedModifier {
    pub key: Token,
    block: Block,
    cache: MacroCache<ScopeContext>,
}

impl ScriptedModifier {
    pub fn new(key: Token, block: Block) -> Self {
        Self { key, block, cache: MacroCache::default() }
    }

    pub fn validate(&self, data: &Everything) {
        // Validate the modifiers that aren't macros
        if self.block.source.is_none() {
            let mut sc = ScopeContext::new_unrooted(Scopes::all(), &self.key);
            sc.set_strict_scopes(false);
            self.validate_call(&self.key, data, &mut sc);
        }
    }

    pub fn validate_call(&self, key: &Token, data: &Everything, sc: &mut ScopeContext) {
        if !self.cached_compat(key, &[], sc, data) {
            let mut our_sc = ScopeContext::new_unrooted(Scopes::all(), &self.key);
            our_sc.set_strict_scopes(false);
            self.cache.insert_placeholder(key, &[], Tooltipped::No, false, our_sc.clone());
            let mut vd = Validator::new(&self.block, data);
            validate_modifiers(&mut vd, &mut our_sc);
            validate_scripted_modifier_calls(vd, data, &mut our_sc);
            sc.expect_compatibility(&our_sc, key, data);
            self.cache.insert(key, &[], Tooltipped::No, false, our_sc);
        }
    }

    pub fn macro_parms(&self) -> Vec<Text> {
        self.block.macro_parms()
    }

    pub fn cached_compat(
        &self,
        key: &Token,
        args: &[(Text, Token)],
        sc: &mut ScopeContext,
        data: &Everything,
    ) -> bool {
        self.cache.perform(key, args, Tooltipped::No, false, |our_sc| {
            sc.expect_compatibility(our_sc, key, data);
        })
    }

    pub fn validate_macro_expansion(
        &self,
        key: &Token,
        args: &[(Text, Token)],
        data: &Everything,
        sc: &mut ScopeContext,
    ) {
        // Every invocation is treated as different even if the args are the same,
        // because we want to point to the correct one when reporting errors.
        if !self.cached_compat(key, args, sc, data)
            && let Some(block) = self.block.expand_macro(args, key.loc, &data.parser.pdxfile)
        {
            let mut our_sc = ScopeContext::new_unrooted(Scopes::all(), &self.key);
            our_sc.set_strict_scopes(false);
            // Insert the dummy sc before continuing. That way, if we recurse, we'll hit
            // that dummy context instead of macro-expanding again.
            self.cache.insert_placeholder(key, args, Tooltipped::No, false, our_sc.clone());
            let mut vd = Validator::new(&block, data);
            validate_modifiers(&mut vd, &mut our_sc);
            validate_scripted_modifier_calls(vd, data, &mut our_sc);
            sc.expect_compatibility(&our_sc, key, data);
            self.cache.insert(key, args, Tooltipped::No, false, our_sc);
        }
    }
}
