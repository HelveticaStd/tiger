//! Find script items that can never run, because nothing the game engine uses leads to them.
//!
//! The items that are only run when other script refers to them (such as scripted effects and events)
//! are the nodes of a graph. Everything else that can contain script is a root. An item is dead if it
//! can't be reached from any root, so items that are only used by other dead items are dead too.
//!
//! References are recognized purely by name, without considering what kind of item is expected in
//! that position. This can cause a dead item to be missed, but it avoids false positives.

use std::str::FromStr;

use crate::block::{BV, Block, BlockItem, Field};
use crate::helpers::{TigerHashMap, TigerHashSet};
use crate::item::Item;
use crate::parse::pdxfile::PdxfileMemory;
use crate::report::{ErrorKey, Severity, report};
use crate::text::Text;
use crate::token::{Loc, Token};

/// The item types in the general database that are only used when something refers to them.
pub const REFERENCED_DB_ITEMS: &[Item] =
    &[Item::CustomLocalization, Item::ScriptedButton, Item::ScriptedGui, Item::ScriptedProgressBar];

const ITERATOR_PREFIXES: &[&str] = &["any_", "every_", "ordered_", "random_"];

/// A piece of script that can refer to items.
#[derive(Clone, Copy, Debug)]
pub enum Body<'a> {
    Value(&'a Token),
    Block(&'a Block),
}

impl<'a> From<&'a Block> for Body<'a> {
    fn from(block: &'a Block) -> Self {
        Body::Block(block)
    }
}

impl<'a> From<&'a BV> for Body<'a> {
    fn from(bv: &'a BV) -> Self {
        match bv {
            BV::Value(token) => Body::Value(token),
            BV::Block(block) => Body::Block(block),
        }
    }
}

#[derive(Debug)]
struct Node<'a> {
    itype: Item,
    key: &'a Token,
    bodies: Vec<Body<'a>>,
    /// The macro parameters taken by the item, if any.
    parms: Vec<Text>,
}

/// A call to an item that takes macro parameters.
#[derive(Debug)]
struct MacroCall {
    node: usize,
    loc: Loc,
    args: Vec<(Text, Token)>,
}

/// The references found in a piece of script.
#[derive(Debug, Default)]
struct References {
    nodes: Vec<usize>,
    calls: Vec<MacroCall>,
}

#[derive(Debug, Default)]
pub struct CodeGraph<'a> {
    nodes: Vec<Node<'a>>,
    /// Items of different types can have the same name.
    names: TigerHashMap<&'a str, Vec<usize>>,
    /// Events are looked up by number, because the number can be written with leading zeroes.
    events: TigerHashMap<(&'a str, u16), usize>,
    /// The script that is used by the game engine.
    root_bodies: Vec<Body<'a>>,
    /// The code blocks from localization.
    root_texts: Vec<&'a str>,
}

impl<'a> CodeGraph<'a> {
    /// Add an item that is only used if something refers to it.
    pub fn add_item(
        &mut self,
        itype: Item,
        key: &'a Token,
        bodies: impl IntoIterator<Item = impl Into<Body<'a>>>,
    ) {
        let bodies: Vec<Body> = bodies.into_iter().map(Into::into).collect();
        let mut parms = Vec::new();
        for body in &bodies {
            if let Body::Block(block) = body {
                parms.extend(block.macro_parms());
            }
        }
        let idx = self.nodes.len();
        if itype == Item::Event {
            if let Some(id) = event_id(key.as_str()) {
                self.events.insert(id, idx);
            }
        } else {
            self.names.entry(key.as_str()).or_default().push(idx);
        }
        self.nodes.push(Node { itype, key, bodies, parms });
    }

    /// Add script that is used by the game engine itself.
    pub fn add_root(&mut self, body: impl Into<Body<'a>>) {
        self.root_bodies.push(body.into());
    }

    /// Return all script that was added, except for localization.
    pub fn bodies(&self) -> impl Iterator<Item = Body<'a>> {
        let items = self.nodes.iter().flat_map(|node| node.bodies.iter().copied());
        items.chain(self.root_bodies.iter().copied())
    }

    /// Add a localization text. Only the code between `[` and `]` can refer to items.
    pub fn add_root_localization(&mut self, text: &'a str) {
        for part in text.split('[').skip(1) {
            self.root_texts.push(part.split(']').next().unwrap_or(part));
        }
    }

    fn scan_name(&self, name: &str, refs: &mut References) {
        if let Some(nodes) = self.names.get(name) {
            refs.nodes.extend(nodes);
        }
        for prefix in ITERATOR_PREFIXES {
            if let Some(nodes) = name.strip_prefix(prefix).and_then(|name| self.names.get(name)) {
                refs.nodes.extend(
                    nodes.iter().filter(|&&idx| self.nodes[idx].itype == Item::ScriptedList),
                );
            }
        }
    }

    /// Look for item names in `text`, which may be a simple name, a scope chain, or gui code.
    fn scan_text(&self, text: &str, refs: &mut References) {
        for word in text.split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))) {
            if word.is_empty() {
                continue;
            }
            self.scan_name(word, refs);
            if let Some(&idx) = event_id(word).and_then(|id| self.events.get(&id)) {
                refs.nodes.push(idx);
            }
            if word.contains(['.', '-']) {
                for part in word.split('.') {
                    self.scan_name(part, refs);
                    if part.contains('-') {
                        part.split('-').for_each(|part| self.scan_name(part, refs));
                    }
                }
            }
        }
    }

    fn scan_block(&self, block: &Block, refs: &mut References) {
        for item in block.iter_items() {
            match item {
                BlockItem::Value(token) => self.scan_text(token.as_str(), refs),
                BlockItem::Block(block) => self.scan_block(block, refs),
                BlockItem::Field(Field(key, _, bv)) => {
                    self.scan_text(key.as_str(), refs);
                    self.scan_body(bv.into(), refs);
                    if let Some(block) = bv.get_block() {
                        self.scan_macro_call(key, block, refs);
                    }
                }
            }
        }
    }

    fn scan_body(&self, body: Body, refs: &mut References) {
        match body {
            Body::Value(token) => self.scan_text(token.as_str(), refs),
            Body::Block(block) => self.scan_block(block, refs),
        }
    }

    /// Record `key = { PARM = arg ... }` if `key` is an item that takes macro parameters.
    fn scan_macro_call(&self, key: &Token, block: &Block, refs: &mut References) {
        for &node in self.names.get(key.as_str()).into_iter().flatten() {
            let parms = &self.nodes[node].parms;
            if parms.is_empty() {
                continue;
            }
            let args: Option<Vec<_>> = parms
                .iter()
                .map(|parm| block.get_field_value(parm).map(|arg| (parm.clone(), arg.clone())))
                .collect();
            if let Some(args) = args {
                refs.calls.push(MacroCall { node, loc: key.loc, args });
            }
        }
    }

    /// Determine for each node whether it can be reached from the roots.
    fn find_reachable(&self, memory: &PdxfileMemory) -> Vec<bool> {
        let mut reachable = vec![false; self.nodes.len()];
        let mut seen_calls = TigerHashSet::default();

        let mut refs = References::default();
        for &body in &self.root_bodies {
            self.scan_body(body, &mut refs);
        }
        for text in &self.root_texts {
            self.scan_text(text, &mut refs);
        }

        loop {
            if let Some(idx) = refs.nodes.pop() {
                if !reachable[idx] {
                    reachable[idx] = true;
                    for &body in &self.nodes[idx].bodies {
                        self.scan_body(body, &mut refs);
                    }
                }
            } else if let Some(MacroCall { node, loc, args }) = refs.calls.pop() {
                // Names that are built from macro parameters only show up in the expansion.
                let signature: Vec<_> = args.iter().map(|(_, arg)| arg.text().clone()).collect();
                if seen_calls.insert((node, signature)) {
                    for body in &self.nodes[node].bodies {
                        if let Body::Block(block) = body
                            && let Some(expanded) = block.expand_macro(&args, loc, memory)
                        {
                            self.scan_block(&expanded, &mut refs);
                        }
                    }
                }
            } else {
                break;
            }
        }
        reachable
    }

    /// Return the dead items in order of location, each with a dead item that refers to it, if any.
    fn find_dead(&mut self, memory: &PdxfileMemory) -> Vec<(usize, Option<usize>)> {
        let reachable = self.find_reachable(memory);
        let mut dead: Vec<usize> = (0..self.nodes.len()).filter(|&idx| !reachable[idx]).collect();
        dead.sort_by_key(|&idx| self.nodes[idx].key.loc);

        let mut users: TigerHashMap<usize, usize> = TigerHashMap::default();
        for &user in &dead {
            let mut refs = References::default();
            for &body in &self.nodes[user].bodies {
                self.scan_body(body, &mut refs);
            }
            for used in refs.nodes {
                if used != user {
                    users.entry(used).or_insert(user);
                }
            }
        }
        dead.into_iter().map(|idx| (idx, users.get(&idx).copied())).collect()
    }

    /// Find the dead items. The returned value can report them.
    pub fn analyze(mut self, memory: &PdxfileMemory) -> DeadCode<'a> {
        let dead = self.find_dead(memory);
        DeadCode { graph: self, dead }
    }
}

#[derive(Debug)]
pub struct DeadCode<'a> {
    graph: CodeGraph<'a>,
    dead: Vec<(usize, Option<usize>)>,
}

impl DeadCode<'_> {
    pub fn report(&self) {
        for &(idx, user) in &self.dead {
            let Node { itype, key, .. } = &self.graph.nodes[idx];
            let msg = format!("{itype} `{key}` is never used");
            let info = user.map(|user| {
                let Node { itype, key, .. } = &self.graph.nodes[user];
                format!("it is referred to by {itype} `{key}`, but that is never used either")
            });
            report(ErrorKey::UnusedItem, Severity::Untidy).msg(msg).opt_info(info).loc(*key).push();
        }
    }
}

/// Split an event name into its namespace and number.
fn event_id(name: &str) -> Option<(&str, u16)> {
    let (namespace, id) = name.split_once('.')?;
    Some((namespace, u16::from_str(id).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::pdxfile::parse_pdx_internal;

    /// Return the names of the dead items. The `root` item is what the game engine uses.
    /// Items with a `.` in their name are events, and those starting with `list_` are lists.
    fn dead(src: &'static str, localization: &'static str) -> Vec<String> {
        let block = parse_pdx_internal(src, "test");
        let mut graph = CodeGraph::default();
        for Field(key, _, bv) in block.iter_fields() {
            if key.is("root") {
                graph.add_root(bv);
            } else if key.as_str().contains('.') {
                graph.add_item(Item::Event, key, [bv]);
            } else if key.starts_with("list_") {
                graph.add_item(Item::ScriptedList, key, [bv]);
            } else {
                graph.add_item(Item::ScriptedEffect, key, [bv]);
            }
        }
        graph.add_root_localization(localization);
        let dead = graph.analyze(&PdxfileMemory::default());
        dead.dead.iter().map(|&(idx, _)| dead.graph.nodes[idx].key.to_string()).collect()
    }

    #[test]
    fn follows_references_from_roots() {
        assert_eq!(dead("root = { a = yes } a = { b = yes } b = { } c = { }", ""), ["c"]);
    }

    #[test]
    fn items_used_only_by_dead_items_are_dead() {
        assert_eq!(
            dead("root = { } a = { b = yes } b = { a = yes } c = { c = yes }", ""),
            ["a", "b", "c"]
        );
    }

    #[test]
    fn names_built_from_macro_parameters() {
        let src = "root = { outer = { Y = one } }
            outer = { inner = { X = $Y$ } }
            inner = { do_$X$ = yes trigger_event = ns.$X$ }
            do_one = { }
            do_two = { }";
        assert_eq!(dead(src, ""), ["do_two"]);
    }

    #[test]
    fn events_match_by_number() {
        let src = "root = { trigger_event = { id = ns.01 } title = ns.2.t } ns.1 = { } ns.2 = { }";
        assert_eq!(dead(src, ""), ["ns.2"]);
    }

    #[test]
    fn names_in_scope_chains_and_iterators() {
        let src = "root = { scope:x.a > 1 every_list_b = { } } a = { } list_b = { } list_c = { }";
        assert_eq!(dead(src, ""), ["list_c"]);
    }

    #[test]
    fn only_code_in_localization_counts() {
        let loca = "b [SCOPE.ScriptValue('a')|0] b";
        assert_eq!(dead("a = { } b = { }", loca), ["b"]);
    }
}
