//! [`MacroCache`] to cache macro expansions, and [`MacroMap`] to track [`Loc`] use across macro expansions.

use std::hash::Hash;
use std::mem::swap;
use std::num::NonZeroU32;
use std::sync::{LazyLock, RwLock};
use std::thread::{self, ThreadId};

use crate::helpers::{BiTigerHashMap, TigerHashMap};
use crate::text::Text;
use crate::token::{Loc, Token};
use crate::tooltipped::Tooltipped;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct MacroKey {
    /// the loc of the call site
    loc: Loc,
    /// lexically sorted macro arguments
    args: Vec<(Text, Text)>,
    tooltipped: Tooltipped,
    /// only for triggers
    negated: bool,
}

impl MacroKey {
    pub fn new(
        mut loc: Loc,
        args: &[(Text, Token)],
        tooltipped: Tooltipped,
        negated: bool,
    ) -> Self {
        loc.link_idx = None;
        let mut args: Vec<_> =
            args.iter().map(|(parm, arg)| (parm.clone(), arg.text().clone())).collect();
        args.sort_unstable();
        Self { loc, args, tooltipped, negated }
    }
}

/// A cache for the results of validating script that can be called from elsewhere, by call site.
///
/// While a call is being validated, a placeholder stands in for its result, so that recursive calls
/// don't validate it again. Placeholders lack information, so only the thread that is validating the
/// call can see them. Other threads that need the result in the meantime validate the call themselves.
#[derive(Debug)]
pub struct CallCache<K, T> {
    finished: RwLock<TigerHashMap<K, T>>,
    placeholders: RwLock<TigerHashMap<(ThreadId, K), T>>,
}

impl<K: Eq + Hash, T> CallCache<K, T> {
    /// Call `f` with the cached result or placeholder for `key`. Return false if there is none.
    pub fn perform<F: FnMut(&T)>(&self, key: K, mut f: F) -> bool {
        if let Some(x) = self.finished.read().unwrap().get(&key) {
            f(x);
            return true;
        }
        if let Some(x) = self.placeholders.read().unwrap().get(&(thread::current().id(), key)) {
            f(x);
            return true;
        }
        false
    }

    /// Set the value to use for recursive calls until [`Self::insert`] is called.
    pub fn insert_placeholder(&self, key: K, value: T) {
        self.placeholders.write().unwrap().insert((thread::current().id(), key), value);
    }

    /// Store the result for `key`, and remove this thread's placeholder for it.
    pub fn insert(&self, key: K, value: T)
    where
        K: Clone,
    {
        self.finished.write().unwrap().insert(key.clone(), value);
        self.placeholders.write().unwrap().remove(&(thread::current().id(), key));
    }

    pub fn clear(&self) {
        self.finished.write().unwrap().clear();
        self.placeholders.write().unwrap().clear();
    }
}

impl<K, T> Default for CallCache<K, T> {
    fn default() -> Self {
        Self {
            finished: RwLock::new(TigerHashMap::default()),
            placeholders: RwLock::new(TigerHashMap::default()),
        }
    }
}

#[derive(Debug)]
/// A helper for scripted effects, triggers, and modifiers, all of which can
/// accept macro arguments and which need to be expanded for every macro call.
///
/// The cache helps avoid needless re-expansions for arguments that have already been validated.
pub struct MacroCache<T> {
    cache: CallCache<MacroKey, T>,
}

impl<T> MacroCache<T> {
    pub fn perform<F: FnMut(&T)>(
        &self,
        key: &Token,
        args: &[(Text, Token)],
        tooltipped: Tooltipped,
        negated: bool,
        f: F,
    ) -> bool {
        self.cache.perform(MacroKey::new(key.loc, args, tooltipped, negated), f)
    }

    /// Set the value to use for recursive calls until [`Self::insert`] is called.
    pub fn insert_placeholder(
        &self,
        key: &Token,
        args: &[(Text, Token)],
        tooltipped: Tooltipped,
        negated: bool,
        value: T,
    ) {
        let key = MacroKey::new(key.loc, args, tooltipped, negated);
        self.cache.insert_placeholder(key, value);
    }

    pub fn insert(
        &self,
        key: &Token,
        args: &[(Text, Token)],
        tooltipped: Tooltipped,
        negated: bool,
        value: T,
    ) {
        self.cache.insert(MacroKey::new(key.loc, args, tooltipped, negated), value);
    }

    pub fn clear(&self) {
        self.cache.clear();
    }
}

impl<T> Default for MacroCache<T> {
    fn default() -> Self {
        MacroCache { cache: CallCache::default() }
    }
}

/// Global macro map
pub(crate) static MACRO_MAP: LazyLock<MacroMap> = LazyLock::new(MacroMap::default);

#[derive(Default)]
pub struct MacroMap(RwLock<MacroMapInner>);

/// A bijective map storing the link index and the associated loc denoting the key
/// to the block containing the macros.
pub struct MacroMapInner {
    counter: NonZeroU32,
    bi_map: BiTigerHashMap<NonZeroU32, Loc>,
}

impl Default for MacroMapInner {
    fn default() -> Self {
        Self { counter: NonZeroU32::new(1).unwrap(), bi_map: BiTigerHashMap::default() }
    }
}

impl MacroMap {
    /// Get the loc associated with the index
    pub fn get_loc(&self, index: MacroMapIndex) -> Option<Loc> {
        self.0.read().unwrap().bi_map.get_by_left(&index.0).copied()
    }
    /// Get the index associated with the loc
    pub fn get_index(&self, loc: Loc) -> Option<MacroMapIndex> {
        self.0.read().unwrap().bi_map.get_by_right(&loc).copied().map(MacroMapIndex)
    }

    /// Insert a loc that is not expected to be in the map yet, and return its index.
    pub fn insert_or_get_loc(&self, loc: Loc) -> MacroMapIndex {
        let mut guard = self.0.write().unwrap();
        let counter = guard.counter;
        if guard.bi_map.insert_no_overwrite(counter, loc).is_err() {
            // The loc was already in the map. (The counter is always unique so that side can't have collided.)
            return guard.bi_map.get_by_right(&loc).copied().map(MacroMapIndex).unwrap();
        }
        guard.counter =
            guard.counter.checked_add(1).expect("internal error: 2^32 macro map entries");
        MacroMapIndex(counter)
    }

    /// Get the index of a loc, inserting it if it was not yet stored
    pub fn get_or_insert_loc(&self, loc: Loc) -> MacroMapIndex {
        // First try with just a read lock, which allows for more parallelism than using a write lock.
        if let Some(index) = self.get_index(loc) {
            index
        } else {
            // We need a write lock.
            self.insert_or_get_loc(loc)
        }
    }

    /// Exchange all entries with those of `other`.
    pub(crate) fn swap(&self, other: &Self) {
        swap(&mut *self.0.write().unwrap(), &mut *other.0.write().unwrap());
    }

    /// Clear all entries. This will break all existing `MacroMapIndex` values!
    pub(crate) fn clear(&self) {
        let mut guard = self.0.write().unwrap();
        guard.counter = NonZeroU32::new(1).unwrap();
        guard.bi_map.clear();
    }
}

/// Type-safety wrapper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MacroMapIndex(NonZeroU32);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_is_only_visible_to_its_own_thread() {
        let cache = CallCache::default();
        cache.insert_placeholder(1, "placeholder");
        assert!(cache.perform(1, |x| assert_eq!(*x, "placeholder")));
        thread::scope(|s| {
            s.spawn(|| assert!(!cache.perform(1, |_| ())));
        });
        cache.insert(1, "result");
        thread::scope(|s| {
            s.spawn(|| assert!(cache.perform(1, |x| assert_eq!(*x, "result"))));
        });
    }
}
