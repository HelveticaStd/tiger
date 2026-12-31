use std::mem::take;
use std::path::PathBuf;

use crate::block::{BV, Block};
use crate::context::ScopeContext;
use crate::contract::Contract;
use crate::dead_code::CodeGraph;
use crate::everything::Everything;
use crate::fileset::{FileEntry, FileHandler};
use crate::helpers::{
    BANNED_NAMES, PrefixShould, TigerHashMap, dup_error, exact_dup_error,
    identical_override_untidy, item_prefix_should,
};
use crate::item::Item;
use crate::macros::CallCache;
use crate::parse::ParserMemory;
use crate::pdxfile::PdxFile;
use crate::report::{ErrorKey, err, warn};
use crate::scopes::Scopes;
use crate::script_value::{validate_non_dynamic_script_value, validate_script_value};
use crate::selection::Selection;
use crate::text::Text;
use crate::token::{Loc, Token};

#[derive(Debug, Default)]
pub struct ScriptValues {
    scope_overrides: TigerHashMap<Text, Scopes>,
    items: TigerHashMap<Text, ScriptValue>,
    /// Items with a prefix such as `REPLACE:`, to be loaded after all the others.
    prefixed: Vec<(Token, BV)>,
}

impl ScriptValues {
    fn load_item(&mut self, key: &Token, bv: &BV) {
        if let Some(other) = self.items.get(key.as_str())
            && other.key.loc.kind >= key.loc.kind
        {
            if other.bv.equivalent(bv) {
                exact_dup_error(key, &other.key, "script value");
            } else {
                dup_error(key, &other.key, "script value");
            }
        }
        if BANNED_NAMES.contains(&key.as_str()) {
            let msg = "scriptedvalue has the same name as an important builtin";
            err(ErrorKey::NameConflict).strong().msg(msg).loc(key).push();
        } else {
            match item_prefix_should(Item::ScriptValue, key, |key| {
                self.items.get(key).map(|entry| &entry.key)
            }) {
                PrefixShould::Insert(name) => {
                    if let Some(other) = self.items.get(name.as_str()) {
                        let identical = other.bv.equivalent(bv);
                        identical_override_untidy(&name, &other.key, identical, "script value");
                    }
                    let scope_override = self.scope_overrides.get(name.as_str()).copied();
                    self.items.insert(
                        name.text().clone(),
                        ScriptValue::new(name, bv.clone(), scope_override),
                    );
                }
                PrefixShould::Inject(name) => match bv {
                    BV::Value(value) => {
                        let msg = "cannot inject a simple value";
                        err(ErrorKey::Prefixes).msg(msg).loc(value).push();
                    }
                    BV::Block(block) => {
                        self.items.entry(name.text().clone()).and_modify(
                            |entry| match &mut entry.bv {
                                BV::Value(value) => {
                                    let msg = "cannot inject into a simple value";
                                    err(ErrorKey::Prefixes)
                                        .msg(msg)
                                        .loc(name)
                                        .loc_msg(&*value, "into here")
                                        .push();
                                }
                                BV::Block(old_block) => {
                                    old_block.append(&mut block.clone());
                                }
                            },
                        );
                    }
                },
                PrefixShould::Ignore => (),
            }
        }
    }

    pub fn add_script_blocks<'a>(&'a self, blocks: &mut Vec<&'a Block>) {
        for item in self.items.values() {
            if let Some(block) = item.bv.get_block() {
                blocks.push(block);
            }
        }
    }

    pub fn add_to_graph<'a>(&'a self, graph: &mut CodeGraph<'a>) {
        for item in self.items.values() {
            graph.add_item(Item::ScriptValue, &item.key, [&item.bv]);
        }
    }

    /// Forget the results of earlier validation.
    pub fn clear_caches(&self) {
        for item in self.items.values() {
            item.cache.clear();
        }
    }

    pub fn exists(&self, key: &str) -> bool {
        self.items.contains_key(key)
    }

    pub fn iter_keys(&self) -> impl Iterator<Item = &Token> {
        self.items.values().map(|item| &item.key)
    }

    pub fn validate(&self, data: &Everything, selection: Selection) {
        for item in self.items.values().filter(|item| selection.has(&item.key)) {
            item.validate(data);
        }
    }

    pub fn validate_call(&self, key: &Token, data: &Everything, sc: &mut ScopeContext) {
        if let Some(item) = self.items.get(key.as_str()) {
            item.validate_call(key, data, sc);
        }
    }

    pub fn validate_non_dynamic_call(&self, key: &Token, data: &Everything) {
        if let Some(item) = self.items.get(key.as_str()) {
            item.validate_non_dynamic_call(data);
        }
    }
}

impl FileHandler<Block> for ScriptValues {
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
        PathBuf::from("common/script_values")
    }

    fn load_file(&self, entry: &FileEntry, parser: &ParserMemory) -> Option<Block> {
        if !entry.filename().to_string_lossy().ends_with(".txt") {
            return None;
        }

        PdxFile::read(entry, parser)
    }

    fn handle_file(&mut self, _entry: &FileEntry, block: Block) {
        for (key, bv) in block.iter_assignments_and_definitions_warn() {
            if key.as_str().contains(':') {
                self.prefixed.push((key.clone(), bv.clone()));
            } else {
                self.load_item(key, bv);
            }
        }
    }

    fn finalize(&mut self) {
        for (key, bv) in take(&mut self.prefixed) {
            self.load_item(&key, &bv);
        }
    }
}

#[derive(Debug)]
pub struct ScriptValue {
    key: Token,
    bv: BV,
    cache: CallCache<Loc, ScopeContext>,
    scope_override: Option<Scopes>,
    contract: Contract,
}

impl ScriptValue {
    pub fn new(key: Token, bv: BV, scope_override: Option<Scopes>) -> Self {
        let contract = Contract::take_requires(key.loc);
        Self { key, bv, cache: CallCache::default(), scope_override, contract }
    }

    pub fn cached_compat(&self, key: &Token, sc: &mut ScopeContext, data: &Everything) -> bool {
        self.cache.perform(key.loc, |our_sc| sc.expect_compatibility(our_sc, key, data))
    }

    pub fn validate(&self, data: &Everything) {
        // For some reason, script values can be set to bools as well
        if let Some(token) = self.bv.get_value()
            && (token.is("yes") || token.is("no"))
        {
            return;
        }
        let mut sc = ScopeContext::new_unrooted(Scopes::all(), &self.key);
        sc.set_strict_scopes(false);
        if self.scope_override.is_some() {
            sc.set_no_warn(true);
        }
        self.validate_call(&self.key, data, &mut sc);
    }

    pub fn validate_call(&self, key: &Token, data: &Everything, sc: &mut ScopeContext) {
        if !self.cached_compat(key, sc, data) {
            let mut our_sc = ScopeContext::new_unrooted(Scopes::all(), &self.key);
            our_sc.set_strict_scopes(false);
            our_sc.set_scripted_body(None);
            if self.scope_override.is_some() {
                our_sc.set_no_warn(true);
            }
            self.cache.insert_placeholder(key.loc, our_sc.clone());
            self.contract.require(data, &mut our_sc);
            validate_script_value(&self.bv, data, &mut our_sc);
            if let Some(scopes) = self.scope_override {
                our_sc = ScopeContext::new_unrooted(scopes, key);
                our_sc.set_strict_scopes(false);
            }
            if let Some(block) = self.bv.get_block() {
                our_sc.record_hint(block, data);
            }
            sc.expect_compatibility(&our_sc, key, data);
            self.cache.insert(key.loc, our_sc);
        }
    }

    pub fn validate_non_dynamic_call(&self, data: &Everything) {
        validate_non_dynamic_script_value(&self.bv, data);
    }
}
