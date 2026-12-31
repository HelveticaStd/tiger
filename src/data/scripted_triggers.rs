use std::mem::take;
use std::path::PathBuf;

use crate::block::Block;
use crate::context::ScopeContext;
use crate::contract::Contract;
use crate::dead_code::CodeGraph;
use crate::everything::Everything;
use crate::fileset::{FileEntry, FileHandler};
use crate::helpers::{
    BANNED_NAMES, TigerHashMap, identical_override_untidy, limited_item_prefix_should_insert,
};
use crate::item::Item;
use crate::lowercase::Lowercase;
use crate::macros::{MACRO_MAP, MacroCache};
use crate::parse::ParserMemory;
use crate::pdxfile::PdxFile;
use crate::report::{ErrorKey, err, warn};
use crate::scopes::Scopes;
use crate::selection::Selection;
use crate::text::Text;
use crate::token::Token;
use crate::tooltipped::Tooltipped;
use crate::trigger::validate_trigger_internal;
use crate::validate::ListType;
use crate::validator::Validator;

#[derive(Debug, Default)]
pub struct Triggers {
    scope_overrides: TigerHashMap<Text, Scopes>,
    items: TigerHashMap<Text, Trigger>,
    /// Items with a prefix such as `REPLACE:`, to be loaded after all the others.
    prefixed: Vec<(Token, Block)>,
}

impl Triggers {
    fn load_item(&mut self, key: Token, block: Block) {
        if BANNED_NAMES.contains(&key.as_str()) {
            let msg = "scripted trigger has the same name as an important builtin";
            err(ErrorKey::NameConflict).strong().msg(msg).loc(key).push();
        } else if let Some(name) =
            limited_item_prefix_should_insert(Item::ScriptedTrigger, key, |key| {
                self.items.get(key).map(|entry| &entry.key)
            })
        {
            let scope_override = self
                .scope_overrides
                .get(name.as_str())
                .copied()
                .or_else(|| builtin_scope_overrides(&name));
            if block.source.is_some() {
                MACRO_MAP.insert_or_get_loc(name.loc);
            }
            if let Some(other) = self.items.get(name.as_str()) {
                let identical = other.block.equivalent(&block);
                identical_override_untidy(&name, &other.key, identical, "scripted trigger");
            }
            self.items.insert(name.text().clone(), Trigger::new(name, block, scope_override));
        }
    }

    pub fn add_script_blocks<'a>(&'a self, blocks: &mut Vec<&'a Block>) {
        for item in self.items.values() {
            blocks.push(&item.block);
        }
    }

    pub fn add_to_graph<'a>(&'a self, graph: &mut CodeGraph<'a>) {
        for item in self.items.values() {
            graph.add_item(Item::ScriptedTrigger, &item.key, [&item.block]);
        }
    }

    /// Forget the results of earlier validation.
    pub fn clear_caches(&self) {
        for item in self.items.values() {
            item.clear_cache();
        }
    }

    pub fn exists(&self, key: &str) -> bool {
        self.items.contains_key(key)
    }

    pub fn iter_keys(&self) -> impl Iterator<Item = &Token> {
        self.items.values().map(|item| &item.key)
    }

    pub fn get(&self, key: &str) -> Option<&Trigger> {
        self.items.get(key)
    }

    pub fn validate(&self, data: &Everything, selection: Selection) {
        for item in self.items.values().filter(|item| selection.has(&item.key)) {
            item.validate(data);
        }
    }
}

impl FileHandler<Block> for Triggers {
    fn config(&mut self, config: &Block) {
        if let Some(block) = config.get_field_block("scope_override") {
            for (key, token) in block.iter_assignments() {
                let mut scopes = Scopes::empty();
                if token.lowercase_is("all") {
                    scopes = Scopes::all();
                } else {
                    for part in token.split('|') {
                        if let Some(scope) = Scopes::from_snake_case(part.as_str()) {
                            scopes |= scope;
                        } else {
                            let msg = format!("unknown scope type `{part}`");
                            warn(ErrorKey::Config).msg(msg).loc(part).push();
                        }
                    }
                }
                self.scope_overrides.insert(key.text().clone(), scopes);
            }
        }
    }

    fn subpath(&self) -> PathBuf {
        PathBuf::from("common/scripted_triggers")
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
pub struct Trigger {
    pub key: Token,
    pub block: Block,
    cache: MacroCache<ScopeContext>,
    scope_override: Option<Scopes>,
    contract: Contract,
}

impl Trigger {
    pub fn new(key: Token, block: Block, scope_override: Option<Scopes>) -> Self {
        let contract = Contract::take_requires(key.loc);
        Self { key, block, cache: MacroCache::default(), scope_override, contract }
    }

    pub fn clear_cache(&self) {
        self.cache.clear();
    }

    pub fn validate(&self, data: &Everything) {
        // We could let triggers get "naturally" validated by being called from other places,
        // but we want to also validate triggers that aren't called from anywhere yet.
        if self.block.source.is_none() {
            let mut sc = ScopeContext::new_unrooted(Scopes::all(), &self.key);
            sc.set_strict_scopes(false);
            if self.scope_override.is_some() {
                sc.set_no_warn(true);
            }
            self.validate_call(&self.key, data, &mut sc, Tooltipped::No, false);
        }
    }

    pub fn validate_call(
        &self,
        key: &Token,
        data: &Everything,
        sc: &mut ScopeContext,
        tooltipped: Tooltipped,
        negated: bool,
    ) {
        if !self.cached_compat(key, &[], tooltipped, negated, sc, data) {
            let mut our_sc = ScopeContext::new_unrooted(Scopes::all(), &self.key);
            our_sc.set_strict_scopes(false);
            our_sc.set_scripted_body(None);
            if self.scope_override.is_some() {
                our_sc.set_no_warn(true);
            }
            self.cache.insert_placeholder(key, &[], tooltipped, negated, our_sc.clone());
            self.contract.require(data, &mut our_sc);
            let vd = Validator::new(&self.block, data);
            validate_trigger_internal(
                Lowercase::empty(),
                ListType::None,
                &self.block,
                data,
                &mut our_sc,
                vd,
                tooltipped,
                negated,
            );
            if let Some(scopes) = self.scope_override {
                our_sc = ScopeContext::new_unrooted(scopes, key);
                our_sc.set_strict_scopes(false);
            }
            our_sc.record_hint(&self.block, data);
            sc.expect_compatibility(&our_sc, key, data);
            sc.adopt_check(&our_sc, data);
            self.cache.insert(key, &[], tooltipped, negated, our_sc);
        }
    }

    pub fn macro_parms(&self) -> Vec<Text> {
        self.block.macro_parms()
    }

    pub fn cached_compat(
        &self,
        key: &Token,
        args: &[(Text, Token)],
        tooltipped: Tooltipped,
        negated: bool,
        sc: &mut ScopeContext,
        data: &Everything,
    ) -> bool {
        self.cache.perform(key, args, tooltipped, negated, |our_sc| {
            sc.expect_compatibility(our_sc, key, data);
            sc.adopt_check(our_sc, data);
        })
    }

    pub fn validate_macro_expansion(
        &self,
        key: &Token,
        args: &[(Text, Token)],
        data: &Everything,
        sc: &mut ScopeContext,
        tooltipped: Tooltipped,
        negated: bool,
    ) {
        // Every invocation is treated as different even if the args are the same,
        // because we want to point to the correct one when reporting errors.
        if !self.cached_compat(key, args, tooltipped, negated, sc, data)
            && let Some(block) = self.block.expand_macro(args, key.loc, &data.parser.pdxfile)
        {
            let mut our_sc = ScopeContext::new_unrooted(Scopes::all(), &self.key);
            our_sc.set_strict_scopes(false);
            our_sc.set_scripted_body(Some(key.loc));
            if self.scope_override.is_some() {
                our_sc.set_no_warn(true);
            }
            // Insert the dummy sc before continuing. That way, if we recurse, we'll hit
            // that dummy context instead of macro-expanding again.
            self.cache.insert_placeholder(key, args, tooltipped, negated, our_sc.clone());
            self.contract.require(data, &mut our_sc);
            let vd = Validator::new(&block, data);
            validate_trigger_internal(
                Lowercase::empty(),
                ListType::None,
                &block,
                data,
                &mut our_sc,
                vd,
                tooltipped,
                negated,
            );
            if let Some(scopes) = self.scope_override {
                our_sc = ScopeContext::new_unrooted(scopes, key);
                our_sc.set_strict_scopes(false);
            }
            our_sc.record_hint(&self.block, data);
            sc.expect_compatibility(&our_sc, key, data);
            sc.adopt_check(&our_sc, data);
            self.cache.insert(key, args, tooltipped, negated, our_sc);
        }
    }
}

const BUILTIN_OVERRIDE_TRIGGERS: &[&str] = &[];

/// There are vanilla triggers that are known to confuse tiger's scope checking.
/// Rather than wait for the user to update their config files, just program them in as defaults,
/// but only if the key is from vanilla. If it's from the mod, they may have implemented the
/// trigger differently.
fn builtin_scope_overrides(key: &Token) -> Option<Scopes> {
    (key.loc.kind.counts_as_vanilla() && BUILTIN_OVERRIDE_TRIGGERS.contains(&key.as_str()))
        .then_some(Scopes::all())
}
