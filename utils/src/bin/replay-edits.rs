//! Checks that reloading a mod after an edit gives the same reports as a fresh start.
//!
//! It makes random edits to a copy of the mod. After each one, it validates the mod again in this
//! process and also in a new process, and compares the reports. The edits depend only on the seed,
//! so a failure can be reproduced.
//!
//! This process gets the edits as unsaved changes, while the new process reads them from disk.
//! It also checks that a preview based on the previous check has the same reports about the edited file
//! as a preview after loading the whole mod.
//!
//! With `--saved`, both read them from disk, and some of the edits delete a whole file.

use std::collections::{BTreeMap, BTreeSet};
use std::env::{current_exe, temp_dir};
use std::ffi::OsStr;
use std::fs;
use std::io::{Write, stdout};
use std::mem::take;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, id};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use serde_json::Value;
use tiger_lib::{
    Everything, LastCheck, ModMetadata, VariableTypes, emit_reports, reset_for_reload,
    set_keep_parsed_files, set_show_loaded_mods, set_show_vanilla, set_unsaved_files,
};

/// How many fresh runs to compare with before deciding that a difference is real.
const MAX_FRESH_RUNS: usize = 4;
/// How many differing reports to print per edit.
const MAX_SHOWN: usize = 5;

#[derive(Debug, Parser)]
struct Cli {
    /// Path to the mod. It is copied, and only the copy is edited.
    modpath: PathBuf,
    /// Path to the game's main directory
    #[clap(long)]
    game: PathBuf,
    /// Path to the game's workshop directory
    #[clap(long)]
    workshop: Option<PathBuf>,
    /// Number of edits to make
    #[clap(long, default_value_t = 8)]
    edits: usize,
    #[clap(long, default_value_t = 1)]
    seed: u64,
    /// Save the edits before reloading, instead of passing them as unsaved changes
    #[clap(long)]
    saved: bool,
    /// Validate the mod once and print the reports. Used for the fresh runs.
    #[clap(long, hide = true)]
    fresh: bool,
}

/// The number of times that each report occurs.
type Reports = BTreeMap<String, usize>;

fn main() -> Result<()> {
    let cli = Cli::parse();
    if cli.fresh {
        let (reports, _, _) = validate(&cli, &cli.modpath, &mut VariableTypes::default(), None)?;
        stdout().write_all(&reports)?;
        return Ok(());
    }

    let copy = temp_dir().join(format!("tiger-replay-{}", id()));
    copy_dir(&cli.modpath, &copy)?;
    let result = replay(&cli, &copy);
    fs::remove_dir_all(&copy)?;
    let failures = result?;
    ensure!(failures == 0, "{failures} checks gave different reports than a fresh start");
    println!("All reports were the same as after a fresh start.");
    Ok(())
}

/// Return the number of edits after which the reports were wrong.
fn replay(cli: &Cli, root: &Path) -> Result<usize> {
    set_keep_parsed_files(true);
    let mut editor = Editor::new(root, cli.seed, cli.saved)?;
    let mut failures = 0;
    let mut reloaded = Reports::new();
    let mut variable_types = VariableTypes::default();
    let mut last_check: Option<LastCheck> = None;
    for i in 0..=cli.edits {
        let description = if i == 0 { "no edits".to_owned() } else { editor.edit(&reloaded)? };
        let edited = if cli.saved { Vec::new() } else { editor.undo_on_disk()? };
        // Editors don't include the byte order mark
        let unsaved: BTreeMap<PathBuf, String> = edited
            .iter()
            .map(|(path, contents)| {
                (path.clone(), contents.trim_start_matches('\u{feff}').to_owned())
            })
            .collect();
        set_unsaved_files(unsaved.clone());
        let latest = editor.latest.as_deref();
        let start = Instant::now();
        let quick_preview =
            last_check.as_mut().zip(latest).and_then(|(last, path)| last.preview(&unsaved, path));
        let quick_elapsed = start.elapsed().as_millis();
        let start = Instant::now();
        let (reports, preview, everything) = validate(cli, root, &mut variable_types, latest)?;
        let elapsed = start.elapsed().as_millis();
        last_check = Some(LastCheck::new(Arc::new(everything), unsaved));
        reloaded = parse_reports(&reports)?;
        for (path, contents) in edited {
            fs::write(path, contents)?;
        }
        let count: usize = reloaded.values().sum();
        println!("{i}: {description}: {count} reports in {elapsed} ms");
        if let Some(preview) = preview {
            let preview = parse_reports(&preview)?;
            if let (Some(quick), Some(path)) = (quick_preview, latest) {
                let quick = reports_about(path, &parse_reports(&quick)?)?;
                let expected = reports_about(path, &preview)?;
                println!("   quick preview: {} reports in {quick_elapsed} ms", quick.len());
                if quick != expected {
                    println!("   WRONG: the quick preview is different");
                    for report in quick.symmetric_difference(&expected).take(MAX_SHOWN) {
                        println!("   {report}");
                    }
                    failures += 1;
                }
            }
            let extra: Vec<_> = preview.keys().filter(|key| !reloaded.contains_key(*key)).collect();
            println!("   preview: {} reports that are not in the full check", extra.len());
            for report in extra.iter().take(MAX_SHOWN) {
                println!("   {report}");
            }
        }
        if !compare(cli, root, &reloaded)? {
            failures += 1;
        }
    }
    Ok(failures)
}

/// Load and validate the mod in this process, and return the reports as JSON.
/// Start with `variable_types`, and replace them with the ones that were inferred.
/// Also return the reports from a preview of the file `latest`. It must not affect the others.
/// The loaded mod is returned too.
fn validate(
    cli: &Cli,
    root: &Path,
    variable_types: &mut VariableTypes,
    latest: Option<&Path>,
) -> Result<(Vec<u8>, Option<Vec<u8>>, Everything)> {
    reset_for_reload();
    let replace_paths = ModMetadata::read(root)?.replace_paths();
    let workshop = cli.workshop.as_deref();
    let mut everything =
        Everything::new(None, Some(&cli.game), workshop, Some(root), replace_paths)?;
    everything.load_config_filtering_rules();
    // More reports make it more likely to notice a difference
    set_show_vanilla(true);
    set_show_loaded_mods(true);
    everything.load_all();
    everything.set_variable_types(take(variable_types));
    let preview = latest.and_then(|path| everything.preview_file(path));
    everything.validate_all();
    *variable_types = everything.variable_types();
    everything.check_rivers();
    let mut output = Vec::new();
    emit_reports(&mut output, true, false, false);
    Ok((output, preview, everything))
}

/// Validate the mod in a new process.
fn validate_fresh(cli: &Cli, root: &Path) -> Result<Reports> {
    let mut command = Command::new(current_exe()?);
    command.arg("--fresh").arg("--game").arg(&cli.game);
    if let Some(workshop) = &cli.workshop {
        command.arg("--workshop").arg(workshop);
    }
    let output = command.arg(root).stderr(Stdio::null()).output()?;
    ensure!(output.status.success(), "the fresh run failed: {}", output.status);
    parse_reports(&output.stdout)
}

fn parse_reports(json: &[u8]) -> Result<Reports> {
    let values: Vec<Value> = serde_json::from_slice(json).context("could not read reports")?;
    let mut reports = Reports::new();
    for value in values {
        *reports.entry(value.to_string()).or_default() += 1;
    }
    Ok(reports)
}

/// Compare the reports with those of a fresh run, and print the differences.
///
/// A few reports vary between fresh runs too, because they depend on the timing of the threads.
/// So accept a report if its count matches at least one of several fresh runs.
fn compare(cli: &Cli, root: &Path, reloaded: &Reports) -> Result<bool> {
    let mut wrong: Option<Reports> = None;
    for run in 1..=MAX_FRESH_RUNS {
        let fresh = validate_fresh(cli, root)?;
        let mut differing = Reports::new();
        for report in reloaded.keys().chain(fresh.keys()) {
            let expected = fresh.get(report).copied().unwrap_or(0);
            if reloaded.get(report).copied().unwrap_or(0) != expected {
                differing.insert(report.clone(), expected);
            }
        }
        if let Some(previous) = &wrong {
            differing.retain(|report, _| previous.contains_key(report));
        }
        if differing.is_empty() {
            if run > 1 {
                println!("   same as a fresh start, apart from reports that vary by themselves");
            }
            return Ok(true);
        }
        wrong = Some(differing);
    }

    let wrong = wrong.unwrap_or_default();
    println!("   WRONG: {} reports differ from a fresh start", wrong.len());
    for (report, expected) in wrong.iter().take(MAX_SHOWN) {
        let actual = reloaded.get(report).copied().unwrap_or(0);
        let value: Value = serde_json::from_str(report)?;
        let loc = &value["locations"][0];
        println!(
            "   {actual} instead of {expected}: {}:{} {} {}",
            loc["path"], loc["linenr"], value["key"], value["message"]
        );
    }
    Ok(false)
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        // This follows symlinks
        if entry.path().is_dir() {
            if entry.file_name() != ".git" {
                copy_dir(&entry.path(), &target)?;
            }
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Return the reports with a location in this file.
fn reports_about(path: &Path, reports: &Reports) -> Result<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    for report in reports.keys() {
        let value: Value = serde_json::from_str(report)?;
        let mut locations = value["locations"].as_array().into_iter().flatten();
        if locations.any(|loc| loc["fullpath"].as_str().map(Path::new) == Some(path)) {
            found.insert(report.clone());
        }
    }
    Ok(found)
}

/// Return the places in the mod that have reports, as paths and 0-based line numbers.
fn reported_lines(reports: &Reports) -> Result<Vec<(PathBuf, usize)>> {
    let mut found = BTreeSet::new();
    for report in reports.keys() {
        let value: Value = serde_json::from_str(report)?;
        for loc in value["locations"].as_array().into_iter().flatten() {
            if loc["from"] == "MOD"
                && let Some(path) = loc["fullpath"].as_str()
                && let Some(line) = loc["linenr"].as_u64()
            {
                found.insert((PathBuf::from(path), usize::try_from(line)?.saturating_sub(1)));
            }
        }
    }
    Ok(found.into_iter().collect())
}
/// Makes random edits to the files of a mod.
struct Editor {
    root: PathBuf,
    /// The files that can be edited, one list per file type. Script files come first.
    files: Vec<Vec<PathBuf>>,
    /// The original contents of the files that were edited.
    originals: Vec<(PathBuf, String)>,
    /// The file that was edited last.
    latest: Option<PathBuf>,
    random: Random,
    /// Whether deleting a whole file is one of the possible edits.
    delete_files: bool,
}

impl Editor {
    fn new(root: &Path, seed: u64, delete_files: bool) -> Result<Self> {
        let mut files = Vec::new();
        for extension in ["txt", "yml", "gui"] {
            let mut found = Vec::new();
            find_files(root, OsStr::new(extension), &mut found)?;
            found.sort();
            if !found.is_empty() {
                files.push(found);
            }
        }
        if files.is_empty() {
            bail!("the mod has no files to edit");
        }
        Ok(Self {
            root: root.to_owned(),
            files,
            originals: Vec::new(),
            latest: None,
            random: Random(seed),
            delete_files,
        })
    }

    /// Put the original contents of the edited files back on disk, and return the edited contents.
    fn undo_on_disk(&self) -> Result<Vec<(PathBuf, String)>> {
        let mut edited = Vec::new();
        for (path, original) in &self.originals {
            edited.push((path.clone(), fs::read_to_string(path)?));
            fs::write(path, original)?;
        }
        Ok(edited)
    }

    /// Make one edit, and return a description of it.
    /// `reports` are the current reports about the mod.
    fn edit(&mut self, reports: &Reports) -> Result<String> {
        if !self.originals.is_empty() && self.random.below(3) == 0 {
            let index = self.random.below(self.originals.len());
            let (path, contents) = self.originals.swap_remove(index);
            fs::write(&path, contents)?;
            self.latest = Some(path.clone());
            return Ok(format!("restore {}", self.display(&path)));
        }
        let reported = reported_lines(reports)?;
        loop {
            // Most lines have no reports, so edits there would rarely show that something was
            // left over from an earlier load. Edit a line with a report half of the time.
            let aim_at_report = !reported.is_empty() && self.random.below(2) == 0;
            let target = aim_at_report.then(|| reported[self.random.below(reported.len())].clone());
            let path = if let Some((path, _)) = &target {
                path.clone()
            } else {
                // Script has the most interactions between files, so prefer it.
                let kind =
                    if self.random.below(2) == 0 { 0 } else { self.random.below(self.files.len()) };
                self.files[kind][self.random.below(self.files[kind].len())].clone()
            };
            let Ok(contents) = fs::read_to_string(&path) else { continue };
            if self.delete_files && self.random.below(4) == 0 {
                fs::remove_file(&path)?;
                let description = format!("delete file {}", self.display(&path));
                if !self.originals.iter().any(|(p, _)| *p == path) {
                    self.originals.push((path, contents));
                }
                self.latest = None;
                return Ok(description);
            }
            let mut lines: Vec<String> = contents.lines().map(str::to_owned).collect();
            // Leave the first line alone, because it has the byte order mark.
            let mut candidates: Vec<usize> =
                (1..lines.len()).filter(|&i| !lines[i].trim().is_empty()).collect();
            if let Some((_, line)) = target {
                candidates.retain(|&i| i == line);
            }
            if candidates.is_empty() {
                continue;
            }
            let at = candidates[self.random.below(candidates.len())];
            let action = self.change_line(&mut lines, at);
            if !self.originals.iter().any(|(p, _)| *p == path) {
                self.originals.push((path.clone(), contents));
            }
            // End the file with a newline
            lines.push(String::new());
            fs::write(&path, lines.join("\n"))?;
            self.latest = Some(path.clone());
            return Ok(format!("{action} {}:{}", self.display(&path), at + 1));
        }
    }

    fn change_line(&mut self, lines: &mut Vec<String>, at: usize) -> &'static str {
        match self.random.below(5) {
            0 => {
                lines.remove(at);
                "delete line"
            }
            1 => {
                lines.insert(at, lines[at].clone());
                "duplicate line"
            }
            2 => {
                lines.insert(at, "#tiger-ignore".to_owned());
                "ignore line"
            }
            3 => {
                // Delete the top-level item that contains the line
                let is_start = |line: &String| {
                    line.starts_with(|c: char| c.is_alphanumeric()) && line.contains('{')
                };
                let start = (1..=at).rev().find(|&i| is_start(&lines[i])).unwrap_or(at);
                let end = (at..lines.len()).find(|&i| lines[i].starts_with('}')).unwrap_or(at);
                lines.drain(start..=end);
                "delete item"
            }
            _ => {
                // Rename the first word
                let line = &mut lines[at];
                let is_word = |c: char| c.is_alphanumeric() || c == '_';
                let start = line.find(is_word).unwrap_or(0);
                let end = line[start..].find(|c| !is_word(c)).map_or(line.len(), |i| start + i);
                line.insert_str(end, "_renamed");
                "rename on line"
            }
        }
    }

    fn display(&self, path: &Path) -> String {
        path.strip_prefix(&self.root).unwrap_or(path).display().to_string()
    }
}

fn find_files(dir: &Path, extension: &OsStr, found: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            find_files(&path, extension, found)?;
        } else if path.extension() == Some(extension) {
            found.push(path);
        }
    }
    Ok(())
}

/// A small random number generator (splitmix64), so that the edits are the same on every run.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        usize::try_from(z % limit as u64).unwrap_or(0)
    }
}
