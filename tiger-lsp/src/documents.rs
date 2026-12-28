//! Keeps track of the files that are open in the editor.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use lsp_types::Diagnostic;

use crate::shift::Change;

#[derive(Debug)]
struct Document {
    /// Increases with every change.
    version: i32,
    text: String,
    /// The diagnostics that parsing the file gives.
    syntax: Vec<Diagnostic>,
    /// The diagnostics from the latest check of the mod that are not in `syntax`.
    other: Vec<Diagnostic>,
}

impl Document {
    fn all(&self) -> Vec<Diagnostic> {
        self.syntax.iter().chain(&self.other).cloned().collect()
    }
}

/// The open files, by full path.
#[derive(Debug, Default)]
pub struct Documents(BTreeMap<PathBuf, Document>);

impl Documents {
    pub fn set(&mut self, path: PathBuf, version: i32, text: String) {
        if let Some(document) = self.0.get_mut(&path) {
            let change = Change::between(&document.text, &text);
            change.apply(&mut document.syntax);
            change.apply(&mut document.other);
            document.version = version;
            document.text = text;
        } else {
            let (syntax, other) = (Vec::new(), Vec::new());
            self.0.insert(path, Document { version, text, syntax, other });
        }
    }

    /// Store the diagnostics from a check of the mod, for the current version of the file.
    pub fn set_checked(&mut self, path: &Path, diagnostics: &[Diagnostic]) {
        if let Some(document) = self.0.get_mut(path) {
            let is_other = |diagnostic: &&Diagnostic| !document.syntax.contains(diagnostic);
            document.other = diagnostics.iter().filter(is_other).cloned().collect();
        }
    }

    /// Add the diagnostics from checking only the current version of this file. The older ones are
    /// kept, because that check can't find all of them. If there are new ones, then return all
    /// diagnostics for the file.
    pub fn add_preview(
        &mut self,
        path: &Path,
        diagnostics: Vec<Diagnostic>,
    ) -> Option<Vec<Diagnostic>> {
        let document = self.0.get_mut(path)?;
        let old_len = document.other.len();
        for diagnostic in diagnostics {
            let mut known = document.syntax.iter().chain(&document.other);
            if !known.any(|other| is_same_problem(other, &diagnostic)) {
                document.other.push(diagnostic);
            }
        }
        (document.other.len() > old_len).then(|| document.all())
    }

    /// Store the diagnostics from parsing the current version of the file. If they are not the ones
    /// that the editor already has, then return all diagnostics for the file.
    pub fn set_syntax(&mut self, path: &Path, syntax: Vec<Diagnostic>) -> Option<Vec<Diagnostic>> {
        let document = self.0.get_mut(path)?;
        // The check of the mod can be done first
        document.other.retain(|diagnostic| !syntax.contains(diagnostic));
        if document.syntax == syntax {
            return None;
        }
        document.syntax = syntax;
        Some(document.all())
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

    pub fn texts(&self) -> BTreeMap<PathBuf, String> {
        self.0.iter().map(|(path, document)| (path.clone(), document.text.clone())).collect()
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

/// Ignore the related locations, because those are not updated when the text changes.
fn is_same_problem(a: &Diagnostic, b: &Diagnostic) -> bool {
    a.range == b.range && a.code == b.code && a.message == b.message
}

/// Ignore the byte order mark and carriage returns, because editors can hide those.
fn differs_from_disk(path: &Path, text: &str) -> bool {
    let normalize = |s: &str| s.trim_start_matches('\u{feff}').replace('\r', "");
    fs::read_to_string(path).map_or(true, |saved| normalize(&saved) != normalize(text))
}

#[cfg(test)]
mod tests {
    use lsp_types::{Position, Range};

    use super::*;

    fn diagnostic(line: u32, message: &str) -> Diagnostic {
        let range = Range::new(Position::new(line, 0), Position::new(line, 1));
        Diagnostic::new_simple(range, message.to_owned())
    }

    #[test]
    fn preview_adds_to_the_older_diagnostics() {
        let path = Path::new("file");
        let (syntax, old, new) =
            (diagnostic(0, "syntax"), diagnostic(1, "old"), diagnostic(2, "new"));
        let mut documents = Documents::default();
        documents.set(path.to_owned(), 1, "a\nb\nc\n".to_owned());
        documents.set_syntax(path, vec![syntax.clone()]);
        documents.set_checked(path, &[syntax.clone(), old.clone()]);

        let preview = vec![syntax.clone(), new.clone()];
        let all = documents.add_preview(path, preview.clone());
        assert_eq!(all, Some(vec![syntax, old, new]));
        assert_eq!(documents.add_preview(path, preview), None);
    }
}
