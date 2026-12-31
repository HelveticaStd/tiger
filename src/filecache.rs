//! Keeping the results of parsing files, so that a mod can be reloaded faster.
//!
//! This is off by default, because it only costs time and memory if the mod is loaded just once.

use std::cell::RefCell;
use std::fs::metadata;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, RwLock};
use std::time::{Duration, SystemTime};

use crate::fileset::{FileEntry, FileKind};
use crate::helpers::TigerHashMap;
use crate::parse::contract::{ContractAnnotation, register_contract_annotation};
use crate::parse::inject::{InjectAnnotation, register_inject_annotation};
use crate::parse::no_ideology::register_no_ideology_annotation;
use crate::pathtable::PathTableIndex;
use crate::report::{IgnoreEntry, LogReport, log, register_ignore_entry, store_source_file};
use crate::text::Text;
use crate::token::Loc;
use crate::unsaved::has_unsaved_changes;

/// Files that changed more recently than this are not kept. They could change again without getting
/// a different timestamp.
const MIN_AGE: Duration = Duration::from_secs(1);

static ENABLED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// What was recorded about the file that this thread is parsing, if it should be kept.
    static RECORDING: RefCell<Option<Recording>> = const { RefCell::new(None) };
}

/// Set whether to keep parsed files in memory, for use after [`reset_for_reload`].
///
/// [`reset_for_reload`]: crate::reset_for_reload
pub fn set_keep_parsed_files(keep: bool) {
    ENABLED.store(keep, Ordering::Relaxed);
}

pub(crate) fn keeps_parsed_files() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Something that parsing a file does, apart from returning the result.
#[derive(Clone, Debug)]
pub(crate) enum SideEffect {
    Report(LogReport),
    Ignore(PathTableIndex, IgnoreEntry),
    Inject(Loc, InjectAnnotation),
    NoIdeology(Loc, Loc),
    Contract(Loc, ContractAnnotation),
    SourceFile(PathBuf, Text),
}

impl SideEffect {
    fn replay(self) {
        match self {
            SideEffect::Report(report) => log(report),
            SideEffect::Ignore(file, entry) => register_ignore_entry(file, entry),
            SideEffect::Inject(item, annotation) => register_inject_annotation(item, annotation),
            SideEffect::NoIdeology(item, comment) => register_no_ideology_annotation(item, comment),
            SideEffect::Contract(item, annotation) => {
                register_contract_annotation(item, annotation);
            }
            SideEffect::SourceFile(fullpath, source) => store_source_file(fullpath, source),
        }
    }
}

#[derive(Debug, Default)]
struct Recording {
    effects: Vec<SideEffect>,
    expands_macros: bool,
}

/// Every side effect of parsing must be passed to this function.
pub(crate) fn record<F: FnOnce() -> SideEffect>(effect: F) {
    RECORDING.with_borrow_mut(|recording| {
        if let Some(recording) = recording {
            recording.effects.push(effect());
        }
    });
}

/// Don't keep the file that is being parsed. The links from expanded macros to their callers are
/// only valid until the next reload.
pub(crate) fn record_macro_expansion() {
    RECORDING.with_borrow_mut(|recording| {
        if let Some(recording) = recording {
            recording.expands_macros = true;
        }
    });
}

/// Used to detect that a file or folder has changed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    modified: SystemTime,
    len: u64,
    /// Unlike `modified`, programs can't set this to an older time.
    #[cfg(unix)]
    changed: (i64, i64),
}

impl Stamp {
    pub fn new(fullpath: &Path) -> Option<Self> {
        let data = metadata(fullpath).ok()?;
        Some(Self {
            modified: data.modified().ok()?,
            len: data.len(),
            #[cfg(unix)]
            changed: {
                use std::os::unix::fs::MetadataExt;
                (data.ctime(), data.ctime_nsec())
            },
        })
    }

    pub fn is_reliable(&self) -> bool {
        self.modified.elapsed().is_ok_and(|age| age > MIN_AGE)
    }
}

#[derive(Debug)]
struct ParsedFile<T> {
    stamp: Stamp,
    /// The result contains locations with this index and kind.
    idx: PathTableIndex,
    kind: FileKind,
    result: T,
    effects: Vec<SideEffect>,
    /// Was this used since the last call to [`FileCache::remove_unused`]?
    used: AtomicBool,
}

/// The results of parsing files with one particular parser, by full path.
#[derive(Debug)]
pub(crate) struct FileCache<T>(LazyLock<RwLock<TigerHashMap<PathBuf, ParsedFile<T>>>>);

impl<T: Clone> FileCache<T> {
    pub const fn new() -> Self {
        Self(LazyLock::new(RwLock::default))
    }

    /// Return the result of `parse`, or of an earlier call for the same file if it hasn't changed.
    /// `parse` must not depend on anything except the file, and must not use other threads.
    pub fn get_or_parse<F: FnOnce() -> Option<T>>(&self, entry: &FileEntry, parse: F) -> Option<T> {
        if !keeps_parsed_files() || has_unsaved_changes(entry.fullpath()) {
            return parse();
        }
        let (Some(idx), Some(stamp)) = (entry.path_idx(), Stamp::new(entry.fullpath())) else {
            return parse();
        };
        if let Some(file) = self.0.read().unwrap().get(entry.fullpath())
            && file.stamp == stamp
            && file.idx == idx
            && file.kind == entry.kind()
        {
            file.used.store(true, Ordering::Relaxed);
            file.effects.iter().cloned().for_each(SideEffect::replay);
            return Some(file.result.clone());
        }

        RECORDING.set(Some(Recording::default()));
        let result = parse();
        let recording = RECORDING.take().unwrap_or_default();
        let result = result?;
        if stamp.is_reliable() && !recording.expands_macros {
            let file = ParsedFile {
                stamp,
                idx,
                kind: entry.kind(),
                result: result.clone(),
                effects: recording.effects,
                used: AtomicBool::new(true),
            };
            self.0.write().unwrap().insert(entry.fullpath().to_path_buf(), file);
        }
        Some(result)
    }

    /// Forget the files that were not used since the last call.
    pub fn remove_unused(&self) {
        self.0.write().unwrap().retain(|_, file| file.used.swap(false, Ordering::Relaxed));
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};

    use super::*;
    use crate::report::{ErrorKey, take_reports, warn};

    #[test]
    fn unchanged_files_are_parsed_once() {
        let path = std::env::temp_dir().join(format!("tiger-filecache-{}", std::process::id()));
        let write = |contents: &str| {
            fs::write(&path, contents).unwrap();
            let modified = SystemTime::now() - Duration::from_secs(60);
            File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
        };
        let mut entry = FileEntry::new("filecache".into(), FileKind::Mod, path.clone());
        entry.store_in_pathtable();
        let cache = FileCache::new();
        let mut parsed = 0;
        let mut load = || {
            let result = cache.get_or_parse(&entry, || {
                parsed += 1;
                warn(ErrorKey::ParseError).msg("filecache test").loc(&entry).push();
                fs::read_to_string(&path).ok()
            });
            let reported = take_reports().keys().any(|report| report.msg == "filecache test");
            (result.unwrap(), reported, parsed)
        };

        set_keep_parsed_files(true);
        write("old");
        assert_eq!(load(), ("old".to_owned(), true, 1));
        assert_eq!(load(), ("old".to_owned(), true, 1));
        write("new");
        assert_eq!(load(), ("new".to_owned(), true, 2));
        set_keep_parsed_files(false);
        fs::remove_file(&path).unwrap();
    }
}
