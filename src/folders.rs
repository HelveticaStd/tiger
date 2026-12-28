//! Finding the files of the game and mods.
//!
//! If parsed files are kept for the next reload, then so are the contents of folders. A folder's
//! timestamp changes when something in it is added, removed or renamed.

use std::ffi::OsString;
use std::fs::read_dir;
use std::io::{Error, Result};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};

use rayon::prelude::*;

use crate::filecache::{Stamp, keeps_parsed_files};
use crate::helpers::TigerHashMap;

#[derive(Debug)]
struct Folder {
    stamp: Option<Stamp>,
    files: Vec<OsString>,
    subfolders: Vec<OsString>,
}

/// The folders that were read earlier, by full path.
static FOLDERS: LazyLock<RwLock<TigerHashMap<PathBuf, Arc<Folder>>>> =
    LazyLock::new(RwLock::default);

/// Return the paths of all files under `root`, relative to it and in arbitrary order.
/// Symbolic links are left out, and so is a `.git` folder in `root`.
pub fn find_files(root: &Path) -> Result<Vec<PathBuf>> {
    find_files_in(root, Path::new(""))
}

fn find_files_in(root: &Path, inner: &Path) -> Result<Vec<PathBuf>> {
    let path = root.join(inner);
    let folder =
        get_folder(&path).map_err(|e| Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    let is_wanted = |name: &&OsString| inner != Path::new("") || *name != ".git";
    let mut files: Vec<PathBuf> =
        folder.files.iter().filter(is_wanted).map(|name| inner.join(name)).collect();
    let nested: Vec<Vec<PathBuf>> = folder
        .subfolders
        .par_iter()
        .filter(is_wanted)
        .map(|name| find_files_in(root, &inner.join(name)))
        .collect::<Result<_>>()?;
    files.extend(nested.into_iter().flatten());
    Ok(files)
}

fn get_folder(path: &Path) -> Result<Arc<Folder>> {
    if !keeps_parsed_files() {
        return read_folder(path, None).map(Arc::new);
    }
    // Get this before reading the folder, so that later changes are noticed.
    let stamp = Stamp::new(path);
    let known = FOLDERS.read().unwrap().get(path).cloned();
    if let Some(folder) = known {
        if stamp.is_some() && folder.stamp == stamp {
            return Ok(folder);
        }
        // Its subfolders may be gone too
        FOLDERS.write().unwrap().retain(|other, _| !other.starts_with(path));
    }
    let is_reliable = stamp.as_ref().is_some_and(Stamp::is_reliable);
    let folder = Arc::new(read_folder(path, stamp)?);
    if is_reliable {
        FOLDERS.write().unwrap().insert(path.to_path_buf(), Arc::clone(&folder));
    }
    Ok(folder)
}

fn read_folder(path: &Path, stamp: Option<Stamp>) -> Result<Folder> {
    let mut folder = Folder { stamp, files: Vec::new(), subfolders: Vec::new() };
    for entry in read_dir(path)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_file() {
            folder.files.push(entry.file_name());
        } else if file_type.is_dir() {
            folder.subfolders.push(entry.file_name());
        }
    }
    Ok(folder)
}

#[cfg(test)]
mod tests {
    use std::fs::{create_dir_all, remove_dir_all, write};

    use super::*;

    #[test]
    fn finds_nested_files_but_not_git() {
        let root = std::env::temp_dir().join(format!("tiger-folders-{}", std::process::id()));
        for folder in [".git", "common/.git"] {
            create_dir_all(root.join(folder)).unwrap();
            write(root.join(folder).join("file"), "").unwrap();
        }
        write(root.join("top"), "").unwrap();
        let mut found = find_files(&root).unwrap();
        found.sort();
        remove_dir_all(&root).unwrap();
        assert_eq!(found, [Path::new("common/.git/file"), Path::new("top")]);
    }
}
