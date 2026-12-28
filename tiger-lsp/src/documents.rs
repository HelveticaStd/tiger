//! Keeps track of the files that are open in the editor.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug)]
struct Document {
    /// Increases with every change.
    version: i32,
    text: String,
}

/// The open files, by full path.
#[derive(Debug, Default)]
pub struct Documents(BTreeMap<PathBuf, Document>);

impl Documents {
    pub fn set(&mut self, path: PathBuf, version: i32, text: String) {
        self.0.insert(path, Document { version, text });
    }

    pub fn close(&mut self, path: &Path) {
        self.0.remove(path);
    }

    pub fn version(&self, path: &Path) -> Option<i32> {
        self.0.get(path).map(|document| document.version)
    }

    pub fn text(&self, path: &Path) -> Option<&str> {
        self.0.get(path).map(|document| document.text.as_str())
    }

    pub fn versions(&self) -> BTreeMap<PathBuf, i32> {
        self.0.iter().map(|(path, document)| (path.clone(), document.version)).collect()
    }

    pub fn is_unsaved(&self, path: &Path) -> bool {
        self.0.get(path).is_some_and(|document| differs_from_disk(path, &document.text))
    }

    /// The contents of the files that have unsaved changes.
    pub fn unsaved(&self) -> BTreeMap<&str, &str> {
        self.0
            .iter()
            .filter(|(path, document)| differs_from_disk(path, &document.text))
            .filter_map(|(path, document)| Some((path.to_str()?, document.text.as_str())))
            .collect()
    }
}

/// Ignore the byte order mark and carriage returns, because editors can hide those.
fn differs_from_disk(path: &Path, text: &str) -> bool {
    let normalize = |s: &str| s.trim_start_matches('\u{feff}').replace('\r', "");
    fs::read_to_string(path).map_or(true, |saved| normalize(&saved) != normalize(text))
}
