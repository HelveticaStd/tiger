//! A general database of item types. Most game items go here.
//!
//! Items that need special handling are stored separately in the [`Everything`] type.

use std::any::Any;
use std::fmt::Debug;
use std::mem::take;

use as_any::AsAny;
use itertools::Itertools;
use rayon::prelude::*;
use strum::EnumCount;

use crate::block::Block;
use crate::cancel::is_canceled;
use crate::context::ScopeContext;
use crate::dead_code::{CodeGraph, REFERENCED_DB_ITEMS};
use crate::everything::Everything;
use crate::helpers::{TigerHashMap, TigerHashSet, identical_override_untidy};
use crate::item::Item;
use crate::item::ItemExt;
use crate::lowercase::Lowercase;
use crate::parse::inject::{InjectAnnotation, take_inject_annotation};
use crate::report::{ErrorKey, err, untidy, warn};
use crate::selection::Selection;
use crate::text::Text;
use crate::token::Token;
use crate::variables::Variables;
use crate::vic3::item::modifier_block_paths;

pub type FlagValidator = fn(&Token, &Everything);

/// The main database of game items.
#[derive(Debug)]
pub struct Db {
    /// Items with full `DbEntries`, meaning a key and a block for each.
    /// The `Vec` is indexed with an `Item` discriminant.
    database: Vec<TigerHashMap<Text, DbEntry>>,
    /// Items generated as side effects of the full items in `database`.
    /// It allows only a limited form of validation.
    /// The `Vec` is indexed with an `Item` discriminant.
    flags: Vec<(TigerHashSet<Token>, Option<FlagValidator>)>,
    /// Items that have object identity but no usable name
    anonymous: Vec<DbEntry>,
    /// Lowercased names of database items and flags, for case insensitive lookups
    items_lc: Vec<TigerHashSet<Text>>,
    /// Items with a prefix such as `REPLACE:`, waiting for [`Db::apply_prefixed`].
    prefixed: Vec<(Item, DbEntry)>,
}

impl Default for Db {
    fn default() -> Self {
        Self {
            database: (0..Item::COUNT).map(|_| TigerHashMap::default()).collect(),
            flags: (0..Item::COUNT).map(|_| (TigerHashSet::default(), None)).collect(),
            anonymous: Vec::new(),
            items_lc: (0..Item::COUNT).map(|_| TigerHashSet::default()).collect(),
            prefixed: Vec::new(),
        }
    }
}

impl Db {
    /// Add an item to the database. Items with a prefix such as `REPLACE:` are only added when
    /// [`Db::apply_prefixed`] is called.
    pub fn add(&mut self, item: Item, key: Token, block: Block, kind: Box<dyn DbKind>) {
        if item.injectable() && key.as_str().contains(':') {
            self.prefixed.push((item, DbEntry { key, block, kind }));
        } else {
            self.add_inner(item, key, block, kind);
        }
    }

    /// Apply the prefixed items in the order they were added. This must be done after all files are
    /// loaded, because the game lets a prefixed item refer to an item from a later file.
    pub fn apply_prefixed(&mut self) {
        for (item, DbEntry { key, block, kind }) in take(&mut self.prefixed) {
            self.add_inner(item, key, block, kind);
        }
    }

    fn add_inner(&mut self, item: Item, key: Token, block: Block, kind: Box<dyn DbKind>) {
        if let Some((prefix, name)) = key.split_once(':') {
            if !item.injectable() {
                let msg = format!("cannot use prefixes with {item}");
                err(ErrorKey::Prefixes).msg(msg).loc(key).push();
                return;
            }
            match prefix.as_str() {
                "INJECT" => {
                    if let Some(other) = self.database[item as usize].get_mut(name.as_str()) {
                        inject_into(item, &key, other, block, kind);
                    } else {
                        let msg = "injecting into a non-existing item";
                        err(ErrorKey::Prefixes).msg(msg).loc(name).push();
                    }
                }
                "REPLACE" => {
                    if let Some(other) = self.database[item as usize].get(name.as_str()) {
                        let identical = other.block.equivalent(&block);
                        identical_override_untidy(&key, &other.key, identical, &item.to_string());
                        self.add_inner2(item, name, block, kind);
                    } else {
                        let msg = "replacing a non-existing item";
                        err(ErrorKey::Prefixes).msg(msg).loc(name).push();
                    }
                }
                "TRY_INJECT" => {
                    if let Some(other) = self.database[item as usize].get_mut(name.as_str()) {
                        inject_into(item, &key, other, block, kind);
                    }
                }
                "TRY_REPLACE" => {
                    if let Some(other) = self.database[item as usize].get(name.as_str()) {
                        let identical = other.block.equivalent(&block);
                        identical_override_untidy(&key, &other.key, identical, &item.to_string());
                        self.add_inner2(item, name, block, kind);
                    }
                }
                "REPLACE_OR_CREATE" => {
                    if let Some(other) = self.database[item as usize].get(name.as_str()) {
                        let identical = other.block.equivalent(&block);
                        identical_override_untidy(&key, &other.key, identical, &item.to_string());
                    }
                    self.add_inner2(item, name, block, kind);
                }
                "INJECT_OR_CREATE" => {
                    if let Some(other) = self.database[item as usize].get_mut(name.as_str()) {
                        inject_into(item, &key, other, block, kind);
                    } else {
                        self.add_inner2(item, name, block, kind);
                    }
                }
                _ => {
                    let msg = format!("unknown prefix `{prefix}`");
                    err(ErrorKey::Prefixes).msg(msg).loc(prefix).push();
                }
            }
        } else {
            #[allow(clippy::collapsible_else_if)]
            if item.injectable() {
                if let Some(other) = self.database[item as usize].get(key.as_str()) {
                    let msg = format!("must have a prefix such as `REPLACE:` to replace {item}");
                    err(ErrorKey::Prefixes)
                        .msg(msg)
                        .loc(key)
                        .loc_msg(&other.key, "original here")
                        .push();
                } else {
                    self.add_inner2(item, key, block, kind);
                }
            } else {
                if let Some(other) = self.database[item as usize].get(key.as_str()) {
                    let identical = other.block.equivalent(&block);
                    identical_override_untidy(&key, &other.key, identical, &item.to_string());
                }
                self.add_inner2(item, key, block, kind);
            }
        }
    }

    /// Actually add the item to the database, replacing any of the same name that were there before.
    fn add_inner2(&mut self, item: Item, key: Token, block: Block, kind: Box<dyn DbKind>) {
        self.items_lc[item as usize].insert(key.text().lowercased());
        self.database[item as usize].insert(key.text().clone(), DbEntry { key, block, kind });
    }

    pub fn add_flag(&mut self, item: Item, key: Token) {
        self.items_lc[item as usize].insert(key.text().lowercased());
        self.flags[item as usize].0.insert(key);
    }

    pub fn add_subitems(&mut self) {
        for itype in 0..Item::COUNT {
            let queue = take(&mut self.database[itype]);
            for entry in queue.values().sorted_by_key(|e| e.key.loc) {
                entry.kind.add_subitems(&entry.key, &entry.block, self);
            }
            if self.database[itype].is_empty() {
                // The usual case. It should be extremely rare for `add_subitems` to add items of
                // the same item type as its parent.
                self.database[itype] = queue;
            } else {
                self.database[itype].extend(queue);
            }
        }
    }

    pub fn scan_variables(&self, registry: &mut Variables) {
        for map in &self.database {
            for entry in map.values() {
                registry.scan(&entry.block);
            }
        }
    }

    pub fn add_to_graph<'a>(&'a self, graph: &mut CodeGraph<'a>) {
        for (idx, map) in self.database.iter().enumerate() {
            let itype = REFERENCED_DB_ITEMS.iter().find(|&&itype| itype as usize == idx);
            for entry in map.values() {
                if let Some(&itype) = itype {
                    graph.add_item(itype, &entry.key, [&entry.block]);
                } else {
                    graph.add_root(&entry.block);
                }
            }
        }
        for entry in &self.anonymous {
            graph.add_root(&entry.block);
        }
    }

    pub fn validate(&self, data: &Everything, selection: Selection) {
        self.database.par_iter().for_each(|map| {
            map.par_iter().filter(|_| !is_canceled()).for_each(|(_, entry)| {
                // `INJECT:` can add to an item from another file
                if selection.has_part(&entry.key, &entry.block) {
                    entry.kind.validate(&entry.key, &entry.block, data);
                }
            });
        });
        self.flags.par_iter().for_each(|(map, fv)| {
            if let Some(fv) = fv {
                map.par_iter().filter(|flag| selection.has(*flag)).for_each(|flag| {
                    fv(flag, data);
                });
            }
        });
        self.anonymous.par_iter().filter(|entry| selection.has(&entry.key)).for_each(|entry| {
            entry.kind.validate(&entry.key, &entry.block, data);
        });
    }

    pub fn exists(&self, item: Item, key: &str) -> bool {
        self.database[item as usize].contains_key(key) || self.flags[item as usize].0.contains(key)
    }

    pub fn exists_lc(&self, item: Item, key: &Lowercase) -> bool {
        self.items_lc[item as usize].contains(key.as_str())
    }

    pub fn get_item<T: DbKind + Any>(&self, item: Item, key: &str) -> Option<(&Token, &Block, &T)> {
        if let Some(entry) = self.database[item as usize].get(key)
            && let Some(kind) = (*entry.kind).as_any().downcast_ref::<T>()
        {
            return Some((&entry.key, &entry.block, kind));
        }
        None
    }

    pub fn get_key_block(&self, item: Item, key: &str) -> Option<(&Token, &Block)> {
        self.database[item as usize].get(key).map(|entry| (&entry.key, &entry.block))
    }

    pub fn has_property(&self, item: Item, key: &str, property: &str, data: &Everything) -> bool {
        if let Some(entry) = self.database[item as usize].get(key) {
            entry.kind.has_property(&entry.key, &entry.block, property, data)
        } else {
            false
        }
    }

    pub fn validate_call(
        &self,
        item: Item,
        key: &Token,
        block: &Block,
        data: &Everything,
        sc: &mut ScopeContext,
    ) {
        if let Some(entry) = self.database[item as usize].get(key.as_str()) {
            entry.kind.validate_call(&entry.key, &entry.block, key, block, data, sc);
        }
    }

    pub fn validate_use(&self, item: Item, key: &Token, block: &Block, data: &Everything) {
        if let Some(entry) = self.database[item as usize].get(key.as_str()) {
            entry.kind.validate_use(&entry.key, &entry.block, data, key, block);
        }
    }

    pub fn validate_property_use(
        &self,
        item: Item,
        key: &Token,
        data: &Everything,
        property: &Token,
        caller: &str,
    ) {
        if let Some(entry) = self.database[item as usize].get(key.as_str()) {
            entry.kind.validate_property_use(&entry.key, &entry.block, property, caller, data);
        }
    }

    pub fn iter_key_block(&self, itype: Item) -> impl Iterator<Item = (&Token, &Block)> {
        self.database[itype as usize].values().map(|entry| (&entry.key, &entry.block))
    }

    pub fn iter_keys(&self, itype: Item) -> impl Iterator<Item = &Token> {
        self.database[itype as usize]
            .values()
            .map(|entry| &entry.key)
            .chain(self.flags[itype as usize].0.iter())
    }
}

#[derive(Debug)]
pub struct DbEntry {
    key: Token,
    block: Block,
    kind: Box<dyn DbKind>,
}

impl DbEntry {
    fn inject(&mut self, mut block: Block, kind: Box<dyn DbKind>) {
        self.block.append(&mut block);
        self.kind.merge_in(kind);
    }
}

/// The annotation on one injected modifier block, with the annotated modifiers that the block
/// actually contains.
struct AnnotatedBlock {
    path: &'static [&'static str],
    annotation: InjectAnnotation,
    present: Vec<bool>,
}

/// Inject `block` into `other`. For items with modifier blocks, check the summed modifier values
/// against the `#tiger-inject` annotations on the injected modifier blocks, and point out sums
/// that have no annotation.
fn inject_into(item: Item, key: &Token, other: &mut DbEntry, block: Block, kind: Box<dyn DbKind>) {
    let paths = modifier_block_paths(item);
    if paths.is_empty() {
        other.inject(block, kind);
        return;
    }
    // This has to be collected before injecting, because injecting empties `block`.
    let mut annotated = Vec::new();
    for path in paths {
        let existing_blocks = blocks_at_path(&other.key, &other.block, path);
        for (block_key, injected_block) in blocks_at_path(key, &block, path) {
            let annotation = take_inject_annotation(block_key.loc);
            check_unannotated_sums(&existing_blocks, injected_block, annotation.as_ref());
            if let Some(annotation) = annotation {
                let present = annotation
                    .values
                    .iter()
                    .map(|(name, _)| {
                        injected_block.iter_assignments().any(|(k, _)| k.is(name.as_str()))
                    })
                    .collect();
                annotated.push(AnnotatedBlock { path, annotation, present });
            }
        }
    }
    other.inject(block, kind);
    for AnnotatedBlock { path, annotation, present } in annotated {
        let merged: Vec<&Block> =
            blocks_at_path(&other.key, &other.block, path).into_iter().map(|(_, b)| b).collect();
        for ((name, expected), present) in annotation.values.iter().zip(present) {
            if present {
                check_inject_total(name, expected, &merged);
            } else {
                let msg = format!("`{name}` is not in the annotated modifier block");
                err(ErrorKey::InjectedValue).msg(msg).loc(name).push();
            }
        }
    }
}

/// Return the `(key, block)` pairs reached by following the field names in `path` from `block`,
/// which is the item block with key `key`. Each field can occur more than once, so there can be
/// multiple results.
fn blocks_at_path<'a>(
    key: &'a Token,
    block: &'a Block,
    path: &[&str],
) -> Vec<(&'a Token, &'a Block)> {
    let mut blocks = vec![(key, block)];
    for field in path {
        blocks = blocks
            .into_iter()
            .flat_map(|(_, b)| b.iter_definitions().filter(|(k, _)| k.is(field)))
            .collect();
    }
    blocks
}

/// Report numeric modifiers in `injected` that are summed with a value already in the
/// corresponding `existing` modifier blocks, without being listed in `annotation`.
fn check_unannotated_sums(
    existing: &[(&Token, &Block)],
    injected: &Block,
    annotation: Option<&InjectAnnotation>,
) {
    for (name, value) in injected.iter_assignments() {
        if value.get_fixed_number().is_none()
            || annotation.is_some_and(|a| a.values.iter().any(|(k, _)| k.is(name.as_str())))
        {
            continue;
        }
        if let Some((_, original)) = existing.iter().find_map(|(_, b)| {
            b.iter_assignments().find(|(k, v)| k.is(name.as_str()) && v.is_number())
        }) {
            let msg = format!("injected `{name}` missing sum annotation");
            let info = format!(
                "Add `#tiger-inject({name} = <total>)` on the line before the injected modifier block."
            );
            untidy(ErrorKey::InjectedValue)
                .msg(msg)
                .info(info)
                .loc(name)
                .loc_msg(original, "existing value")
                .push();
        }
    }
}

/// Compare the `expected` total of modifier `name` from a `#tiger-inject` annotation with the sum
/// of its values in the `merged` modifier blocks.
fn check_inject_total(name: &Token, expected: &Token, merged: &[&Block]) {
    // The annotation parser only accepts values for which this succeeds.
    let Some(expected_fixed) = expected.get_fixed_number() else { return };
    let fields: Vec<&Token> = merged
        .iter()
        .flat_map(|b| b.iter_assignments())
        .filter(|(k, _)| k.is(name.as_str()))
        .map(|(_, v)| v)
        .collect();
    let mut total = 0;
    for value in &fields {
        if let Some(v) = value.get_fixed_number() {
            total += v;
        } else {
            let msg = format!("cannot check the total of `{name}` because this is not a number");
            warn(ErrorKey::InjectedValue).msg(msg).loc(*value).push();
            return;
        }
    }
    if total != expected_fixed {
        let msg = format!(
            "`{name}` totals {} after injection, but the annotation expects {expected}",
            format_fixed(total)
        );
        let info = "The values of the modifier block that was injected into may have changed.";
        let mut report =
            err(ErrorKey::InjectedValue).msg(msg).info(info).loc_msg(name, "expected total");
        for value in fields {
            report = report.loc_msg(value, "summed value");
        }
        report.push();
    }
}

/// Format a fixed-point number from [`Token::get_fixed_number`] as a decimal.
#[allow(clippy::integer_division)]
fn format_fixed(v: i64) -> String {
    let sign = if v < 0 { "-" } else { "" };
    let whole = v.unsigned_abs() / 100_000;
    let fraction = v.unsigned_abs() % 100_000;
    if fraction == 0 {
        format!("{sign}{whole}")
    } else {
        let fraction = format!("{fraction:05}");
        format!("{sign}{whole}.{}", fraction.trim_end_matches('0'))
    }
}

pub trait DbKind: Debug + AsAny + Sync + Send {
    /// Add additional items that are implied by the current item, for example buildings that add
    /// `BuildingFlag` items. It's done in a separate pass so that items that were later overridden
    /// don't add their subitems.
    fn add_subitems(&self, _key: &Token, _block: &Block, _db: &mut Db) {}

    fn validate(&self, key: &Token, block: &Block, data: &Everything);
    fn has_property(
        &self,
        _key: &Token,
        _block: &Block,
        _property: &str,
        _data: &Everything,
    ) -> bool {
        false
    }
    fn validate_call(
        &self,
        _key: &Token,
        _block: &Block,
        _from: &Token,
        _from_block: &Block,
        _data: &Everything,
        _sc: &mut ScopeContext,
    ) {
    }

    fn validate_use(
        &self,
        _key: &Token,
        _block: &Block,
        _data: &Everything,
        _call_key: &Token,
        _call_block: &Block,
    ) {
    }

    fn validate_property_use(
        &self,
        _key: &Token,
        _block: &Block,
        _property: &Token,
        _caller: &str,
        _data: &Everything,
    ) {
    }

    fn merge_in(&mut self, _other: Box<dyn DbKind>) {}
}
