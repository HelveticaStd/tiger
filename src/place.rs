//! [`Place`] identifies the object that a scope refers to, as far as that is known from the script.

use std::iter::successors;
use std::sync::Arc;

use crate::text::Text;

/// If two scopes have equal places, then they refer to the same object. The reverse is not true.
///
/// Places are only meaningful inside one `ScopeContext`. They are cheap to clone.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    /// The `root` scope
    Root,
    /// The scope in which the scripted effect, scripted trigger or script value was called
    Caller,
    /// The starting point of links that don't depend on the current scope, such as `c:GBR`
    Global,
    /// The named scope or local variable with this index in `ScopeContext::named`
    Named(usize),
    /// An object about which nothing else is known, such as the current item of an iterator
    Unique(usize),
    /// An unknown scope level outside of the scripted effect, scripted trigger or script value
    Outside(usize),
    /// The object that is reached from a place by following a link, such as `ruler` or `c:GBR`
    Link(Arc<(Place, Text)>),
}

impl Place {
    /// Return the place that the link `name` leads to from `base`.
    pub fn link(base: Place, name: &Text) -> Self {
        Self::Link(Arc::new((base, name.lowercased())))
    }

    /// Return the links that were followed to get to this place, starting with the last one.
    pub fn links(&self) -> impl Iterator<Item = &Place> {
        successors(Some(self), |place| match place {
            Place::Link(link) => Some(&link.0),
            _ => None,
        })
        .filter(|place| matches!(place, Place::Link(_)))
    }

    /// Return the place where the chain of links to this place starts.
    pub fn base(&self) -> &Place {
        let mut place = self;
        while let Place::Link(link) = place {
            place = &link.0;
        }
        place
    }

    /// Return the last link that was followed to get to this place, if any.
    pub fn last_link(&self) -> Option<&Text> {
        if let Place::Link(link) = self { Some(&link.1) } else { None }
    }

    /// Return what this place is called after the object at `from` is called `to`.
    #[must_use]
    pub fn moved(&self, from: &Place, to: &Place) -> Self {
        if self == from {
            return to.clone();
        }
        match self {
            Place::Link(link) => Place::link(link.0.moved(from, to), &link.1),
            _ => self.clone(),
        }
    }

    /// Return what this place is called in a script that is fired with `this` as its `root`.
    /// `old_root` is what the current `root` is called there, if that is something else.
    #[must_use]
    pub fn rebase(&self, this: &Place, old_root: &Place) -> Self {
        if self == this {
            return Place::Root;
        }
        match self {
            Place::Root | Place::Caller => old_root.clone(),
            Place::Link(link) => Place::link(link.0.rebase(this, old_root), &link.1),
            _ => self.clone(),
        }
    }
}
