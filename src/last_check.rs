//! Keeping the data from the latest check of the mod, to preview changes to a file quickly.

use std::collections::BTreeMap;
use std::mem::replace;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::spawn;

use crate::everything::Everything;
use crate::report::SavedState;

/// The data from the latest complete check, with the changes from the previews after it.
#[derive(Debug)]
pub struct LastCheck {
    everything: Arc<Everything>,
    state: SavedState,
    /// The contents that were passed to [`set_unsaved_files`](crate::set_unsaved_files).
    unsaved: BTreeMap<PathBuf, String>,
}

impl LastCheck {
    /// Do this after validating `everything` and emitting the reports. It takes the global state that
    /// belongs to `everything`, so call [`reset_for_reload`](crate::reset_for_reload) before loading
    /// anything else.
    pub fn new(everything: Arc<Everything>, unsaved: BTreeMap<PathBuf, String>) -> Self {
        let mut state = SavedState::default();
        state.swap();
        Self { everything, state, unsaved }
    }

    /// Like [`Everything::preview_file`], but without loading the rest of the mod again. The reports
    /// about other files are incomplete. `unsaved` must have been passed to
    /// [`set_unsaved_files`](crate::set_unsaved_files).
    ///
    /// Returns `None` if this isn't possible, for example because other files have changed too. Then
    /// this data is outdated, and must not be used anymore.
    pub fn preview(
        &mut self,
        unsaved: &BTreeMap<PathBuf, String>,
        fullpath: &Path,
    ) -> Option<Vec<u8>> {
        let mut paths = self.unsaved.keys().chain(unsaved.keys());
        if paths.any(|path| path != fullpath && self.unsaved.get(path) != unsaved.get(path)) {
            return None;
        }
        self.state.swap();
        let found = self.everything.with_changed_file(fullpath).and_then(|everything| {
            let reports = everything.preview_file(fullpath)?;
            Some((everything, reports))
        });
        self.state.swap();

        let (everything, reports) = found?;
        let old = replace(&mut self.everything, Arc::new(everything));
        // This can take a while
        spawn(move || drop(old));
        self.unsaved.clone_from(unsaved);
        Some(reports)
    }
}
