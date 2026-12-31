use std::path::PathBuf;

use rayon::iter::{IntoParallelRefIterator, ParallelIterator};

use crate::block::Block;
use crate::context::ScopeContext;
use crate::contract::Contract;
use crate::dead_code::CodeGraph;
use crate::effect::validate_effect;
use crate::everything::Everything;
use crate::fileset::{FileEntry, FileHandler};
use crate::helpers::TigerHashMap;
use crate::item::Item;
use crate::on_action::on_action_scopecontext;
use crate::parse::ParserMemory;
use crate::pdxfile::PdxFile;
use crate::scopes::Scopes;
use crate::selection::Selection;
use crate::text::Text;
use crate::token::Token;
use crate::tooltipped::Tooltipped;
use crate::trigger::validate_trigger;
use crate::validate::validate_duration;
use crate::validate::validate_modifiers_with_base;
use crate::validator::Validator;

#[derive(Clone, Debug, Default)]
pub struct OnActions {
    on_actions: TigerHashMap<Text, OnAction>,
}

impl OnActions {
    fn load_item(&mut self, key: Token, block: Block) {
        if let Some(other) = self.on_actions.get_mut(key.as_str()) {
            other.add(key, block);
        } else {
            self.on_actions.insert(key.text().clone(), OnAction::new(key, block));
        }
    }

    pub fn add_script_blocks<'a>(&'a self, blocks: &mut Vec<&'a Block>) {
        for item in self.on_actions.values() {
            for (_, block) in &item.actions {
                blocks.push(block);
            }
        }
    }

    /// The game engine fires the builtin `on_actions`. Others have to be fired by script.
    pub fn add_to_graph<'a>(&'a self, graph: &mut CodeGraph<'a>) {
        for item in self.on_actions.values() {
            let key = &item.actions[0].0;
            let blocks = item.actions.iter().map(|(_, block)| block);
            if on_action_scopecontext(key).is_some() {
                blocks.for_each(|block| graph.add_root(block));
            } else {
                graph.add_item(Item::OnAction, key, blocks);
            }
        }
    }

    pub fn exists(&self, key: &str) -> bool {
        self.on_actions.contains_key(key)
    }

    /// Return the keys of all definitions. An `on_action` can have more than one.
    pub fn iter_keys(&self) -> impl Iterator<Item = &Token> {
        self.on_actions.values().flat_map(|item| item.actions.iter().map(|(key, _)| key))
    }

    pub fn validate(&self, data: &Everything, selection: Selection) {
        self.on_actions.par_iter().for_each(|(_, v)| {
            if v.actions.iter().any(|(key, _)| selection.has(key)) {
                v.validate(data);
            }
        });
    }

    pub fn validate_call(&self, key: &Token, data: &Everything, sc: &mut ScopeContext) {
        if let Some(action) = self.on_actions.get(key.as_str()) {
            action.validate_call(data, sc);
        }
    }
}

impl FileHandler<Block> for OnActions {
    fn subpath(&self) -> PathBuf {
        PathBuf::from("common/on_actions")
    }

    fn load_file(&self, entry: &FileEntry, parser: &ParserMemory) -> Option<Block> {
        if !entry.filename().to_string_lossy().ends_with(".txt") {
            return None;
        }

        PdxFile::read(entry, parser)
    }

    fn handle_file(&mut self, _entry: &FileEntry, mut block: Block) {
        for (key, block) in block.drain_definitions_warn() {
            self.load_item(key, block);
        }
    }
}

#[derive(Clone, Debug)]
/// Actions override in a special way, which is why this struct contains all actions defined under
/// the same name, rather than each new one replacing the prior one.
pub struct OnAction {
    actions: Vec<(Token, Block)>,
    /// Same indices as `actions`
    contracts: Vec<Contract>,
}

impl OnAction {
    pub fn new(key: Token, block: Block) -> Self {
        let contracts = vec![Contract::take_requires(key.loc)];
        Self { actions: vec![(key, block)], contracts }
    }

    pub fn add(&mut self, key: Token, block: Block) {
        self.contracts.push(Contract::take_requires(key.loc));
        self.actions.push((key, block));
    }

    pub fn validate(&self, data: &Everything) {
        let mut seen_trigger = false;
        let mut seen_effect = false;
        for ((key, block), contract) in self.actions.iter().zip(&self.contracts).rev() {
            // Make an sc for each array entry, to make sure it uses the local `key`.
            // This is important to distinguish between vanilla errors and mod errors.
            let mut sc = if let Some(builtin_sc) = on_action_scopecontext(key) {
                builtin_sc
            } else {
                let mut generated_sc = ScopeContext::new(Scopes::non_primitive(), key);
                generated_sc.set_strict_scopes(false);
                generated_sc
            };
            contract.require(data, &mut sc);
            validate_on_action_internal(block, data, &mut sc, &mut seen_trigger, &mut seen_effect);
        }
    }

    /// Revalidate an `on_action` under the given scope context.
    /// It is not necessary to validate anything non scope related,
    /// but in this case it is easier to just call the full function because
    /// everything in an action is scope related.
    pub fn validate_call(&self, data: &Everything, sc: &mut ScopeContext) {
        let mut seen_trigger = false;
        let mut seen_effect = false;
        for ((_, block), contract) in self.actions.iter().zip(&self.contracts).rev() {
            contract.require(data, sc);
            validate_on_action_internal(block, data, sc, &mut seen_trigger, &mut seen_effect);
        }
    }
}

fn validate_on_action_internal(
    block: &Block,
    data: &Everything,
    sc: &mut ScopeContext,
    seen_trigger: &mut bool,
    seen_effect: &mut bool,
) {
    let mut vd = Validator::new(block, data);
    vd.field_validated_block("trigger", |block, data| {
        if !*seen_trigger {
            *seen_trigger = true;
            validate_trigger(block, data, sc, Tooltipped::No);
            sc.record_hint(block, data);
        }
    });
    vd.field_validated_block_sc("weight_multiplier", sc, validate_modifiers_with_base);

    vd.field_validated_block("effect", |block, data| {
        if !*seen_effect {
            *seen_effect = true;
            // The scopes and local variables that are set here don't reach the events and on_actions
            // that are fired below.
            validate_effect(block, data, &mut sc.clone(), Tooltipped::No);
            sc.record_hint(block, data);
        }
    });

    // TODO: multiple random_events blocks in one on_action aren't outright bugged on Vic3,
    // but they might still get merged together into one big event pool. Verify.

    let mut count = 0;
    vd.multi_field_validated_key_block("events", |_, b, data| {
        let mut vd = Validator::new(b, data);
        vd.multi_field_validated_block_sc("delay", sc, validate_duration);
        for token in vd.values() {
            data.verify_exists(Item::Event, token);
            data.event_check_scope(token, sc);
            sc.fire_event(token, data);
        }
        count += 1;
    });
    count = 0;
    vd.multi_field_validated_key_block("random_events", |_, b, data| {
        let mut vd = Validator::new(b, data);
        vd.field_numeric("chance_to_happen"); // TODO: 0 - 100
        vd.field_script_value("chance_of_no_event", sc);
        vd.multi_field_validated_block_sc("delay", sc, validate_duration); // undocumented
        for (_key, token) in vd.integer_values() {
            if token.is("0") {
                continue;
            }
            data.verify_exists(Item::Event, token);
            data.event_check_scope(token, sc);
            sc.fire_event(token, data);
        }
        count += 1;
    });
    count = 0;
    vd.multi_field_validated_key_block("first_valid", |_, b, data| {
        let mut vd = Validator::new(b, data);
        for token in vd.values() {
            data.verify_exists(Item::Event, token);
            data.event_check_scope(token, sc);
            sc.fire_event(token, data);
        }
        count += 1;
    });
    count = 0;
    vd.multi_field_validated_key_block("on_actions", |_, b, data| {
        let mut vd = Validator::new(b, data);
        vd.multi_field_validated_block_sc("delay", sc, validate_duration);
        for token in vd.values() {
            data.verify_exists(Item::OnAction, token);
            sc.fire_action(token, data);
        }
        count += 1;
    });
    count = 0;
    vd.multi_field_validated_key_block("random_on_action", |_, b, data| {
        let mut vd = Validator::new(b, data);
        vd.field_numeric("chance_to_happen"); // TODO: 0 - 100
        vd.field_script_value("chance_of_no_event", sc);
        for (_key, token) in vd.integer_values() {
            if token.is("0") {
                continue;
            }
            data.verify_exists(Item::OnAction, token);
            sc.fire_action(token, data);
        }
        count += 1;
    });
    count = 0;
    vd.multi_field_validated_key_block("first_valid_on_action", |_, b, data| {
        let mut vd = Validator::new(b, data);
        for token in vd.values() {
            data.verify_exists(Item::OnAction, token);
            sc.fire_action(token, data);
        }
        count += 1;
    });
    // TODO: check for infinite fallback loops?
    vd.field_action("fallback", sc);
}

pub fn validate_on_action(block: &Block, data: &Everything, sc: &mut ScopeContext) {
    let mut seen_trigger = false;
    let mut seen_effect = false;
    validate_on_action_internal(block, data, sc, &mut seen_trigger, &mut seen_effect);
}
