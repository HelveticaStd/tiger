//! Collect error reports and then write them out.

use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::{Ordering, min_by};
use std::fmt::{Debug, Formatter};
use std::io::Write;
use std::iter::{empty, once};
use std::mem::{swap, take};
use std::ops::{Bound, RangeBounds};
use std::path::{Path, PathBuf};
use std::sync::atomic::{self, AtomicBool};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use encoding_rs::{UTF_8, WINDOWS_1252};
use rayon::iter::{IntoParallelIterator, ParallelIterator};

use crate::filecache::{SideEffect, record};
use crate::fileset::FileEntry;
use crate::helpers::{TigerHashMap, TigerHashSet};
use crate::macros::{MACRO_MAP, MacroMap};
use crate::parse::contract::clear_contract_annotations;
use crate::parse::ignore::IgnoreFilter;
use crate::parse::inject::clear_inject_annotations;
use crate::parse::no_ideology::clear_no_ideology_annotations;
use crate::pathtable::PathTableIndex;
use crate::report::error_loc::ErrorLoc;
use crate::report::filter::ReportFilter;
use crate::report::suppress::{Suppression, SuppressionKey};
use crate::report::writer::{log_report, log_summary};
use crate::report::writer_json::log_report_json;
use crate::report::{
    ErrorKey, FilterRule, LogReport, LogReportMetadata, LogReportPointers, LogReportStyle,
    OutputStyle, PointedMessage,
};
use crate::set;
use crate::text::Text;
use crate::token::Loc;
use crate::unsaved::read;

/// Error types that should be logged once when consolidating reports
static LOG_ONCE: LazyLock<TigerHashSet<ErrorKey>> = LazyLock::new(|| {
    set!([
        ErrorKey::MissingFile,
        ErrorKey::MissingItem,
        ErrorKey::MissingLocalization,
        ErrorKey::MissingPerspective,
        ErrorKey::MissingSound,
    ])
});

static ERRORS: LazyLock<Mutex<Errors>> = LazyLock::new(|| Mutex::new(Errors::default()));

#[allow(missing_debug_implementations)]
#[derive(Default)]
pub struct Errors<'a> {
    /// Extra loaded mods' error tags.
    pub(crate) loaded_mods_labels: Vec<String>,

    /// Loaded DLCs' error tags.
    pub(crate) loaded_dlcs_labels: Vec<String>,

    pub(crate) cache: Cache,

    /// Determines whether a report should be printed.
    pub(crate) filter: ReportFilter,

    /// Output color and style configuration.
    pub(crate) styles: OutputStyle,

    pub(crate) suppress: TigerHashMap<SuppressionKey<'a>, Vec<Suppression>>,
    // The range is decomposed into its start and end bounds in order to
    // avoid dyn shenanigans with the RangeBounds trait.
    ignore: TigerHashMap<PathTableIndex, Vec<IgnoreEntry>>,

    /// All reports that passed the checks, stored here to be sorted before being emitted all at once.
    /// The "abbreviated" reports don't participate in this. They are still emitted immediately.
    /// It's a `HashSet` because duplicate reports are fairly common due to macro expansion and other revalidations.
    storage: TigerHashMap<LogReportMetadata, TigerHashSet<LogReportPointers>>,
}

impl Errors<'_> {
    fn should_suppress(&self, report: &LogReportMetadata, pointers: &LogReportPointers) -> bool {
        let key = SuppressionKey { key: report.key, message: Cow::Borrowed(&report.msg) };
        if let Some(v) = self.suppress.get(&key) {
            for suppression in v {
                if suppression.len() != pointers.len() {
                    continue;
                }
                for (s, p) in suppression.iter().zip(pointers.iter()) {
                    if *s.path == *p.loc.pathname()
                        && s.tag == p.msg
                        && s.line.as_deref() == self.cache.get_line(p.loc).as_deref()
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn should_ignore(&self, report: &LogReportMetadata, pointers: &LogReportPointers) -> bool {
        for p in pointers {
            if let Some(vec) = self.ignore.get(&p.loc.idx) {
                for entry in vec {
                    if (entry.start, entry.end).contains(&p.loc.line)
                        && entry.filter.matches(report.key, &report.msg)
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Perform some checks to see whether the report should actually be logged.
    /// If yes, it will add it to the storage.
    fn push_report(&mut self, report: LogReportMetadata, pointers: LogReportPointers) {
        if !self.filter.should_print_report(&report, &pointers)
            || self.should_suppress(&report, &pointers)
        {
            return;
        }
        self.storage.entry(report).or_default().insert(pointers);
    }

    /// Extract the stored reports, sort them, and return them as a vector.
    pub fn flatten_reports(
        &self,
        consolidate: bool,
    ) -> Vec<(&LogReportMetadata, Cow<'_, LogReportPointers>, usize)> {
        let mut reports: Vec<_> = self
            .storage
            .iter()
            .flat_map(|(report, occurrences)| -> Box<dyn Iterator<Item = _>> {
                let mut iterator =
                    occurrences.iter().filter(|pointers| !self.should_ignore(report, pointers));
                match report.style {
                    // The other pointers are only an example of how the script is called,
                    // so report each place in the script once.
                    LogReportStyle::Full if report.key == ErrorKey::NullScope => {
                        let mut examples: TigerHashMap<Loc, &LogReportPointers> =
                            TigerHashMap::default();
                        for pointers in iterator {
                            examples
                                .entry(pointers[0].loc)
                                .and_modify(|first| *first = min_by(*first, pointers, cmp_locs))
                                .or_insert(pointers);
                        }
                        Box::new(
                            examples
                                .into_values()
                                .map(move |pointers| (report, Cow::Borrowed(pointers), 0)),
                        )
                    }
                    LogReportStyle::Full => {
                        if consolidate && LOG_ONCE.contains(&report.key) {
                            if let Some(initial) = iterator.next() {
                                let (pointers, additional_count) = iterator.fold(
                                    (initial, 0usize),
                                    |(first_occurrence, count), e| {
                                        (min_by(first_occurrence, e, cmp_locs), count + 1)
                                    },
                                );
                                Box::new(once((report, Cow::Borrowed(pointers), additional_count)))
                            } else {
                                Box::new(empty())
                            }
                        } else {
                            Box::new(
                                iterator.map(move |pointers| (report, Cow::Borrowed(pointers), 0)),
                            )
                        }
                    }
                    LogReportStyle::Abbreviated => {
                        let mut pointers: Vec<_> = iterator.map(|o| o[0].clone()).collect();
                        pointers.sort_unstable_by_key(|p| p.loc);
                        Box::new(once((report, Cow::Owned(pointers), 0)))
                    }
                }
            })
            .collect();
        reports.sort_unstable_by(|(a, ap, _), (b, bp, _)| {
            // Severity in descending order
            let mut cmp = b.severity.cmp(&a.severity);
            if cmp != Ordering::Equal {
                return cmp;
            }
            // Confidence in descending order too
            cmp = b.confidence.cmp(&a.confidence);
            if cmp != Ordering::Equal {
                return cmp;
            }
            // If severity and confidence are the same, order by loc.
            cmp = ap.iter().map(|e| e.loc).cmp(bp.iter().map(|e| e.loc));
            // Fallback: order by message text, then by info text.
            if cmp == Ordering::Equal {
                cmp = a.msg.cmp(&b.msg).then_with(|| a.info.cmp(&b.info));
            }
            cmp
        });
        reports
    }

    /// Print the stored reports.
    /// Set `json` if they should be printed as a JSON array. Otherwise they are printed in the
    /// default output format.
    ///
    /// Note that the default output format is not stable across versions. It is meant for human
    /// readability and occasionally gets changed to improve that.
    ///
    /// Reports matched by `#tiger-ignore` directives will not be printed.
    ///
    /// Returns true iff any reports were printed.
    pub fn emit_reports<O: Write + Send>(
        &mut self,
        output: &mut O,
        json: bool,
        consolidate: bool,
        summary: bool,
    ) -> bool {
        let reports = self.flatten_reports(consolidate);
        let result = !reports.is_empty();
        self.cache.preload_lines(
            reports.iter().flat_map(|(_, pointers, _)| pointers.iter().map(|p| p.loc)),
        );
        if json {
            _ = writeln!(output, "[");
            let mut first = true;
            for (report, pointers, _) in &reports {
                if !first {
                    _ = writeln!(output, ",");
                }
                first = false;
                log_report_json(self, output, report, pointers);
            }
            _ = writeln!(output, "\n]");
        } else {
            for (report, pointers, additional) in &reports {
                log_report(self, output, report, pointers, *additional);
            }
            if summary {
                log_summary(output, &self.styles, &reports);
            }
        }
        self.storage.clear();
        result
    }

    pub fn store_source_file(&mut self, fullpath: PathBuf, source: Text) {
        self.cache.filecache.borrow_mut().insert(fullpath, source);
    }

    /// Get a mutable lock on the global ERRORS struct.
    ///
    /// # Panics
    /// May panic when the mutex has been poisoned by another thread.
    pub fn get_mut() -> MutexGuard<'static, Errors<'static>> {
        ERRORS.lock().unwrap()
    }

    /// Like [`Errors::get_mut`] but intended for read-only access.
    ///
    /// Currently there is no difference, but if the locking mechanism changes there may be a
    /// difference.
    ///
    /// # Panics
    /// May panic when the mutex has been poisoned by another thread.
    pub fn get() -> MutexGuard<'static, Errors<'static>> {
        ERRORS.lock().unwrap()
    }
}

#[derive(Debug, Default)]
pub(crate) struct Cache {
    /// Files that have been read in to get the lines where errors occurred.
    /// Cached here to avoid duplicate I/O and UTF-8 parsing.
    filecache: RefCell<TigerHashMap<PathBuf, Text>>,

    /// Files that have been linesplit, cached to avoid doing that work again
    linecache: RefCell<TigerHashMap<PathBuf, Vec<Text>>>,
}

impl Cache {
    /// Fetch the contents of a single line from a script file.
    pub(crate) fn get_line(&self, loc: Loc) -> Option<Text> {
        if loc.line == 0 {
            return None;
        }
        let index = loc.line as usize - 1;
        let fullpath = &*loc.fullpath();
        let mut linecache = self.linecache.borrow_mut();
        if let Some(lines) = linecache.get(fullpath) {
            return lines.get(index).cloned();
        }
        let mut filecache = self.filecache.borrow_mut();
        let lines = if let Some(contents) = filecache.get(fullpath) {
            contents.split_lines()
        } else {
            let contents = read_source(fullpath)?;
            let lines = contents.split_lines();
            filecache.insert(fullpath.to_path_buf(), contents);
            lines
        };
        let line = lines.get(index).cloned();
        linecache.insert(fullpath.to_path_buf(), lines);
        line
    }

    /// Fill the caches used by [`Cache::get_line`] for all the given locations, reading and
    /// splitting the files in parallel. This leaves the caches exactly as a series of `get_line`
    /// calls for those locations would, but is much faster when there are many files.
    fn preload_lines(&self, locs: impl Iterator<Item = Loc>) {
        let mut filecache = self.filecache.borrow_mut();
        let mut linecache = self.linecache.borrow_mut();

        let mut seen = TigerHashSet::default();
        let todo: Vec<(Arc<Path>, Option<Text>)> = locs
            .filter(|loc| loc.line != 0)
            .map(Loc::fullpath)
            .filter(|fullpath| {
                !linecache.contains_key(&**fullpath) && seen.insert(Arc::clone(fullpath))
            })
            .map(|fullpath| {
                let cached = filecache.get(&*fullpath).cloned();
                (fullpath, cached)
            })
            .collect();

        let loaded: Vec<_> = todo
            .into_par_iter()
            .filter_map(|(fullpath, cached)| {
                let (contents, from_disk) = match cached {
                    Some(contents) => (contents, false),
                    // If the file can't be read, leave it to get_line to fail on it again.
                    None => (read_source(&fullpath)?, true),
                };
                let lines = contents.split_lines();
                Some((fullpath, contents, from_disk, lines))
            })
            .collect();

        for (fullpath, contents, from_disk, lines) in loaded {
            if from_disk {
                filecache.insert(fullpath.to_path_buf(), contents);
            }
            linecache.insert(fullpath.to_path_buf(), lines);
        }
    }
}

/// Read a script file for showing its lines in reports.
fn read_source(fullpath: &Path) -> Option<Text> {
    let bytes = read(fullpath).ok()?;
    // Try decoding it as UTF-8. If that succeeds without errors, use it, otherwise fall back
    // to WINDOWS_1252. The decode method will do BOM stripping.
    let contents = match UTF_8.decode(&bytes) {
        (contents, _, false) => contents,
        (_, _, true) => WINDOWS_1252.decode(&bytes).0,
    };
    Some(contents.into_owned().into())
}

#[derive(Debug, Clone)]
pub struct IgnoreEntry {
    start: Bound<u32>,
    end: Bound<u32>,
    filter: IgnoreFilter,
}

/// Record a secondary mod to be loaded before the one being validated.
/// `label` is what it should be called in the error reports; ideally only a few characters long.
pub fn add_loaded_mod_root(label: String) {
    let mut errors = Errors::get_mut();
    errors.loaded_mods_labels.push(label);
}

/// Record a DLC directory from the vanilla installation.
/// `label` is what it should be called in the error reports.
pub fn add_loaded_dlc_root(label: String) {
    let mut errors = Errors::get_mut();
    errors.loaded_dlcs_labels.push(label);
}

/// While this is true, all new reports are dropped.
static MUTED: AtomicBool = AtomicBool::new(false);

/// Set whether to drop all new reports. It's used while validating only to collect information.
pub(crate) fn set_muted(muted: bool) {
    MUTED.store(muted, atomic::Ordering::Relaxed);
}

/// Store an error report to be emitted when [`emit_reports`] is called.
pub fn log((report, pointers): LogReport) {
    if MUTED.load(atomic::Ordering::Relaxed) {
        return;
    }
    record(|| SideEffect::Report((report.clone(), pointers.clone())));
    let pointers = pointed_msg_expansion(pointers);
    Errors::get_mut().push_report(report, pointers);
}

/// Compare the locations of two reports, for sorting.
#[allow(clippy::trivially_copy_pass_by_ref)] // the signature is required by `min_by`
fn cmp_locs(a: &&LogReportPointers, b: &&LogReportPointers) -> Ordering {
    a.iter().map(|p| p.loc).cmp(b.iter().map(|p| p.loc))
}

/// Expand `Vec<PointedMessage>`.
/// That is; for each `PointedMessage`, follow its location's link until such link is no
/// longer available, adding a newly created `PointedMessage` to the returned `Vec` for each linked
/// location.
fn pointed_msg_expansion(pointers: Vec<PointedMessage>) -> Vec<PointedMessage> {
    pointers
        .into_iter()
        .flat_map(|p| {
            let mut next_loc = Some(p.loc);
            let mut first = true;
            std::iter::from_fn(move || match next_loc {
                Some(mut stack) => {
                    next_loc = stack.link_idx.and_then(|idx| MACRO_MAP.get_loc(idx));
                    stack.link_idx = None;
                    let next = if first {
                        PointedMessage { loc: stack, length: p.length, msg: p.msg.clone() }
                    } else {
                        PointedMessage { loc: stack, length: 1, msg: Some("from here".into()) }
                    };
                    first = false;
                    Some(next)
                }
                None => None,
            })
        })
        .collect()
}

/// Tests whether the report might be printed. If false, the report will definitely not be printed.
pub fn will_maybe_log<E: ErrorLoc>(eloc: E, key: ErrorKey) -> bool {
    Errors::get().filter.should_maybe_print(key, eloc.into_loc())
}

/// Print all the stored reports to the error output.
/// Set `json` if they should be printed as a JSON array. Otherwise they are printed in the
/// default output format.
///
/// Note that the default output format is not stable across versions. It is meant for human
/// readability and occasionally gets changed to improve that.
///
/// Returns true iff any reports were printed.
pub fn emit_reports<O: Write + Send>(
    output: &mut O,
    json: bool,
    consolidate: bool,
    summary: bool,
) -> bool {
    Errors::get_mut().emit_reports(output, json, consolidate, summary)
}

/// Extract the stored reports, sort them, and return them as a hashmap with the occurrences for
/// each instance of metadata split out.
///
/// The stored reports will be left empty.
pub fn take_reports() -> TigerHashMap<LogReportMetadata, TigerHashSet<LogReportPointers>> {
    take(&mut Errors::get_mut().storage)
}

/// Forget everything that was recorded about the loaded files, so that they can be loaded again.
/// This includes the filter settings, which are loaded from the config file.
/// The output style and the suppressed reports are kept.
///
/// Any [`Everything`](crate::Everything), [`Loc`] and reports from before this call must not be
/// used anymore.
pub fn reset_for_reload() {
    let mut errors = Errors::get_mut();
    let styles = take(&mut errors.styles);
    let suppress = take(&mut errors.suppress);
    *errors = Errors { styles, suppress, ..Errors::default() };
    clear_inject_annotations();
    clear_no_ideology_annotations();
    clear_contract_annotations();
    MACRO_MAP.clear();
}

/// The global state that belongs to an [`Everything`](crate::Everything) that isn't the current one.
#[derive(Default)]
pub(crate) struct SavedState {
    errors: Errors<'static>,
    macros: MacroMap,
}

impl SavedState {
    /// Exchange this with the current global state, except for what [`reset_for_reload`] keeps.
    pub fn swap(&mut self) {
        let mut errors = Errors::get_mut();
        swap(&mut *errors, &mut self.errors);
        swap(&mut errors.styles, &mut self.errors.styles);
        swap(&mut errors.suppress, &mut self.errors.suppress);
        MACRO_MAP.swap(&self.macros);
    }
}

impl Debug for SavedState {
    fn fmt(&self, f: &mut Formatter) -> std::fmt::Result {
        f.debug_struct("SavedState").finish_non_exhaustive()
    }
}

/// Forget the contents of these files and their ignore comments, because they will be loaded again.
pub(crate) fn forget_files<'a, I: IntoIterator<Item = &'a FileEntry>>(files: I) {
    let mut errors = Errors::get_mut();
    for entry in files {
        if let Some(idx) = entry.path_idx() {
            errors.ignore.remove(&idx);
        }
        errors.cache.filecache.get_mut().remove(entry.fullpath());
        errors.cache.linecache.get_mut().remove(entry.fullpath());
    }
}

/// Put back reports that were extracted with [`take_reports`], next to any newer ones.
pub(crate) fn restore_reports(
    reports: TigerHashMap<LogReportMetadata, TigerHashSet<LogReportPointers>>,
) {
    let storage = &mut Errors::get_mut().storage;
    for (report, occurrences) in reports {
        storage.entry(report).or_default().extend(occurrences);
    }
}

pub fn store_source_file(fullpath: PathBuf, source: Text) {
    record(|| SideEffect::SourceFile(fullpath.clone(), source.clone()));
    Errors::get_mut().store_source_file(fullpath, source);
}

/// Don't show reports about these lines of the file that `file` is in, if they match the filter.
pub fn register_ignore_filter<R>(file: Loc, lines: R, filter: IgnoreFilter)
where
    R: RangeBounds<u32>,
{
    let start = lines.start_bound().cloned();
    let end = lines.end_bound().cloned();
    register_ignore_entry(file.idx, IgnoreEntry { start, end, filter });
}

pub(crate) fn register_ignore_entry(file: PathTableIndex, entry: IgnoreEntry) {
    record(|| SideEffect::Ignore(file, entry.clone()));
    Errors::get_mut().ignore.entry(file).or_default().push(entry);
}

// =================================================================================================
// =============== Configuration (Output style):
// =================================================================================================

/// Override the default `OutputStyle`. (Controls ansi colors)
pub fn set_output_style(style: OutputStyle) {
    Errors::get_mut().styles = style;
}

/// Disable color in the output.
pub fn disable_ansi_colors() {
    Errors::get_mut().styles = OutputStyle::no_color();
}

// =================================================================================================
// =============== Configuration (Filter):
// =================================================================================================

/// Configure the error reporter to show errors that are in the base game code.
/// Normally those are filtered out, to only show errors that involve the mod's code.
pub fn set_show_vanilla(v: bool) {
    Errors::get_mut().filter.show_vanilla = v;
}

/// Configure the error reporter to show errors that are in extra loaded mods.
/// Normally those are filtered out, to only show errors that involve the mod's code.
pub fn set_show_loaded_mods(v: bool) {
    Errors::get_mut().filter.show_loaded_mods = v;
}

/// Configure the error reporter to only show errors that match this [`FilterRule`].
pub(crate) fn set_predicate(predicate: FilterRule) {
    Errors::get_mut().filter.predicate = predicate;
}
