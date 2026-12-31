use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Mutex;

use rayon::prelude::*;

use crate::block::{Block, BlockItem, Field};
use crate::context::{Reason, ScopeContext, Signature};
use crate::contract::Contract;
use crate::data::scripted_effects::Effect;
use crate::data::scripted_triggers::Trigger;
use crate::dead_code::CodeGraph;
use crate::everything::Everything;
use crate::fileset::{FileEntry, FileHandler};
use crate::helpers::{TigerHashMap, TigerHashSet, dup_error};
use crate::item::Item;
use crate::parse::ParserMemory;
use crate::pathtable::PathTableIndex;
use crate::pdxfile::PdxFile;
use crate::report::{ErrorKey, err, warn};
use crate::scopes::Scopes;
use crate::selection::Selection;
use crate::text::Text;
use crate::token::Token;

#[derive(Debug, Default)]
#[allow(clippy::struct_field_names)]
pub struct Events {
    /// The events by namespace and number.
    events: TigerHashMap<Text, TigerHashMap<u16, Event>>,
    namespaces: TigerHashSet<Token>,
    triggers: TigerHashMap<(PathTableIndex, Text), Trigger>,
    effects: TigerHashMap<(PathTableIndex, Text), Effect>,
}

impl Events {
    fn load_event(&mut self, key: Token, block: Block) {
        if let Some((key_a, key_b)) = key.as_str().split_once('.')
            && let Ok(id) = u16::from_str(key_b)
        {
            if let Some(other) = self.get_event(key.as_str()) {
                // Earlier events override later ones in vic3.
                // The game will complain but it does work, so don't warn unless warranted.
                if other.key.loc.kind <= key.loc.kind {
                    dup_error(&other.key, &key, "event");
                }
                return;
            }
            let namespace = key.text().slice(0..key_a.len());
            self.events.entry(namespace).or_default().insert(id, Event::new(key, block));
            return;
        }
        let msg = "Event names should be in the form NAMESPACE.NUMBER";
        let info = "where NAMESPACE is the namespace declared at the top of the file, and NUMBER is a series of up to 4 digits.";
        warn(ErrorKey::EventNamespace).msg(msg).info(info).loc(key).push();
    }

    fn load_scripted_trigger(&mut self, key: Token, block: Block) {
        let index = (key.loc.idx, key.text().clone());
        if let Some(other) = self.triggers.get(&index) {
            dup_error(&key, &other.key, "scripted trigger");
        }
        self.triggers.insert(index, Trigger::new(key, block, None));
    }

    fn load_scripted_effect(&mut self, key: Token, block: Block) {
        let index = (key.loc.idx, key.text().clone());
        if let Some(other) = self.effects.get(&index) {
            dup_error(&key, &other.key, "scripted effect");
        }
        self.effects.insert(index, Effect::new(key, block, None));
    }

    pub fn add_script_blocks<'a>(&'a self, blocks: &mut Vec<&'a Block>) {
        for item in self.iter_events() {
            blocks.push(&item.block);
        }
        for item in self.triggers.values() {
            blocks.push(&item.block);
        }
        for item in self.effects.values() {
            blocks.push(&item.block);
        }
    }

    pub fn add_to_graph<'a>(&'a self, graph: &mut CodeGraph<'a>) {
        for item in self.iter_events() {
            graph.add_item(Item::Event, &item.key, [&item.block]);
        }
        for item in self.triggers.values() {
            graph.add_item(Item::ScriptedTrigger, &item.key, [&item.block]);
        }
        for item in self.effects.values() {
            graph.add_item(Item::ScriptedEffect, &item.key, [&item.block]);
        }
    }

    /// Forget the results of earlier validation.
    pub fn clear_caches(&self) {
        for item in self.iter_events() {
            item.visited.lock().unwrap().clear();
        }
        for item in self.triggers.values() {
            item.clear_cache();
        }
        for item in self.effects.values() {
            item.clear_cache();
        }
    }

    fn iter_events(&self) -> impl Iterator<Item = &Event> {
        self.events.values().flat_map(|events| events.values())
    }

    fn get_event(&self, key: &str) -> Option<&Event> {
        let (namespace, id) = key.split_once('.')?;
        self.events.get(namespace)?.get(&u16::from_str(id).ok()?)
    }

    pub fn check_scope(&self, token: &Token, sc: &mut ScopeContext, data: &Everything) {
        if let Some(event) = self.get_event(token.as_str()) {
            sc.expect(event.expects_scope, &Reason::Token(token.clone()), data);
        }
    }

    pub fn namespace_exists(&self, key: &str) -> bool {
        self.namespaces.contains(key)
    }

    pub fn iter_namespace_keys(&self) -> impl Iterator<Item = &Token> {
        self.namespaces.iter()
    }

    pub fn exists(&self, key: &str) -> bool {
        self.get_event(key).is_some()
    }

    pub fn iter_keys(&self) -> impl Iterator<Item = &Token> {
        self.iter_events().map(|item| &item.key)
    }

    pub fn validate(&self, data: &Everything, selection: Selection) {
        for item in self.effects.values().filter(|item| selection.has(&item.key)) {
            item.validate(data);
        }

        for item in self.triggers.values().filter(|item| selection.has(&item.key)) {
            item.validate(data);
        }

        self.events.par_iter().flat_map(|(_, events)| events.par_iter()).for_each(|(_, item)| {
            if selection.has(&item.key) {
                item.validate(data);
            }
        });
    }

    pub fn validate_call(&self, key: &Token, data: &Everything, sc: &mut ScopeContext) {
        if let Some(event) = self.get_event(key.as_str()) {
            event.validate_call(data, sc);
        }
    }
}

impl FileHandler<Block> for Events {
    fn subpath(&self) -> PathBuf {
        PathBuf::from("events")
    }

    fn load_file(&self, entry: &FileEntry, parser: &ParserMemory) -> Option<Block> {
        if !entry.filename().to_string_lossy().ends_with(".txt") {
            return None;
        }

        PdxFile::read(entry, parser)
    }

    fn handle_file(&mut self, _entry: &FileEntry, mut block: Block) {
        #[derive(Copy, Clone)]
        enum Expecting {
            Event,
            ScriptedTrigger,
            ScriptedEffect,
        }

        let mut expecting = Expecting::Event;

        for item in block.drain() {
            if let BlockItem::Field(Field(key, _, bv)) = item {
                if key.is("namespace") {
                    if let Some(value) = bv.expect_into_value() {
                        self.namespaces.insert(value);
                    }
                } else if key.is("scripted_trigger") || key.is("scripted_effect") {
                    let msg = format!("`{key}` should be used without `=`");
                    err(ErrorKey::ParseError).msg(msg).loc(key).push();
                } else if let Some(block) = bv.into_block() {
                    match expecting {
                        Expecting::ScriptedTrigger => {
                            self.load_scripted_trigger(key, block);
                            expecting = Expecting::Event;
                        }
                        Expecting::ScriptedEffect => {
                            self.load_scripted_effect(key, block);
                            expecting = Expecting::Event;
                        }
                        Expecting::Event => {
                            self.load_event(key, block);
                        }
                    }
                } else {
                    let msg = "unknown setting in event file";
                    err(ErrorKey::UnknownField).msg(msg).loc(key).push();
                }
            } else if let Some(key) = item.expect_value() {
                if matches!(expecting, Expecting::Event) && key.is("scripted_trigger") {
                    {
                        let msg =
                            "scripted triggers in event files are not supported in Victoria 3";
                        err(ErrorKey::WrongGame).msg(msg).loc(key).push();
                    }
                    expecting = Expecting::ScriptedTrigger;
                } else if matches!(expecting, Expecting::Event) && key.is("scripted_effect") {
                    {
                        let msg = "scripted effects in event files are not supported in Victoria 3";
                        err(ErrorKey::WrongGame).msg(msg).loc(key).push();
                    }
                    expecting = Expecting::ScriptedEffect;
                } else {
                    err(ErrorKey::Validation)
                        .msg("unexpected token")
                        .info("Did you forget an = ?")
                        .loc(key)
                        .push();
                }
            }
        }
    }
}

#[derive(Debug)]
pub struct Event {
    pub key: Token,
    pub block: Block,
    expects_scope: Scopes,
    expects_from_token: Token,
    visited: Mutex<TigerHashSet<Signature>>,
    contract: Contract,
}

impl Event {
    pub fn new(key: Token, block: Block) -> Self {
        let (expects_scope, expects_from_token) =
            crate::vic3::events::get_event_scope(&key, &block);
        let visited = Mutex::new(TigerHashSet::default());
        let contract = Contract::take_requires(key.loc);
        Self { key, block, expects_scope, expects_from_token, visited, contract }
    }

    pub fn validate(&self, data: &Everything) {
        if let Some((namespace, _)) = self.key.as_str().split_once('.')
            && !data.item_exists(Item::EventNamespace, namespace)
        {
            let msg = format!("event file should start with `namespace = {namespace}`");
            let info = "otherwise the event won't be found in-game";
            err(ErrorKey::EventNamespace).msg(msg).info(info).loc(&self.key).push();
        }

        let mut sc = ScopeContext::new(self.expects_scope, &self.expects_from_token);
        sc.set_strict_scopes(false);
        sc.set_source(&self.key);
        self.contract.require(data, &mut sc);

        crate::vic3::events::validate_event(self, data, &mut sc);
    }

    pub fn validate_call(&self, data: &Everything, sc: &mut ScopeContext) {
        if !self.visited.lock().unwrap().insert(sc.signature(data)) {
            // The event was already visited with an equivalent sc
            return;
        }
        self.contract.require(data, sc);
        crate::vic3::events::validate_event(self, data, sc);
    }
}
