//! A global table for the pathnames used in `FileEntry` and `Loc`.
//!
//! Using this will make the often-cloned Loc faster to copy, since it will just contain an index into the global table.
//! It also makes it faster to compare pathnames, because the indexes of the files in a
//! [`Fileset`](crate::fileset::Fileset) are in the same order as their paths. The order of stray files (such as the
//! config file) doesn't matter.
//!
//! A file keeps its index when the mod is loaded again, also if other files were added or deleted.
use std::cmp::Ordering;
use std::path::Path;
use std::sync::{Arc, LazyLock, RwLock};

use crate::fileset::FileKind;

/// Set in the indexes of internal files, which have their own list.
const INTERNAL: u32 = 1 << 31;
/// The indexes below this are for stray files.
const FIRST_FILE: u32 = 1 << 20;
/// The normal distance between the indexes of two files. It leaves room for files that are added later.
const GAP: u32 = 1 << 12;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PathTableIndex(u32);

static PATHTABLE: LazyLock<RwLock<PathTable>> = LazyLock::new(RwLock::default);

#[derive(Clone, Debug)]
struct Paths {
    /// The path relative to a `FileKind` root.
    local: Arc<Path>,
    kind: FileKind,
    /// The full filesystem path.
    full: Arc<Path>,
}

impl Paths {
    fn new(local: &Path, kind: FileKind, full: &Path) -> Self {
        Self { local: local.into(), kind, full: full.into() }
    }

    fn compare(&self, local: &Path, kind: FileKind, full: &Path) -> Ordering {
        // Comparing for equality is much faster than comparing for order, and most files are equal.
        let compare = |a: &Path, b: &Path| {
            if a.as_os_str() == b.as_os_str() { Ordering::Equal } else { a.cmp(b) }
        };
        compare(&self.local, local)
            .then_with(|| self.kind.cmp(&kind))
            .then_with(|| compare(&self.full, full))
    }
}

/// A global table for the pathnames used in `FileEntry` and `Loc`.
///
/// See the [`self`](module-level documentation) for details.
#[derive(Debug, Default)]
pub struct PathTable {
    /// The files of the game and mods, in order of both index and path. Files that were deleted are
    /// still in here.
    files: Vec<(u32, Paths)>,
    /// Files that were stored one at a time.
    strays: Vec<Paths>,
    /// Tiger's own data.
    internal: Vec<Paths>,
    /// The number of times that `files` got new indexes.
    renumbered: u32,
}

impl PathTable {
    /// Store the path of a single file, and return its index.
    /// The index is not in any order with those of other files.
    pub fn store(kind: FileKind, local: &Path, fullpath: &Path) -> PathTableIndex {
        let mut table = PATHTABLE.write().unwrap();
        let (paths, flag, limit) = if kind == FileKind::Internal {
            (&mut table.internal, INTERNAL, INTERNAL)
        } else {
            (&mut table.strays, 0, FIRST_FILE)
        };
        let is_same = |paths: &Paths| paths.compare(local, kind, fullpath).is_eq();
        let position = paths.iter().position(is_same).unwrap_or_else(|| {
            paths.push(Paths::new(local, kind, fullpath));
            paths.len() - 1
        });
        let idx = u32::try_from(position).expect("internal error");
        assert!(idx < limit, "internal error: too many paths");
        PathTableIndex(idx | flag)
    }

    /// Store the paths of all files of the game and mods, and return their indexes. The files must be
    /// in order of their local paths, and those must be unique. The indexes are in the same order.
    ///
    /// Files that were stored before have the same index as then. In the rare case that there is no
    /// room left between two indexes, all files get a new one. Then any older `Loc` becomes invalid.
    pub fn store_all<'a, I>(files: I) -> Vec<PathTableIndex>
    where
        I: IntoIterator<Item = (FileKind, &'a Path, &'a Path)>,
    {
        PATHTABLE.write().unwrap().merge(files)
    }

    /// If this has changed, then the indexes from before that are invalid.
    pub fn renumbered() -> u32 {
        PATHTABLE.read().unwrap().renumbered
    }

    fn merge<'a, I>(&mut self, files: I) -> Vec<PathTableIndex>
    where
        I: IntoIterator<Item = (FileKind, &'a Path, &'a Path)>,
    {
        let mut old = std::mem::take(&mut self.files).into_iter().peekable();
        // The index is `None` for files that are not in the table yet.
        let mut merged: Vec<(Option<u32>, Paths)> = Vec::with_capacity(old.len());
        // The positions in `merged` of the files that were passed in.
        let mut positions = Vec::new();
        for (kind, local, full) in files {
            while let Some((idx, paths)) =
                old.next_if(|(_, paths)| paths.compare(local, kind, full).is_lt())
            {
                merged.push((Some(idx), paths));
            }
            positions.push(merged.len());
            if let Some((idx, paths)) =
                old.next_if(|(_, paths)| paths.compare(local, kind, full).is_eq())
            {
                merged.push((Some(idx), paths));
            } else {
                merged.push((None, Paths::new(local, kind, full)));
            }
        }
        merged.extend(old.map(|(idx, paths)| (Some(idx), paths)));

        if !assign_indexes(&mut merged) {
            // Start over with only the current files.
            self.renumbered += 1;
            merged = positions.iter().map(|&i| (None, merged[i].1.clone())).collect();
            positions = (0..merged.len()).collect();
            assert!(assign_indexes(&mut merged), "internal error: too many paths");
        }
        self.files = merged.into_iter().filter_map(|(idx, paths)| Some((idx?, paths))).collect();
        positions.into_iter().map(|i| PathTableIndex(self.files[i].0)).collect()
    }

    /// Return the local path based on its index.
    /// This can panic if the index is not one provided by this table.
    pub fn lookup_path(idx: PathTableIndex) -> Arc<Path> {
        Arc::clone(&PATHTABLE.read().unwrap().lookup(idx).local)
    }

    /// Return the full path based on its index.
    /// This can panic if the index is not one provided by this table.
    pub fn lookup_fullpath(idx: PathTableIndex) -> Arc<Path> {
        Arc::clone(&PATHTABLE.read().unwrap().lookup(idx).full)
    }

    fn lookup(&self, PathTableIndex(idx): PathTableIndex) -> &Paths {
        if idx & INTERNAL != 0 {
            &self.internal[(idx & !INTERNAL) as usize]
        } else if idx < FIRST_FILE {
            &self.strays[idx as usize]
        } else {
            let position = self.files.binary_search_by_key(&idx, |(idx, _)| *idx);
            &self.files[position.expect("internal error: unknown path index")].1
        }
    }
}

/// Give an index to the files that don't have one, between those of the files around them.
/// Return false if there is no room.
#[allow(clippy::integer_division)] // rounding down only makes the gaps smaller
fn assign_indexes(files: &mut [(Option<u32>, Paths)]) -> bool {
    let mut previous = FIRST_FILE - 1;
    let mut i = 0;
    while i < files.len() {
        if let Some(idx) = files[i].0 {
            previous = idx;
            i += 1;
            continue;
        }
        let known = files[i..].iter().position(|(idx, _)| idx.is_some());
        let end = known.map_or(files.len(), |count| i + count);
        let steps = u32::try_from(end - i + 1).expect("internal error: too many paths");
        let next = files.get(end).and_then(|(idx, _)| *idx).unwrap_or(INTERNAL);
        let step = ((next - previous) / steps).min(GAP);
        if step == 0 {
            return false;
        }
        for (idx, _) in &mut files[i..end] {
            previous += step;
            *idx = Some(previous);
        }
        i = end;
    }
    true
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// Store the files, and check that the indexes are in order and lead to the right paths.
    fn store(table: &mut PathTable, files: &[(FileKind, &str)]) -> Vec<PathTableIndex> {
        let full = |kind: FileKind, path: &str| PathBuf::from(format!("/{kind:?}/{path}"));
        let paths: Vec<_> =
            files.iter().map(|&(kind, path)| (kind, path, full(kind, path))).collect();
        let found =
            table.merge(paths.iter().map(|(kind, path, full)| (*kind, Path::new(path), &**full)));
        assert!(found.is_sorted_by(|a, b| a < b));
        for ((_, path, full), &idx) in paths.iter().zip(&found) {
            assert_eq!(&*table.lookup(idx).local, Path::new(path));
            assert_eq!(&*table.lookup(idx).full, full);
        }
        found
    }

    #[test]
    fn files_keep_their_index() {
        use FileKind::{Mod, Vanilla};
        let mut table = PathTable::default();
        let old = store(&mut table, &[(Vanilla, "a"), (Vanilla, "b"), (Mod, "d")]);
        let new =
            store(&mut table, &[(Vanilla, "a"), (Mod, "b"), (Mod, "c"), (Mod, "d"), (Mod, "e")]);
        assert_eq!((new[0], new[3]), (old[0], old[2]));
        // The mod's version of a file is not the same file
        assert_ne!(new[1], old[1]);
        assert_eq!(store(&mut table, &[(Vanilla, "b"), (Mod, "c")]), [old[1], new[2]]);
    }

    #[test]
    fn files_are_renumbered_if_there_is_no_room() {
        let mut table = PathTable::default();
        let names: Vec<String> = (0..40).map(|i| format!("{i:02}")).collect();
        // Each file is added right before the previous one, so that the room gets smaller.
        let mut files = vec![(FileKind::Mod, "00"), (FileKind::Mod, "99")];
        let first = store(&mut table, &files);
        let mut last = first.clone();
        for name in names[1..].iter().rev() {
            files.insert(1, (FileKind::Mod, name));
            last = store(&mut table, &files);
        }
        assert_ne!(first[1], last[last.len() - 1]);
        assert!(table.renumbered > 0);
    }
}
