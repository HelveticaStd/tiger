//! Reading of text files that may have unsaved changes in an editor.
//!
//! All text files of the game and mods should be read through this module, except for CSV files.
//! Those are not in UTF-8.

use std::fs::{self, File};
use std::io::{Read, Result};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, RwLock};

use crate::helpers::TigerHashMap;

const BOM: char = '\u{feff}';

/// The unsaved contents, by full path.
static UNSAVED: LazyLock<RwLock<TigerHashMap<PathBuf, String>>> = LazyLock::new(RwLock::default);

/// Use these contents instead of the ones on disk, for files that exist on disk.
/// This replaces the contents from earlier calls.
///
/// # Panics
/// May panic when another thread panicked while using the contents.
pub fn set_unsaved_files<I: IntoIterator<Item = (PathBuf, String)>>(files: I) {
    *UNSAVED.write().unwrap() = files.into_iter().collect();
}

/// Like [`std::fs::read_to_string`], but prefer the unsaved contents.
pub(crate) fn read_to_string(path: &Path) -> Result<String> {
    match unsaved(path) {
        Some(contents) => Ok(contents),
        None => fs::read_to_string(path),
    }
}

/// Like [`std::fs::read`], but prefer the unsaved contents.
pub(crate) fn read(path: &Path) -> Result<Vec<u8>> {
    match unsaved(path) {
        Some(contents) => Ok(contents.into_bytes()),
        None => fs::read(path),
    }
}

pub(crate) fn has_unsaved_changes(path: &Path) -> bool {
    UNSAVED.read().unwrap().contains_key(path)
}

fn unsaved(path: &Path) -> Option<String> {
    let mut contents = UNSAVED.read().unwrap().get(path)?.clone();
    // Editors hide the byte order mark, but write it back when they save the file.
    if !contents.starts_with(BOM) && has_bom(path) {
        contents.insert(0, BOM);
    }
    Some(contents)
}

fn has_bom(path: &Path) -> bool {
    let mut start = [0; BOM.len_utf8()];
    File::open(path).and_then(|mut file| file.read_exact(&mut start)).is_ok()
        && start == *"\u{feff}".as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsaved_contents_get_the_bom_of_the_file() {
        let dir = std::env::temp_dir().join(format!("tiger-unsaved-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let [with, without, saved] = ["with", "without", "saved"].map(|name| dir.join(name));
        fs::write(&with, "\u{feff}old").unwrap();
        fs::write(&without, "old").unwrap();
        fs::write(&saved, "old").unwrap();

        set_unsaved_files([(with.clone(), "new".to_owned()), (without.clone(), "new".to_owned())]);
        let contents = [&with, &without, &saved].map(|path| read_to_string(path).unwrap());
        set_unsaved_files([]);
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(contents, ["\u{feff}new", "new", "old"]);
    }
}
