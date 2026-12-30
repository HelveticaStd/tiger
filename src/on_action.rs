//! Track scope context for the builtin on-actions in the various games.
//!
//! On-actions are script items that are called by the game engine, either at scheduled intervals
//! or when certain things happen.

use std::sync::LazyLock;

use crate::block::BV;
use crate::context::ScopeContext;
use crate::helpers::TigerHashMap;
use crate::parse::pdxfile::parse_pdx_internal;
use crate::scopes::Scopes;
use crate::text::Text;
use crate::token::Token;
use crate::vic3::tables::nullability::{
    link_implied_by_on_action, named_link_implied_by_on_action,
};

#[derive(Debug, Clone)]
struct OnActionScopeContext {
    root: Scopes,
    names: Vec<(Text, Scopes)>,
    lists: Vec<(Text, Scopes)>,
}

static ON_ACTION_SCOPES_MAP: LazyLock<TigerHashMap<String, OnActionScopeContext>> =
    LazyLock::new(|| build_on_action_hashmap(crate::vic3::tables::on_action::ON_ACTION_SCOPES));

pub fn on_action_scopecontext(key: &Token) -> Option<ScopeContext> {
    if let Some(oa_sc) = ON_ACTION_SCOPES_MAP.get(key.as_str()) {
        let mut sc = ScopeContext::new(oa_sc.root, key);
        for (name, s) in &oa_sc.names {
            sc.define_name(name, *s, key);
        }
        for (list, s) in &oa_sc.lists {
            sc.define_list(list, *s, key);
        }
        if let Some(link) = link_implied_by_on_action(key.as_str()) {
            sc.set_link(link, key);
        }
        if let Some((name, link)) = named_link_implied_by_on_action(key.as_str()) {
            sc.set_link_of_scope(name, link, key);
        }
        return Some(sc);
    }
    None
}

fn build_on_action_hashmap(
    description: &'static str,
) -> TigerHashMap<String, OnActionScopeContext> {
    let mut hash: TigerHashMap<String, OnActionScopeContext> = TigerHashMap::default();

    let mut block = parse_pdx_internal(description, "on action builtin scopes");
    for item in block.drain() {
        let field = item.get_field().expect("internal error");
        match field.bv() {
            BV::Value(token) => {
                // key1 = key2 means copy from key2
                let value = hash.get(token.as_str()).expect("internal error");
                hash.insert(field.key().to_string(), value.clone());
            }
            BV::Block(block) => {
                let root = block.get_field_value("root").expect("internal error");
                let root = Scopes::from_snake_case_multi(root.as_str()).expect("internal error");
                let mut value = OnActionScopeContext { root, names: Vec::new(), lists: Vec::new() };
                for (key, token) in block.iter_assignments() {
                    if key.is("root") {
                        continue;
                    }
                    let s = Scopes::from_snake_case_multi(token.as_str()).expect("internal error");
                    value.names.push((key.text().clone(), s));
                }
                for (key, block) in block.iter_definitions() {
                    if key.is("list") {
                        for (key, token) in block.iter_assignments() {
                            let s = Scopes::from_snake_case_multi(token.as_str())
                                .expect("internal error");
                            value.lists.push((key.text().clone(), s));
                        }
                    }
                }
                hash.insert(field.key().to_string(), value);
            }
        }
    }

    hash
}
