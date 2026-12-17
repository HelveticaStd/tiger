//! A registry of all the script variables that have been defined somewhere.
//!
//! It is filled by scanning all script for the effects that create variables, lists, and maps,
//! and is then used to warn about variables that are read but never set anywhere.
//!
//! Local variables are not handled here. Their lifetime is limited to one script execution, so
//! they are tracked by the [`ScopeContext`](crate::context::ScopeContext) instead.

use std::fmt::{Display, Formatter};

use crate::block::{BV, Block, Comparator, Eq::Single, Field};
use crate::helpers::{TigerHashMap, TigerHashSet};
use crate::parse::pdxfile::PdxfileMemory;
use crate::report::{ErrorKey, warn};
use crate::token::Token;

/// The separate namespaces of non-local script variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VarKind {
    Variable,
    GlobalVariable,
    List,
    GlobalList,
    Map,
    GlobalMap,
}

impl VarKind {
    const ALL: [VarKind; 6] = [
        VarKind::Variable,
        VarKind::GlobalVariable,
        VarKind::List,
        VarKind::GlobalList,
        VarKind::Map,
        VarKind::GlobalMap,
    ];

    /// Deduce the variable namespace from the name of the trigger, effect, iterator or scope
    /// prefix that uses it, such as `has_global_variable_list` or `var`.
    /// Returns `None` for the local variants, which are not handled by the registry.
    pub fn from_key(key: &str) -> Option<Self> {
        let key = key.to_ascii_lowercase();
        if key.contains("local_") {
            return None;
        }
        let global = key.contains("global_");
        let kind = if key.contains("map") {
            if global { VarKind::GlobalMap } else { VarKind::Map }
        } else if key.contains("list") {
            if global { VarKind::GlobalList } else { VarKind::List }
        } else if global {
            VarKind::GlobalVariable
        } else {
            VarKind::Variable
        };
        Some(kind)
    }

    fn index(self) -> usize {
        self as usize
    }

    /// Example effect that creates this kind of variable, for use in messages.
    fn creator(self) -> &'static str {
        match self {
            VarKind::Variable => "set_variable",
            VarKind::GlobalVariable => "set_global_variable",
            VarKind::List => "add_to_variable_list",
            VarKind::GlobalList => "add_to_global_variable_list",
            VarKind::Map => "add_to_variable_map",
            VarKind::GlobalMap => "add_to_global_variable_map",
        }
    }
}

impl Display for VarKind {
    fn fmt(&self, f: &mut Formatter) -> std::fmt::Result {
        let s = match self {
            VarKind::Variable => "variable",
            VarKind::GlobalVariable => "global variable",
            VarKind::List => "variable list",
            VarKind::GlobalList => "global variable list",
            VarKind::Map => "variable map",
            VarKind::GlobalMap => "global variable map",
        };
        f.write_str(s)
    }
}

#[derive(Debug)]
pub struct Variables {
    /// The registered names, one set per [`VarKind`].
    namespaces: [TigerHashSet<&'static str>; 6],

    /// Effect names to look for, mapped to the namespace they create a variable in and the way
    /// to find the variable's name.
    creators: TigerHashMap<&'static str, (VarKind, Extract)>,

    /// Scripted effects that take macro parameters, with their parameter names.
    /// Variable names built from parameters can only be known at the call sites, so calls to
    /// these are expanded and scanned too.
    macro_effects: TigerHashMap<&'static str, (Block, Vec<&'static str>)>,
    /// Calls to `macro_effects` found while scanning, waiting to be expanded.
    pending_calls: Vec<(Token, Vec<(&'static str, Token)>)>,
    /// Calls that were already expanded, by effect name and argument values.
    seen_calls: TigerHashSet<(&'static str, Vec<&'static str>)>,
}

impl Variables {
    pub fn new() -> Self {
        Self {
            namespaces: Default::default(),
            creators: CREATORS.iter().map(|&(effect, kind, ex)| (effect, (kind, ex))).collect(),
            macro_effects: TigerHashMap::default(),
            pending_calls: Vec::new(),
            seen_calls: TigerHashSet::default(),
        }
    }

    /// Tell the registry about a scripted effect that takes macro parameters.
    /// This must be done before scanning.
    pub fn add_macro_effect(&mut self, name: &'static str, block: &Block) {
        let parms = block.macro_parms();
        if !parms.is_empty() {
            self.macro_effects.insert(name, (block.clone(), parms));
        }
    }

    pub fn register(&mut self, kind: VarKind, name: &'static str) {
        self.namespaces[kind.index()].insert(name);
    }

    /// Recursively scan a block for effects that set a variable.
    ///
    /// Inside the bodies of macro effects, names built from `$PARAM$` are not parsed whole, so
    /// what gets registered there is junk; that's harmless. The real names come from expanding
    /// the calls, in [`Self::scan_macro_calls`].
    pub fn scan(&mut self, block: &Block) {
        for Field(key, cmp, bv) in block.iter_fields() {
            if let Some(&(kind, extract)) = self.creators.get(key.as_str()) {
                if matches!(cmp, Comparator::Equals(Single))
                    && let Some(name) = extract.extract(bv)
                {
                    self.register(kind, name);
                }
            } else if let Some(block) = bv.get_block() {
                if let Some((_, parms)) = self.macro_effects.get(key.as_str()) {
                    // Collect the arguments the same way the effect validator does.
                    let args: Option<Vec<_>> = parms
                        .iter()
                        .map(|&parm| block.get_field_value(parm).map(|arg| (parm, arg.clone())))
                        .collect();
                    if let Some(args) = args {
                        self.pending_calls.push((key.clone(), args));
                    }
                }
                // Scope openers can use `?=` as well as `=`, so don't check the comparator here.
                self.scan(block);
            }
        }
    }

    /// Expand and scan the calls to macro effects that were found by [`Self::scan`], including
    /// the calls found inside those expansions.
    pub fn scan_macro_calls(&mut self, memory: &PdxfileMemory) {
        while let Some((key, args)) = self.pending_calls.pop() {
            let signature = (key.as_str(), args.iter().map(|(_, arg)| arg.as_str()).collect());
            if !self.seen_calls.insert(signature) {
                continue;
            }
            if let Some((block, _)) = self.macro_effects.get(key.as_str())
                && let Some(expanded) = block.expand_macro(&args, key.loc, memory)
            {
                self.scan(&expanded);
            }
        }
    }

    pub fn exists(&self, kind: VarKind, name: &str) -> bool {
        self.namespaces[kind.index()].contains(name)
    }

    /// Warn if the variable `name` is never created anywhere in the mod or vanilla.
    /// `info` overrides the explanation in the report.
    pub fn verify_exists(&self, kind: VarKind, name: &Token, info: Option<&str>) {
        // Names with unexpanded macro parameters can't be checked.
        if name.as_str().contains('$') || name.as_str().is_empty() {
            return;
        }
        if !self.exists(kind, name.as_str()) {
            let msg = format!("{kind} `{name}` is never set");
            let info = info.map(str::to_owned).or_else(|| self.suggest(kind, name.as_str()));
            let info = info
                .unwrap_or_else(|| format!("no `{}` or similar effect creates it", kind.creator()));
            warn(ErrorKey::UnknownVariable).msg(msg).info(info).loc(name).push();
        }
    }

    /// If the name exists in one of the other namespaces, the cause is probably a mixup.
    fn suggest(&self, kind: VarKind, name: &str) -> Option<String> {
        VarKind::ALL
            .iter()
            .find(|&&other| other != kind && self.exists(other, name))
            .map(|other| format!("there is a {other} with that name"))
    }
}

#[derive(Debug, Clone, Copy)]
enum Extract {
    Field(&'static str),
    AssignOrField(&'static str),
}

impl Extract {
    pub fn extract(&self, bv: &BV) -> Option<&'static str> {
        match (self, bv) {
            (Self::AssignOrField(_), BV::Value(name)) => Some(name.as_str()),
            (Self::Field(field) | Self::AssignOrField(field), BV::Block(block)) => {
                // The game accepts `Name = ` too, so look up the field case-insensitively.
                // The last one wins, as with other fields.
                block
                    .iter_fields()
                    .filter(|Field(key, _, _)| key.lowercase_is(field))
                    .filter_map(|Field(_, _, bv)| bv.get_value())
                    .last()
                    .map(Token::as_str)
            }
            (Self::Field(_), BV::Value(_)) => None,
        }
    }
}

/// The effects that create variables.
/// `change_variable` and `change_global_variable` are not among them: they do nothing to a
/// variable that wasn't set before.
const CREATORS: &[(&str, VarKind, Extract)] = &[
    ("set_variable", VarKind::Variable, Extract::AssignOrField("name")),
    ("set_global_variable", VarKind::GlobalVariable, Extract::AssignOrField("name")),
    ("add_to_variable_list", VarKind::List, Extract::Field("name")),
    ("add_to_global_variable_list", VarKind::GlobalList, Extract::Field("name")),
    ("add_to_variable_map", VarKind::Map, Extract::Field("name")),
    ("add_to_global_variable_map", VarKind::GlobalMap, Extract::Field("name")),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Scan a script snippet the way `Everything` does: register its macro effects, scan every
    /// top-level item, then expand the macro calls.
    fn scanned(src: &'static str) -> Variables {
        let block = crate::parse::pdxfile::parse_pdx_internal(src, "test");
        let mut v = Variables::new();
        for Field(key, _, bv) in block.iter_fields() {
            v.add_macro_effect(key.as_str(), bv.get_block().unwrap());
        }
        for Field(_, _, bv) in block.iter_fields() {
            v.scan(bv.get_block().unwrap());
        }
        v.scan_macro_calls(&PdxfileMemory::default());
        v
    }

    #[test]
    fn scans_inside_conditional_scope_openers() {
        let v = scanned("event = { c:USA ?= { set_variable = foo } }");
        assert!(v.exists(VarKind::Variable, "foo"));
    }

    #[test]
    fn name_field_is_case_insensitive() {
        let v = scanned("event = { set_variable = { Name = foo value = 1 } }");
        assert!(v.exists(VarKind::Variable, "foo"));
    }

    #[test]
    fn change_variable_does_not_create() {
        let v = scanned("event = { change_variable = { name = foo add = 1 } }");
        assert!(!v.exists(VarKind::Variable, "foo"));
    }

    #[test]
    fn names_from_nested_macro_calls() {
        let v = scanned(
            "inner = { set_variable = { name = foo_$X$ value = 1 } }\n\
             outer = { inner = { X = $Y$ } }\n\
             event = { outer = { Y = bar } }",
        );
        assert!(v.exists(VarKind::Variable, "foo_bar"));
    }

    #[test]
    fn from_key_ignores_word_order() {
        assert_eq!(VarKind::from_key("remove_list_global_variable"), Some(VarKind::GlobalList));
    }
}
