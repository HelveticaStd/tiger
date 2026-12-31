//! What a piece of script requires from the script that runs it, and what it ensures in return.

use crate::context::ScopeContext;
use crate::everything::Everything;
use crate::parse::contract::take_contract_annotations;
use crate::report::{ErrorKey, warn};
use crate::token::{Loc, Token};

/// The `#tiger-requires` and `#tiger-ensures` annotations of an item.
///
/// Both sides are checked. The callers must provide what the item requires, and the item can rely on
/// that. The item must provide what it ensures, and the callers can rely on that.
#[derive(Clone, Debug, Default)]
pub struct Contract {
    requires: Vec<Token>,
    ensures: Vec<Token>,
}

impl Contract {
    /// Return the contract of the scripted effect at `loc`.
    pub fn take(loc: Loc) -> Self {
        let (requires, ensures) = take_contract_annotations(loc);
        Self { requires, ensures }
    }

    /// Return the contract of the item at `loc`, which is not a scripted effect. It can't ensure
    /// anything, because nothing runs after it in the same scopes.
    pub fn take_requires(loc: Loc) -> Self {
        let (requires, ensures) = take_contract_annotations(loc);
        if let Some(target) = ensures.first() {
            let msg = "`tiger-ensures` can only be used before a scripted effect";
            warn(ErrorKey::WrongUse).msg(msg).loc(target).push();
        }
        Self { requires, ensures: Vec::new() }
    }

    /// Call this before validating the script of the item.
    pub fn require(&self, data: &Everything, sc: &mut ScopeContext) {
        for target in &self.requires {
            sc.require_target(target, data);
        }
    }

    /// Call this after validating the script of the item.
    pub fn ensure(&self, data: &Everything, sc: &mut ScopeContext) {
        for target in &self.ensures {
            sc.ensure_target(target, data);
        }
    }
}
