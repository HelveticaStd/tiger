//! A global table for the pathnames used in `FileEntry` and `Loc`.
//!
//! Using this will make the often-cloned Loc faster to copy, since it will just contain an index into the global table.
//! It also makes it faster to compare pathnames, because the table will be created in lexical order by the caller
//! ([`Fileset`](crate::fileset::Fileset)), with the exception of some stray files (such as the config file)
//! where the order doesn't matter.
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};

use crate::fileset::FileKind;

/// Set in the indexes of internal files, which have their own list.
const INTERNAL: u32 = 1 << 31;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PathTableIndex(u32);

static PATHTABLE: LazyLock<RwLock<PathTable>> = LazyLock::new(RwLock::default);

/// The path relative to a `FileKind` root, and the full filesystem path.
type Paths = (Arc<Path>, Arc<Path>);

/// A global table for the pathnames used in `FileEntry` and `Loc`.
///
/// See the [`self`](module-level documentation) for details.
#[derive(Debug, Default)]
pub struct PathTable {
    /// The files of the game and mods.
    files: Vec<Paths>,
    /// Tiger's own data. It is parsed only once, so these are kept when the files are reloaded.
    internal: Vec<Paths>,
}

impl PathTable {
    /// Stores a path in the path table and returns the index for the entry.
    /// It's assumed that the caller has a master list of paths and won't store duplicates.
    ///
    /// The indexes are guaranteed to be in ascending order, so that if the caller stores a sorted
    /// list of paths then the indexes will also be sorted.
    pub fn store(kind: FileKind, local: PathBuf, fullpath: PathBuf) -> PathTableIndex {
        let mut table = PATHTABLE.write().unwrap();
        let (paths, flag) = if kind == FileKind::Internal {
            (&mut table.internal, INTERNAL)
        } else {
            (&mut table.files, 0)
        };
        let idx = u32::try_from(paths.len()).expect("internal error");
        assert!(idx < INTERNAL, "internal error: too many paths");
        paths.push((local.into(), fullpath.into()));
        PathTableIndex(idx | flag)
    }

    /// Forget the paths of the game and mods. Any `Loc` in those files becomes invalid.
    pub fn clear() {
        PATHTABLE.write().unwrap().files = Vec::new();
    }

    /// Return the local path based on its index.
    /// This can panic if the index is not one provided by `PathTable::store`.
    pub fn lookup_path(idx: PathTableIndex) -> Arc<Path> {
        Arc::clone(&PATHTABLE.read().unwrap().lookup(idx).0)
    }

    /// Return the full path based on its index.
    /// This can panic if the index is not one provided by `PathTable::store`.
    pub fn lookup_fullpath(idx: PathTableIndex) -> Arc<Path> {
        Arc::clone(&PATHTABLE.read().unwrap().lookup(idx).1)
    }

    fn lookup(&self, PathTableIndex(idx): PathTableIndex) -> &Paths {
        if idx & INTERNAL == 0 {
            &self.files[idx as usize]
        } else {
            &self.internal[(idx & !INTERNAL) as usize]
        }
    }
}
