//! Suggests names that fit at a place in a script file.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use strum::IntoEnumIterator;

use crate::effect::Effect;
use crate::index::expression::has_expressions;
use crate::index::usage::{Usage, file_kind};
use crate::index::{BlockKind, Index, Symbol};
use crate::item::{Item, ItemExt};
use crate::scopes::{ArgumentValue, Scopes};
use crate::text::Text;
use crate::trigger::Trigger;
use crate::variables::VarKind;
use crate::vic3::tables::effects::{all_effects, find_effect};
use crate::vic3::tables::iterators::{all_iterators, find_iterator};
use crate::vic3::tables::modifs::{all_modifs, is_builtin_modif};
use crate::vic3::tables::targets::{all_links, all_prefixes, scope_prefix, scope_to_scope};
use crate::vic3::tables::triggers::{all_triggers, find_trigger};

/// Don't return more names than this. It keeps the editor fast.
const MAX_COMPLETIONS: usize = 500;
/// If it's not known what fits, then only suggest names after this many characters.
const MIN_TYPED: usize = 3;

pub(super) const ITERATOR_PREFIXES: [&str; 4] = ["any_", "every_", "ordered_", "random_"];

/// The script before the cursor.
#[derive(Debug, Deserialize)]
pub struct CompletionContext {
    /// The full path of the file.
    pub path: PathBuf,
    /// The blocks that contain the cursor, outermost first.
    pub blocks: Vec<OpenBlock>,
    /// The key of the field, if the cursor is at its value.
    pub field: Option<String>,
    /// The part of the word that is before the cursor, such as `root.owner.cap`.
    pub typed: String,
}

#[derive(Debug, Deserialize)]
pub struct OpenBlock {
    /// It is empty if the block has no key.
    pub key: String,
    /// The location of the opening brace in the latest complete check. Both start at 1, and the
    /// column counts characters. The line is 0 if the block is new.
    pub line: u32,
    pub column: u32,
}

#[derive(Debug, Serialize)]
pub struct Completions<'a> {
    /// The names replace what was typed after this many characters.
    pub start: usize,
    pub items: Vec<Completion<'a>>,
}

#[derive(Debug, Serialize)]
pub struct Completion<'a> {
    pub name: Cow<'a, str>,
    /// For example `law type` or `effect`.
    pub kind: Cow<'static, str>,
    /// The localization for the name.
    pub text: Option<&'a str>,
    /// The arguments and return type of a datafunction.
    pub signature: Option<String>,
}

/// What can be used as a value.
#[derive(Clone, Debug, Default)]
pub(super) struct Accepts {
    pub(super) symbols: Vec<Symbol>,
    /// Can it be a scope chain?
    pub(super) targets: bool,
    pub(super) words: &'static [&'static str],
}

impl Accepts {
    const BOOL: Self = Self { symbols: Vec::new(), targets: false, words: &["yes", "no"] };
    const TARGET: Self = Self { symbols: Vec::new(), targets: true, words: &[] };

    fn item(itype: Item) -> Self {
        Self { symbols: vec![Symbol::Item(itype)], ..Self::default() }
    }

    fn variable(kind: VarKind) -> Self {
        Self { symbols: vec![Symbol::Variable(kind)], ..Self::default() }
    }

    fn value() -> Self {
        Self { targets: true, ..Self::item(Item::ScriptValue) }
    }

    fn is_unknown(&self) -> bool {
        self.symbols.is_empty() && !self.targets && self.words.is_empty()
    }
}

impl From<Trigger> for Accepts {
    fn from(trigger: Trigger) -> Self {
        match trigger {
            Trigger::Boolean => Self::BOOL,
            Trigger::CompareValue
            | Trigger::CompareValueWarnEq
            | Trigger::SetValue
            | Trigger::BlockOrCompareValue(_) => Self::value(),
            Trigger::Scope(_) | Trigger::ScopeOkThis(_) => Self::TARGET,
            Trigger::Item(itype) => Self::item(itype),
            Trigger::ItemOrCompareValue(itype) | Trigger::ScopeOrItem(_, itype) => {
                Self { targets: true, ..Self::item(itype) }
            }
            Trigger::Choice(words) | Trigger::CompareChoice(words) => {
                Self { words, ..Self::default() }
            }
            Trigger::CompareChoiceOrNumber(words) => Self { words, ..Self::value() },
            Trigger::Variable(kind) => Self::variable(kind),
            _ => Self::default(),
        }
    }
}

impl From<Effect> for Accepts {
    fn from(effect: Effect) -> Self {
        match effect {
            Effect::Yes => Self { words: &["yes"], ..Self::default() },
            Effect::Boolean => Self::BOOL,
            Effect::ScriptValue => Self::value(),
            Effect::Scope(_) => Self::TARGET,
            Effect::Item(itype) => Self::item(itype),
            Effect::ScopeOrItem(_, itype) => Self { targets: true, ..Self::item(itype) },
            Effect::ControlOrLabel => Self::item(Item::Localization),
            Effect::Choice(words) => Self { words, ..Self::default() },
            Effect::Variable(kind) => Self::variable(kind),
            _ => Self::default(),
        }
    }
}

/// What is known about the innermost block.
#[derive(Debug)]
pub(super) enum Surroundings {
    /// Triggers or effects, with the scope types of `this`.
    Script(BlockKind, Scopes),
    /// A block with these fields.
    Fields(Vec<(&'static str, Accepts)>),
    Unknown,
}

impl Surroundings {
    fn from_trigger_fields(fields: &[(&'static str, Trigger)]) -> Self {
        // A question mark means that the field is optional.
        let field = |&(name, trigger): &(&'static str, Trigger)| {
            (name.trim_start_matches(['?', '*']), trigger.into())
        };
        Self::Fields(fields.iter().map(field).collect())
    }

    fn this(&self) -> Scopes {
        if let Self::Script(_, scopes) = self { *scopes } else { Scopes::all() }
    }
}

impl Index {
    /// Return the names that fit at the cursor.
    pub fn complete(&self, context: &CompletionContext) -> Completions<'_> {
        if has_expressions(&context.path)
            && let Some(found) = self.complete_expression(&context.typed)
        {
            return found;
        }
        let place = self.surroundings(context);
        let accepts =
            context.field.as_deref().map(|field| self.accepted(&place, &context.path, field));
        let typed = context.typed.as_str();
        if context.blocks.is_empty()
            && context.field.is_none()
            && let Some((prefix, name)) = typed.split_once(':')
            && let Some(symbols) = prefixed_symbols(&context.path, prefix)
        {
            let mut found = Vec::new();
            self.add_symbols(&mut found, &symbols);
            return limit(found, prefix.len() + 1, name);
        }

        let mut separator = typed.rfind(['.', ':', '|']);
        // Some names have a dot in them, for example those of events.
        if !typed.contains(':') && !is_link(typed.split('.').next().unwrap_or_default()) {
            separator = None;
        }
        let start = separator.map_or(0, |i| i + 1);
        let (before, last) = typed.split_at(start);
        let mut found = Vec::new();
        if let Some(chain) = before.strip_suffix('.') {
            let scopes = chain_scopes(chain, place.this());
            add_targets(&mut found, scopes, false);
        } else if let Some((chain, arguments)) = before.rsplit_once(':') {
            let prefix = chain.rsplit('.').next().unwrap_or_default();
            if prefix.eq_ignore_ascii_case("modifier") {
                self.add_modifs(&mut found);
            }
            let symbols = argument_symbols(prefix, arguments.matches('|').count());
            self.add_symbols(&mut found, &symbols);
        } else if let Some(accepts) = accepts {
            if accepts.is_unknown() {
                if let Some(usage) = self.usage_near(&context.path) {
                    let field = context.field.as_deref().unwrap_or_default().to_ascii_lowercase();
                    add_learned(&mut found, usage.choices(&field), "value");
                }
                if last.len() >= MIN_TYPED {
                    self.add_similar(&mut found, last);
                }
            } else {
                self.add_symbols(&mut found, &accepts.symbols);
                add_words(&mut found, accepts.words, "value");
                if accepts.targets {
                    add_targets(&mut found, place.this(), true);
                }
            }
        } else {
            self.add_keys(&mut found, &place, context);
        }
        limit(found, typed[..start].chars().count(), last)
    }

    fn surroundings(&self, context: &CompletionContext) -> Surroundings {
        let known = self.blocks.get(&*context.path);
        let mut place = Surroundings::Unknown;
        for (depth, OpenBlock { key, line, column }) in context.blocks.iter().enumerate() {
            place = match known.and_then(|blocks| blocks.get(&(*line, *column))) {
                Some(&(kind, scopes)) => Surroundings::Script(kind, scopes),
                None if depth == 0 => outer_block(&context.path),
                None => self.enter(&place, key),
            };
        }
        place
    }

    /// Return what is in the block of a field that was added after the latest check.
    pub(super) fn enter(&self, place: &Surroundings, key: &str) -> Surroundings {
        let key = key.to_ascii_lowercase();
        let &Surroundings::Script(kind, scopes) = place else {
            return match key.as_str() {
                "trigger" | "limit" | "filter" => {
                    Surroundings::Script(BlockKind::Trigger, Scopes::all())
                }
                "effect" | "immediate" | "option" => {
                    Surroundings::Script(BlockKind::Effect, Scopes::all())
                }
                _ => Surroundings::Unknown,
            };
        };
        if key == "limit" || key == "filter" {
            return Surroundings::Script(BlockKind::Trigger, scopes);
        }
        // The options of a `random_list` have a number as their key.
        if key.parse::<f64>().is_ok() {
            return Surroundings::Script(kind, scopes);
        }
        for prefix in ITERATOR_PREFIXES {
            if let Some((_, to)) = key.strip_prefix(prefix).and_then(find_iterator) {
                return Surroundings::Script(kind, to);
            }
        }
        let name = Text::from(key.clone());
        let is_scripted =
            |itype| self.definitions.contains_key(&(Symbol::Item(itype), name.clone()));
        match kind {
            BlockKind::Trigger => match find_trigger(&key) {
                Some((_, Trigger::Control)) => return Surroundings::Script(kind, scopes),
                Some((_, Trigger::Block(fields) | Trigger::BlockOrCompareValue(fields))) => {
                    return Surroundings::from_trigger_fields(fields);
                }
                Some(_) => return Surroundings::Unknown,
                None if is_scripted(Item::ScriptedTrigger) => return Surroundings::Unknown,
                None => (),
            },
            BlockKind::Effect => match find_effect(&key) {
                Some((_, Effect::Control | Effect::ControlOrLabel | Effect::Vbc(_))) => {
                    return Surroundings::Script(kind, scopes);
                }
                Some((_, Effect::TargetValue(target, _, value))) => {
                    let fields = vec![(target, Accepts::TARGET), (value, Accepts::value())];
                    return Surroundings::Fields(fields);
                }
                Some((_, Effect::ItemValue(item, itype, value))) => {
                    let fields = vec![(item, Accepts::item(itype)), (value, Accepts::value())];
                    return Surroundings::Fields(fields);
                }
                Some(_) => return Surroundings::Unknown,
                None if is_scripted(Item::ScriptedEffect) => return Surroundings::Unknown,
                None => (),
            },
        }
        Surroundings::Script(kind, chain_scopes(&key, scopes))
    }

    /// Return what can be the value of `field`.
    pub(super) fn accepted(&self, place: &Surroundings, path: &Path, field: &str) -> Accepts {
        let field_lc = field.to_ascii_lowercase();
        let accepts = match place {
            Surroundings::Script(BlockKind::Trigger, _) => {
                find_trigger(&field_lc).map(|(_, trigger)| trigger.into())
            }
            Surroundings::Script(BlockKind::Effect, _) => {
                find_effect(&field_lc).map(|(_, effect)| effect.into())
            }
            Surroundings::Fields(fields) => fields
                .iter()
                .find(|(name, _)| *name == field_lc)
                .map(|(_, accepts)| accepts.clone()),
            Surroundings::Unknown => None,
        };
        if let Some(accepts) = accepts.filter(|accepts| !accepts.is_unknown()) {
            return accepts;
        }
        // Effects such as `set_variable` can be used with a new name or an existing one.
        if field_lc.contains("variable")
            && let Some(kind) = VarKind::from_key(&field_lc)
        {
            return Accepts::variable(kind);
        }
        if field_lc == "using" && path.extension().is_some_and(|ext| ext == "gui") {
            return Accepts::item(Item::GuiTemplate);
        }
        let name = Text::from(field.to_owned());
        for itype in [Item::ScriptedEffect, Item::ScriptedTrigger] {
            if self.definitions.contains_key(&(Symbol::Item(itype), name.clone())) {
                return Accepts::BOOL;
            }
        }
        Accepts { symbols: self.learned_symbols(path, field), ..Accepts::default() }
    }

    /// Return the kinds of names that the mod already uses in fields with this key. Prefer the ones
    /// from the same folder.
    fn learned_symbols(&self, path: &Path, field: &str) -> Vec<Symbol> {
        let Some(used) = self.fields.get(field) else { return Vec::new() };
        let folder = path.parent();
        let mut symbols: Vec<Symbol> = used
            .iter()
            .filter(|(path, _)| Some(&**path) == folder)
            .map(|&(_, symbol)| symbol)
            .collect();
        if symbols.is_empty() {
            for &(_, symbol) in used {
                if !symbols.contains(&symbol) {
                    symbols.push(symbol);
                }
            }
        }
        symbols
    }

    fn add_keys<'a>(
        &'a self,
        found: &mut Vec<Completion<'a>>,
        place: &Surroundings,
        context: &CompletionContext,
    ) {
        let (kind, scopes) = match place {
            Surroundings::Script(kind, scopes) => (*kind, *scopes),
            Surroundings::Fields(fields) => {
                found.extend(fields.iter().map(|&(name, _)| builtin(name, "field")));
                return;
            }
            Surroundings::Unknown => {
                // It can be a list, such as `tags = { a b c }`.
                if let Some(block) = context.blocks.last() {
                    self.add_symbols(found, &self.learned_symbols(&context.path, &block.key));
                    if let Some(usage) = self.usage_near(&context.path) {
                        let is_item = context.blocks.len() == 1;
                        let is_gui = context.path.extension().is_some_and(|ext| ext == "gui");
                        let parent = if is_item || is_gui { "" } else { &block.key };
                        let keys = usage.keys_in(&parent.to_ascii_lowercase()).collect::<Vec<_>>();
                        if keys.iter().any(|key| is_builtin_modif(key)) {
                            self.add_modifs(found);
                        }
                        add_learned(found, keys.into_iter(), "field");
                    }
                }
                return;
            }
        };
        let (scripted, prefixes) = match kind {
            BlockKind::Trigger => {
                for (from, name, trigger) in all_triggers() {
                    let is_usable =
                        !matches!(trigger, Trigger::Removed(..)) && !name.ends_with('(');
                    if is_usable && fits(from, scopes, true) {
                        found.push(builtin(name, "trigger"));
                    }
                }
                (Item::ScriptedTrigger, &ITERATOR_PREFIXES[..1])
            }
            BlockKind::Effect => {
                for (from, name, effect) in all_effects() {
                    if !matches!(effect, Effect::Removed(..)) && fits(from, scopes, true) {
                        found.push(builtin(name, "effect"));
                    }
                }
                (Item::ScriptedEffect, &ITERATOR_PREFIXES[1..])
            }
        };
        self.add_symbols(found, &[Symbol::Item(scripted)]);
        for (from, name, _) in all_iterators() {
            if fits(from, scopes, true) {
                for prefix in prefixes {
                    let name = Cow::Owned(format!("{prefix}{name}"));
                    let kind = "iterator".into();
                    found.push(Completion { name, kind, text: None, signature: None });
                }
            }
        }
        if let (Some(usage), Some(block)) = (self.usage_near(&context.path), context.blocks.last())
        {
            // Some blocks have extra fields, such as `text` in a `custom_tooltip`.
            let keys = usage.keys_in(&block.key.to_ascii_lowercase()).collect::<Vec<_>>();
            let extra = keys.into_iter().filter(|key| !self.is_script(key));
            add_learned(found, extra, "field");
        }
        add_words(found, &["limit"], "field");
        add_targets(found, scopes, true);
    }

    /// Is this the name of a trigger, effect, iterator or scope?
    fn is_script(&self, name: &str) -> bool {
        let name_lc = name.to_ascii_lowercase();
        let is_scripted = |itype| {
            self.definitions.contains_key(&(Symbol::Item(itype), Text::from(name.to_owned())))
        };
        find_trigger(&name_lc).is_some()
            || find_effect(&name_lc).is_some()
            || is_link(&name_lc)
            || ITERATOR_PREFIXES.iter().any(|prefix| name_lc.starts_with(prefix))
            || is_scripted(Item::ScriptedEffect)
            || is_scripted(Item::ScriptedTrigger)
    }

    fn add_modifs<'a>(&'a self, found: &mut Vec<Completion<'a>>) {
        found.extend(all_modifs().map(|name| builtin(name, "modifier type")));
        self.add_symbols(found, &[Symbol::Item(Item::ModifierTypeDefinition)]);
    }

    /// Return the names that are used in the same kind of file.
    pub(super) fn usage_near(&self, path: &Path) -> Option<&Usage> {
        self.usage.get(&file_kind(path)?)
    }

    pub(super) fn add_symbols<'a>(&'a self, found: &mut Vec<Completion<'a>>, symbols: &[Symbol]) {
        if !symbols.is_empty() {
            let names = self.definitions.keys().filter(|(symbol, _)| symbols.contains(symbol));
            found.extend(names.map(|(symbol, name)| self.completion(*symbol, name)));
        }
    }

    /// Add everything with a name that contains `typed`, except for the most numerous kinds.
    fn add_similar<'a>(&'a self, found: &mut Vec<Completion<'a>>, typed: &str) {
        let typed = typed.to_ascii_lowercase();
        for (symbol, name) in self.definitions.keys() {
            if !matches!(symbol, Symbol::Item(Item::Localization | Item::File))
                && name.to_ascii_lowercase().contains(&typed)
            {
                found.push(self.completion(*symbol, name));
            }
        }
    }

    fn completion<'a>(&'a self, symbol: Symbol, name: &'a Text) -> Completion<'a> {
        let text = self.texts.get(name).map(Text::as_str);
        let kind = symbol.to_string().into();
        Completion { name: name.as_str().into(), kind, text, signature: None }
    }
}

pub(super) fn outer_block(path: &Path) -> Surroundings {
    let folder = path.parent().and_then(Path::file_name).unwrap_or_default();
    if folder == "scripted_effects" {
        Surroundings::Script(BlockKind::Effect, Scopes::all())
    } else if folder == "scripted_triggers" {
        Surroundings::Script(BlockKind::Trigger, Scopes::all())
    } else {
        Surroundings::Unknown
    }
}

/// Return the kinds of items that can come after a prefix such as `INJECT:` at the top level of this
/// file. Return `None` if it's not such a prefix.
fn prefixed_symbols(path: &Path, prefix: &str) -> Option<Vec<Symbol>> {
    let is_inject = match prefix {
        "INJECT" | "TRY_INJECT" | "INJECT_OR_CREATE" => true,
        "REPLACE" | "TRY_REPLACE" | "REPLACE_OR_CREATE" => false,
        _ => return None,
    };
    let fits = |itype: Item| {
        let can_inject =
            !matches!(itype, Item::ScriptedEffect | Item::ScriptedModifier | Item::ScriptedTrigger);
        itype.injectable() && (can_inject || !is_inject)
    };
    let folder = path.parent()?;
    let items = Item::iter().filter(|&itype| fits(itype) && folder.ends_with(itype.path()));
    Some(items.map(Symbol::Item).collect())
}

/// Can something that needs one of the scope types in `from` be used on one of those in `scopes`?
/// `is_first` is whether it's at the start of a scope chain.
fn fits(from: Scopes, scopes: Scopes, is_first: bool) -> bool {
    if from == Scopes::None { is_first } else { from.intersects(scopes) }
}

pub(super) fn is_link(part: &str) -> bool {
    let part = part.to_ascii_lowercase();
    matches!(part.as_str(), "root" | "prev" | "this") || scope_to_scope(&part).is_some()
}

/// Return the scope types that a scope chain leads to from `this`.
fn chain_scopes(chain: &str, this: Scopes) -> Scopes {
    chain.split('.').fold(this, |scopes, part| {
        let part = part.to_ascii_lowercase();
        let to = if part == "this" {
            Some(scopes)
        } else if let Some((prefix, _)) = part.split_once(':') {
            scope_prefix(prefix).map(|(_, to, _)| to)
        } else {
            scope_to_scope(&part).map(|(_, to)| to)
        };
        to.unwrap_or(Scopes::all())
    })
}

/// Return the kinds of names that can come after `prefix:`. `position` is the number of arguments
/// before this one.
pub(super) fn argument_symbols(prefix: &str, position: usize) -> Vec<Symbol> {
    let prefix = prefix.to_ascii_lowercase();
    let mut argument = scope_prefix(&prefix).map(|(_, _, argument)| argument);
    if let Some(ArgumentValue::Multiple(arguments)) = argument {
        argument = arguments.get(position).copied();
    }
    match argument {
        Some(ArgumentValue::Item(itype) | ArgumentValue::ScopeOrItem(_, itype)) => {
            vec![Symbol::Item(itype)]
        }
        Some(ArgumentValue::UncheckedValue | ArgumentValue::Identifier(_))
            if position == 0 && (prefix.contains("var") || prefix.contains("list")) =>
        {
            VarKind::from_key(&prefix).map(Symbol::Variable).into_iter().collect()
        }
        _ => Vec::new(),
    }
}

fn builtin(name: &'static str, kind: &'static str) -> Completion<'static> {
    Completion { name: name.into(), kind: kind.into(), text: None, signature: None }
}

fn add_words(found: &mut Vec<Completion>, words: &[&'static str], kind: &'static str) {
    found.extend(words.iter().map(|&word| builtin(word, kind)));
}

fn add_learned<'a, I>(found: &mut Vec<Completion<'a>>, names: I, kind: &'static str)
where
    I: Iterator<Item = &'a str>,
{
    found.extend(names.map(|name| Completion {
        name: name.into(),
        kind: kind.into(),
        text: None,
        signature: None,
    }));
}

/// Add the parts of a scope chain that can be used on `scopes`.
fn add_targets(found: &mut Vec<Completion>, scopes: Scopes, is_first: bool) {
    if is_first {
        add_words(found, &["root", "prev", "this"], "scope");
    }
    for (from, name, _) in all_links() {
        if fits(from, scopes, is_first) && name != "yes" && name != "YES" {
            found.push(builtin(name, "scope"));
        }
    }
    for (from, name) in all_prefixes() {
        if fits(from, scopes, is_first) {
            let name = Cow::Owned(format!("{name}:"));
            found.push(Completion { name, kind: "scope".into(), text: None, signature: None });
        }
    }
}

/// Sort the names. If there are too many, then keep the ones that are most like `typed`.
pub(super) fn limit<'a>(
    mut items: Vec<Completion<'a>>,
    start: usize,
    typed: &str,
) -> Completions<'a> {
    items.sort_unstable_by(|a, b| (&a.name, &a.kind).cmp(&(&b.name, &b.kind)));
    // Some names are both a scope and a trigger.
    items.dedup_by(|a, b| a.name == b.name);
    if items.len() > MAX_COMPLETIONS {
        let typed = typed.to_ascii_lowercase();
        items.retain(|item| item.name.to_ascii_lowercase().contains(&typed));
        items.sort_by_key(|item| !item.name.to_ascii_lowercase().starts_with(&typed));
        items.truncate(MAX_COMPLETIONS);
    }
    Completions { start, items }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fileset::FileKind;
    use crate::index::IndexedFile;
    use crate::token::Loc;

    const PATH: &str = "/mod/common/laws/test.txt";

    fn index() -> Index {
        let path = Path::new(PATH);
        let loc = Loc::for_file(path, FileKind::Mod, path);
        let mut index = Index::default();
        index.files.insert(loc.idx, IndexedFile { full: path.into(), local: path.into() });
        for (itype, name) in [
            (Item::LawType, "law_test"),
            (Item::LawGroup, "lawgroup_test"),
            (Item::Event, "test.1"),
            (Item::ScriptedEffect, "test_effect"),
        ] {
            index.define(Symbol::Item(itype), name.into(), loc);
        }
        index
            .blocks
            .entry(path.into())
            .or_default()
            .insert((2, 5), (BlockKind::Effect, Scopes::Country));
        let used = (path.parent().unwrap().into(), Symbol::Item(Item::LawGroup));
        index.fields.entry("group".to_owned()).or_default().insert(used);
        index
    }

    /// `blocks` are the keys of the blocks inside the known effect block.
    fn complete(blocks: &[&str], field: Option<&str>, typed: &str) -> (usize, Vec<String>) {
        let mut all = vec![OpenBlock { key: "effect".to_owned(), line: 2, column: 5 }];
        all.extend(blocks.iter().map(|&key| OpenBlock { key: key.to_owned(), line: 0, column: 0 }));
        let field = field.map(str::to_owned);
        let context =
            CompletionContext { path: PATH.into(), blocks: all, field, typed: typed.to_owned() };
        let index = index();
        let found = index.complete(&context);
        (found.start, found.items.into_iter().map(|item| item.name.into_owned()).collect())
    }

    fn has(names: &[String], name: &str) -> bool {
        names.iter().any(|n| n == name)
    }

    #[test]
    fn effects_fit_the_scope() {
        let (_, names) = complete(&[], None, "act");
        assert!(has(&names, "activate_law") && !has(&names, "activate_building"));
        let (_, names) = complete(&[], None, "test");
        assert!(has(&names, "test_effect") && !has(&names, "law_test"));
        // Now `this` is a state
        let (_, names) = complete(&["capital"], None, "activate_");
        assert!(has(&names, "activate_building") && !has(&names, "activate_law"));
    }

    #[test]
    fn new_blocks_have_the_right_kind() {
        let (_, names) = complete(&["if", "limit"], None, "has_");
        assert!(has(&names, "has_variable") && !has(&names, "set_variable"));
        let (_, names) = complete(&["if"], None, "set_");
        assert!(has(&names, "set_variable") && !has(&names, "has_variable"));
    }

    #[test]
    fn prefixes_decide_what_comes_after_them() {
        let (start, names) = complete(&[], Some("activate_law"), "root.law_type:la");
        assert_eq!((start, names), (14, vec!["law_test".to_owned()]));
        let (start, names) = complete(&[], Some("activate_law"), "la");
        assert_eq!(start, 0);
        assert!(has(&names, "law_type:") && !has(&names, "law_test"));
    }

    #[test]
    fn injected_items_fit_the_file() {
        let index = index();
        let names = |path: &str, typed: &str| {
            let (blocks, typed) = (Vec::new(), typed.to_owned());
            let context = CompletionContext { path: path.into(), blocks, field: None, typed };
            let found = index.complete(&context);
            let names = found.items.into_iter().map(|item| item.name.into_owned());
            (found.start, names.collect::<Vec<_>>())
        };
        assert_eq!(names(PATH, "INJECT:"), (7, vec!["law_test".to_owned()]));
        assert_eq!(names(PATH, "REPLACE_OR_CREATE:law"), (18, vec!["law_test".to_owned()]));
        let effects = "/mod/common/scripted_effects/test.txt";
        assert_eq!(names(effects, "REPLACE:"), (8, vec!["test_effect".to_owned()]));
        assert_eq!(names(effects, "INJECT:"), (7, vec![]));
    }

    #[test]
    fn modifs_are_suggested_where_others_are_used() {
        let mut index = index();
        let script = "law = { modifier = { country_tax_income_add = 1 } }";
        let block = crate::parse::pdxfile::parse_pdx_internal(script, "test");
        assert!(is_builtin_modif("country_tax_income_add"));
        let law = block.get_field_block("law").unwrap();
        index.usage.entry("common/laws".to_owned()).or_default().learn("", law, false);
        let open = |key: &str| OpenBlock { key: key.to_owned(), line: 0, column: 0 };
        let names = |blocks: &[&str]| {
            let context = CompletionContext {
                path: PATH.into(),
                blocks: blocks.iter().map(|key| open(key)).collect(),
                field: None,
                typed: "country_".to_owned(),
            };
            let found = index.complete(&context);
            found.items.into_iter().map(|item| item.name.into_owned()).collect::<Vec<_>>()
        };
        assert!(names(&["law", "modifier"]).len() > 1);
        assert_eq!(names(&["law"]), ["modifier"]);
    }

    #[test]
    fn fields_accept_what_the_mod_uses_in_them() {
        assert_eq!(complete(&["x"], Some("group"), ""), (0, vec!["lawgroup_test".to_owned()]));
        assert_eq!(complete(&[], Some("unknown"), "test."), (0, vec!["test.1".to_owned()]));
        assert_eq!(complete(&[], Some("unknown"), "te"), (0, vec![]));
    }
}
