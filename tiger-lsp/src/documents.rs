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
    /// The diagnostics from the latest preview that are not in `syntax` or `other`.
    preview: Vec<Diagnostic>,
    /// Were diagnostics dropped that the editor still has?
    has_dropped: bool,
}

impl Document {
    /// Return the diagnostics to send to the editor.
    fn all(&mut self) -> Vec<Diagnostic> {
        self.has_dropped = false;
        self.diagnostics().cloned().collect()
    }

    fn diagnostics(&self) -> impl Iterator<Item = &Diagnostic> {
        self.syntax.iter().chain(&self.other).chain(&self.preview)
    }
}

/// The open files, by full path.
#[derive(Debug, Default)]
pub struct Documents(BTreeMap<PathBuf, Document>);

impl Documents {
    pub fn set(&mut self, path: PathBuf, version: i32, text: String) {
        if let Some(document) = self.0.get_mut(&path) {
            let change = Change::between(&document.text, &text);
            for diagnostics in [&mut document.syntax, &mut document.other, &mut document.preview] {
                let old_len = diagnostics.len();
                change.apply(diagnostics);
                document.has_dropped |= diagnostics.len() < old_len;
            }
            document.version = version;
            document.text = text;
        } else {
            let document = Document {
                version,
                text,
                syntax: Vec::new(),
                other: Vec::new(),
                preview: Vec::new(),
                has_dropped: false,
            };
            self.0.insert(path, document);
        }
    }

    /// Store the diagnostics from a check of the mod, for the current version of the file.
    pub fn set_checked(&mut self, path: &Path, diagnostics: &[Diagnostic]) {
        if let Some(document) = self.0.get_mut(path) {
            let is_other = |diagnostic: &&Diagnostic| !document.syntax.contains(diagnostic);
            document.other = diagnostics.iter().filter(is_other).cloned().collect();
            document.preview.clear();
            document.has_dropped = false;
        }
    }

    /// Store the diagnostics from checking only this file, when its contents were `checked`. They
    /// replace the ones from the previous preview. The ones from the latest check of the mod are
    /// kept, because a preview can't find all of them. If the editor doesn't have the same ones
    /// already, then return all diagnostics for the file.
    pub fn add_preview(
        &mut self,
        path: &Path,
        checked: &str,
        mut diagnostics: Vec<Diagnostic>,
    ) -> Option<Vec<Diagnostic>> {
        let document = self.0.get_mut(path)?;
        Change::between(checked, &document.text).apply(&mut diagnostics);
        diagnostics.retain(|diagnostic| {
            let mut known = document.syntax.iter_mut().chain(&mut document.other);
            let Some(known) = known.find(|other| is_same_problem(other, diagnostic)) else {
                return true;
            };
            // The fix can depend on text that was edited
            known.data.clone_from(&diagnostic.data);
            false
        });
        if document.preview == diagnostics && !document.has_dropped {
            return None;
        }
        document.preview = diagnostics;
        Some(document.all())
    }

    /// Store the diagnostics from parsing the current version of the file. If they are not the ones
    /// that the editor already has, then return all diagnostics for the file.
    pub fn set_syntax(&mut self, path: &Path, syntax: Vec<Diagnostic>) -> Option<Vec<Diagnostic>> {
        let document = self.0.get_mut(path)?;
        // The check of the mod can be done first
        document.other.retain(|diagnostic| !syntax.contains(diagnostic));
        document.preview.retain(|diagnostic| !syntax.contains(diagnostic));
        if document.syntax == syntax {
            return None;
        }
        document.syntax = syntax;
        Some(document.all())
    }

    /// Return the diagnostics for the current version of the file, if it's open.
    pub fn diagnostics(&self, path: &Path) -> Option<Vec<Diagnostic>> {
        self.0.get(path).map(|document| document.diagnostics().cloned().collect())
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
        let text = "a\nb\nc\n";
        documents.set(path.to_owned(), 1, text.to_owned());
        documents.set_syntax(path, vec![syntax.clone()]);
        documents.set_checked(path, &[syntax.clone(), old.clone()]);

        let preview = vec![syntax.clone(), new.clone()];
        let all = documents.add_preview(path, text, preview.clone());
        assert_eq!(all, Some(vec![syntax, old, new]));
        assert_eq!(documents.add_preview(path, text, preview), None);
    }

    #[test]
    fn preview_replaces_the_previous_one() {
        let path = Path::new("file");
        let (first, second) = (diagnostic(0, "first"), diagnostic(1, "second"));
        let mut documents = Documents::default();
        documents.set(path.to_owned(), 1, "a\nb\n".to_owned());
        documents.add_preview(path, "a\nb\n", vec![first]);
        let all = documents.add_preview(path, "a\nb\n", vec![second.clone()]);
        assert_eq!(all, Some(vec![second]));
        assert_eq!(documents.add_preview(path, "a\nb\n", vec![]), Some(vec![]));
    }

    #[test]
    fn preview_of_older_text_is_moved() {
        let path = Path::new("file");
        let mut documents = Documents::default();
        documents.set(path.to_owned(), 1, "a\nb\nc\n".to_owned());
        documents.set(path.to_owned(), 2, "x\ny\nb\nc\n".to_owned());
        let preview = vec![diagnostic(0, "edited"), diagnostic(2, "moved")];
        let all = documents.add_preview(path, "a\nb\nc\n", preview);
        assert_eq!(all, Some(vec![diagnostic(3, "moved")]));
    }

    #[test]
    fn preview_removes_diagnostics_on_edited_text() {
        let path = Path::new("file");
        let mut documents = Documents::default();
        documents.set(path.to_owned(), 1, "a\nb\n".to_owned());
        documents.set_checked(path, &[diagnostic(0, "old")]);
        documents.set(path.to_owned(), 2, "x\nb\n".to_owned());
        assert_eq!(documents.add_preview(path, "x\nb\n", vec![]), Some(vec![]));
    }
}
