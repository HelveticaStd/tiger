//! Finds the mods to check.

use std::fs::read_dir;
use std::path::{Path, PathBuf};

/// How many directory levels to search below a workspace folder.
const MAX_DEPTH: usize = 3;

fn is_mod(dir: &Path) -> bool {
    dir.join(".metadata/metadata.json").is_file()
}

/// Find the mod that a file or directory is part of.
pub fn containing_mod(path: &Path) -> Option<PathBuf> {
    path.ancestors().find(|dir| is_mod(dir)).map(Path::to_path_buf)
}

/// Find the mod that contains the workspace folder, or else the mods inside it.
pub fn find_mods(folder: &Path) -> Vec<PathBuf> {
    if let Some(root) = containing_mod(folder) {
        return vec![root];
    }
    let mut found = Vec::new();
    search(folder, MAX_DEPTH, &mut found);
    found
}

fn search(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    if is_mod(dir) {
        found.push(dir.to_path_buf());
    } else if depth > 0 {
        for entry in read_dir(dir).into_iter().flatten().flatten() {
            let hidden = entry.file_name().to_string_lossy().starts_with('.');
            // This doesn't follow symlinks, so it can't loop.
            if !hidden && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                search(&entry.path(), depth - 1, found);
            }
        }
    }
}
