use std::fmt::Debug;
use std::mem::take;
use std::path::PathBuf;

use crate::block::Block;
use crate::context::ScopeContext;
use crate::contract::Contract;
use crate::dead_code::CodeGraph;
use crate::effect::validate_effect_internal;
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
use crate::special_tokens::SpecialTokens;
use crate::text::Text;
use crate::token::Token;
use crate::tooltipped::Tooltipped;
use crate::validate::ListType;
use crate::validator::Validator;
use crate::variables::MacroEffects;

#[derive(Debug, Default)]
pub struct Effects {
    scope_overrides: TigerHashMap<Text, Scopes>,
    items: TigerHashMap<Text, Effect>,
    /// Items with a prefix such as `REPLACE:`, to be loaded after all the others.
    prefixed: Vec<(Token, Block)>,
}

impl Effects {
    fn load_item(&mut self, key: Token, block: Block) {
        if BANNED_NAMES.contains(&key.as_str()) {
            let msg = "scripted effect has the same name as an important builtin";
            err(ErrorKey::NameConflict).strong().msg(msg).loc(key).push();
        } else if let Some(name) =
            limited_item_prefix_should_insert(Item::ScriptedEffect, key, |key| {
                self.items.get(key).map(|entry| &entry.key)
            })
        {
            let scope_override = self.scope_overrides.get(name.as_str()).copied();
            if block.source.is_some() {
                MACRO_MAP.insert_or_get_loc(name.loc);
            }
            if let Some(other) = self.items.get(name.as_str()) {
                let identical = other.block.equivalent(&block);
                identical_override_untidy(&name, &other.key, identical, "scripted effect");
            }
            self.items.insert(name.text().clone(), Effect::new(name, block, scope_override));
        }
    }

    pub fn add_script_blocks<'a>(&'a self, blocks: &mut Vec<&'a Block>) {
        for item in self.items.values() {
            blocks.push(&item.block);
        }
    }

    pub fn add_to_graph<'a>(&'a self, graph: &mut CodeGraph<'a>) {
        for item in self.items.values() {
            graph.add_item(Item::ScriptedEffect, &item.key, [&item.block]);
        }
    }

    /// Return the scripted effects that take macro parameters.
    pub fn macro_effects(&self) -> MacroEffects<'_> {
        self.items.values().map(|item| (item.key.as_str(), &item.block)).collect()
    }

    pub fn exists(&self, key: &str) -> bool {
        self.items.contains_key(key)
    }

    pub fn iter_keys(&self) -> impl Iterator<Item = &Token> {
        self.items.values().map(|item| &item.key)
    }

    pub fn get(&self, key: &str) -> Option<&Effect> {
        self.items.get(key)
    }

    pub fn validate(&self, data: &Everything, selection: Selection) {
        for item in self.items.values().filter(|item| selection.has(&item.key)) {
            item.validate(data);
        }
    }

    /// Forget the results of earlier validation.
    pub fn clear_caches(&self) {
        for item in self.items.values() {
            item.clear_cache();
        }
    }
}

impl FileHandler<Block> for Effects {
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
        PathBuf::from("common/scripted_effects")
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
pub struct Effect {
    pub key: Token,
    pub block: Block,
    cache: MacroCache<(ScopeContext, SpecialTokens, bool)>,
    scope_override: Option<Scopes>,
    contract: Contract,
}

impl Effect {
    pub fn new(key: Token, block: Block, scope_override: Option<Scopes>) -> Self {
        let contract = Contract::take(key.loc);
        Self { key, block, cache: MacroCache::default(), scope_override, contract }
    }

    pub fn clear_cache(&self) {
        self.cache.clear();
    }

    pub fn validate(&self, data: &Everything) {
        if self.block.source.is_none() {
            let mut sc = ScopeContext::new_unrooted(Scopes::all(), &self.key);
            sc.set_strict_scopes(false);
            if self.scope_override.is_some() {
                sc.set_no_warn(true);
            }
            self.validate_call(
                &self.key,
                data,
                &mut sc,
                Tooltipped::No,
                &mut SpecialTokens::none(),
            );
        }
    }

    pub fn validate_call(
        &self,
        key: &Token,
        data: &Everything,
        sc: &mut ScopeContext,
        tooltipped: Tooltipped,
        special_tokens: &mut SpecialTokens,
    ) -> bool {
        let mut has_tooltip = false;
        if !self.cached_compat(key, &[], tooltipped, sc, data, special_tokens, &mut has_tooltip) {
            let mut our_sc = ScopeContext::new_unrooted(Scopes::all(), &self.key);
            our_sc.set_strict_scopes(false);
            our_sc.set_scripted_body(None);
            if self.scope_override.is_some() {
                our_sc.set_no_warn(true);
            }
            self.cache.insert_placeholder(
                key,
                &[],
                tooltipped,
                false,
                (our_sc.clone(), SpecialTokens::none(), false),
            );
            self.contract.require(data, &mut our_sc);
            let mut our_st = SpecialTokens::empty();
            let mut vd = Validator::new(&self.block, data);
            has_tooltip |= validate_effect_internal(
                Lowercase::empty(),
                ListType::None,
                &self.block,
                data,
                &mut our_sc,
                &mut vd,
                tooltipped,
                &mut our_st,
            );
            self.contract.ensure(data, &mut our_sc);
            if let Some(scopes) = self.scope_override {
                our_sc = ScopeContext::new_unrooted(scopes, key);
                our_sc.set_strict_scopes(false);
            }
            our_sc.record_hint(&self.block, data);
            sc.expect_compatibility(&our_sc, key, data);
            special_tokens.merge(&our_st);
            self.cache.insert(key, &[], tooltipped, false, (our_sc, our_st, has_tooltip));
        }
        has_tooltip && tooltipped.is_tooltipped()
    }

    pub fn macro_parms(&self) -> Vec<Text> {
        self.block.macro_parms()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn cached_compat(
        &self,
        key: &Token,
        args: &[(Text, Token)],
        tooltipped: Tooltipped,
        sc: &mut ScopeContext,
        data: &Everything,
        special_tokens: &mut SpecialTokens,
        has_tooltip: &mut bool,
    ) -> bool {
        self.cache.perform(key, args, tooltipped, false, |(our_sc, our_st, ht)| {
            sc.expect_compatibility(our_sc, key, data);
            special_tokens.merge(our_st);
            *has_tooltip |= ht;
        })
    }

    pub fn validate_macro_expansion(
        &self,
        key: &Token,
        args: &[(Text, Token)],
        data: &Everything,
        sc: &mut ScopeContext,
        tooltipped: Tooltipped,
        special_tokens: &mut SpecialTokens,
    ) -> bool {
        let mut has_tooltip = false;
        // Every invocation is treated as different even if the args are the same,
        // because we want to point to the correct one when reporting errors.
        if !self.cached_compat(key, args, tooltipped, sc, data, special_tokens, &mut has_tooltip)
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
            self.cache.insert_placeholder(
                key,
                args,
                tooltipped,
                false,
                (our_sc.clone(), SpecialTokens::none(), false),
            );
            self.contract.require(data, &mut our_sc);
            let mut our_st = SpecialTokens::empty();
            let mut vd = Validator::new(&block, data);
            has_tooltip |= validate_effect_internal(
                Lowercase::empty(),
                ListType::None,
                &block,
                data,
                &mut our_sc,
                &mut vd,
                tooltipped,
                &mut our_st,
            );
            self.contract.ensure(data, &mut our_sc);
            if let Some(scopes) = self.scope_override {
                our_sc = ScopeContext::new_unrooted(scopes, key);
                our_sc.set_strict_scopes(false);
            }

            our_sc.record_hint(&self.block, data);
            sc.expect_compatibility(&our_sc, key, data);
            special_tokens.merge(&our_st);
            self.cache.insert(key, args, tooltipped, false, (our_sc, our_st, has_tooltip));
        }
        has_tooltip && tooltipped.is_tooltipped()
    }
}
