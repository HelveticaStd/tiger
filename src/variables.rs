//! A registry of all the script variables that have been defined somewhere.

use crate::block::{BV, Block, Comparator, Eq::Single, Field};
use crate::helpers::{TigerHashMap, TigerHashSet};

#[derive(Debug)]
pub struct Variables {
    names: TigerHashSet<&'static str>,
    lists: TigerHashSet<&'static str>,

    // effect names to look for, mapped to the field inside them that contains the name.
    create_variable: TigerHashMap<&'static str, Extract>,
    create_list: TigerHashMap<&'static str, Extract>,
}

impl Variables {
    pub fn new() -> Self {
        Self {
            names: TigerHashSet::default(),
            lists: TigerHashSet::default(),
            create_variable: CREATE_VARIABLE.iter().copied().collect(),
            create_list: CREATE_LIST.iter().copied().collect(),
        }
    }

    pub fn register_variable(&mut self, name: &'static str) {
        self.names.insert(name);
    }

    /// Just like `register_variable` but for lists.
    pub fn register_list(&mut self, name: &'static str) {
        self.lists.insert(name);
    }
    /// Recursively scan a block for effects that set a variable.
    pub fn scan(&mut self, block: &Block) {
        for Field(key, cmp, bv) in block.iter_fields() {
            if !matches!(cmp, Comparator::Equals(Single)) {
                continue;
            }
            if let Some(extract) = self.create_variable.get(key.as_str()) {
                if let Some(name) = extract.extract(bv) {
                    self.register_variable(name);
                }
            } else if let Some(extract) = self.create_list.get(key.as_str()) {
                if let Some(name) = extract.extract(bv) {
                    self.register_list(name);
                }
            } else if let Some(block) = bv.get_block() {
                self.scan(block);
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Extract {
    Field(&'static str),
    AssignOrField(&'static str),
}

impl Extract {
    pub fn extract(&self, bv: &BV) -> Option<&'static str> {
        match self {
            Self::Field(field) => {
                if let Some(block) = bv.get_block()
                    && let Some(name) = block.get_field_value(field)
                {
                    return Some(name.as_str());
                }
            }
            Self::AssignOrField(field) => match bv {
                BV::Value(name) => {
                    return Some(name.as_str());
                }
                BV::Block(block) => {
                    if let Some(name) = block.get_field_value(field) {
                        return Some(name.as_str());
                    }
                }
            },
        }
        None
    }
}

// TODO: treat temp variables like named scopes instead.
const CREATE_VARIABLE: &[(&str, Extract)] = &[
    ("set_global_variable", Extract::AssignOrField("name")),
    ("set_variable", Extract::AssignOrField("name")),
];

const CREATE_LIST: &[(&str, Extract)] = &[
    ("add_to_global_variable_list", Extract::Field("name")),
    ("add_to_variable_list", Extract::Field("name")),
];
