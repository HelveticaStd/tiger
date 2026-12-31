//! Runs `vic3-tiger` in the background and reads its reports.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::thread;

use anyhow::{Context, Result};
use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};

/// A request to `vic3-tiger --serve`.
#[derive(Debug, Serialize)]
pub struct Request<'a> {
    /// The contents of files with unsaved changes, by full path.
    pub unsaved: BTreeMap<&'a str, &'a str>,
    /// The full path of a file to check before the others, for a [`Response::Preview`].
    pub first: Option<&'a Path>,
}

/// A question to `vic3-tiger --serve`, which is answered with the results of an earlier check.
#[derive(Debug, Serialize)]
pub struct Query<'a> {
    pub id: u64,
    #[serde(flatten)]
    pub question: Question<'a>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Question<'a> {
    /// Find the definitions of what is at this place.
    Definition(Place<'a>),
    /// Describe what is at this place.
    Hover(Place<'a>),
    /// Find names that can be typed here.
    Completion(CompletionContext<'a>),
    /// Describe the words of a script.
    Highlight(Script<'a>),
}

/// The words and blocks of a script file.
#[derive(Debug, Serialize)]
pub struct Script<'a> {
    pub path: &'a Path,
    /// Every block comes after the one that contains it.
    pub blocks: Vec<ScriptBlock<'a>>,
    pub words: Vec<ScriptWord<'a>>,
}

#[derive(Debug, Serialize)]
pub struct ScriptBlock<'a> {
    /// The index of the block that contains this one.
    pub parent: Option<usize>,
    #[serde(flatten)]
    pub block: OpenBlock<'a>,
}

#[derive(Debug, Serialize)]
pub struct ScriptWord<'a> {
    /// The index of the block that contains the field.
    pub block: Option<usize>,
    /// The key of the field, if the word is its value or is in a list that is its value. Otherwise
    /// the word is itself a key.
    pub field: Option<&'a str>,
    pub text: &'a str,
}

/// The script before the cursor.
#[derive(Debug, Serialize)]
pub struct CompletionContext<'a> {
    pub path: &'a Path,
    /// The blocks that contain the cursor, outermost first.
    pub blocks: Vec<OpenBlock<'a>>,
    /// The key of the field, if the cursor is at its value.
    pub field: Option<&'a str>,
    /// The part of the word that is before the cursor.
    pub typed: &'a str,
}

#[derive(Debug, Serialize)]
pub struct OpenBlock<'a> {
    /// It is empty if the block has no key.
    pub key: &'a str,
    /// The location of the opening brace in the latest complete check. Both start at 1, and the
    /// column counts characters. The line is 0 if the block is new.
    pub line: u32,
    pub column: u32,
}

#[derive(Debug, Serialize)]
pub struct Place<'a> {
    pub path: &'a Path,
    /// Both start at 1, and the column counts characters.
    pub line: u32,
    pub column: u32,
    /// The word at this place. It's used if tiger doesn't know what the place refers to.
    pub word: &'a str,
    /// If the word is in a datafunction expression, this is the text from the `[` to the end of the
    /// word.
    pub expression: Option<&'a str>,
}

/// A request to `vic3-tiger --serve-syntax`. The response is a list of reports.
#[derive(Debug, Serialize)]
pub struct SyntaxRequest<'a> {
    /// The full path of a file in the mod.
    pub path: &'a Path,
    pub contents: &'a str,
}

/// A response from `vic3-tiger --serve`, unless the check was canceled.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum Response {
    /// The reports from checking only the first file. The complete response comes after it.
    Preview { preview: Vec<Report> },
    Complete {
        reports: Vec<Report>,
        /// The scope types of the script blocks, by full path.
        scopes: BTreeMap<PathBuf, Vec<ScopeHint>>,
    },
    /// From now on, queries are answered with the results of the next complete check. There is one
    /// of these for each complete check, in the same order.
    Indexed { indexed: bool },
    /// The answer to the [`Query`] with this id, if that was a [`Question::Definition`].
    Definitions { id: u64, definitions: Vec<Definition> },
    /// The answer to the [`Query`] with this id, if that was a [`Question::Hover`].
    Symbols { id: u64, symbols: Vec<SymbolInfo> },
    /// The answer to the [`Query`] with this id, if that was a [`Question::Completion`].
    Completions { id: u64, completions: Completions },
    /// The answer to the [`Query`] with this id, if that was a [`Question::Highlight`].
    Highlights { id: u64, highlights: Vec<Highlight> },
}

#[derive(Debug, Deserialize)]
pub struct Completions {
    /// The names replace what was typed after this many characters.
    pub start: usize,
    pub items: Vec<Completion>,
}

#[derive(Debug, Deserialize)]
pub struct Completion {
    pub name: String,
    /// For example `law type` or `effect`.
    pub kind: String,
    /// The localization for the name.
    pub text: Option<String>,
    /// The arguments and return type of a datafunction.
    pub signature: Option<String>,
}

/// What a word or a part of it is.
#[derive(Debug, Deserialize)]
pub struct Highlight {
    /// The index in [`Script::words`].
    pub word: usize,
    /// The start and length of the part, in bytes.
    pub start: usize,
    pub length: usize,
    pub kind: HighlightKind,
    /// Is this where the name is defined?
    pub definition: bool,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HighlightKind {
    /// A part of a scope chain
    Scope,
    /// A trigger or effect of the game
    Builtin,
    /// A scripted effect, trigger, value, list or modifier
    Scripted,
    /// An iterator, or a trigger or effect that contains others
    Control,
    Field,
    Item,
    Variable,
    /// A name that was made with `save_scope_as`
    NamedScope,
    /// One of a fixed list of values
    Choice,
    Localization,
    /// Text in a datafunction expression that is not a known name
    Text,
}

/// What is known about an item or variable.
#[derive(Debug, Deserialize)]
pub struct SymbolInfo {
    /// For example `law type` or `global variable`.
    pub kind: String,
    pub name: String,
    /// The localization for the name.
    pub text: Option<String>,
    /// The scope types of a variable's value.
    pub value: Option<String>,
    /// The arguments and return type of a datafunction.
    pub signature: Option<String>,
    pub definitions: Vec<Definition>,
}

/// A place where something is defined.
#[derive(Debug, Deserialize)]
pub struct Definition {
    pub path: PathBuf,
    /// The path inside the game or mod.
    pub local: PathBuf,
    /// Is it in the base game or a DLC?
    pub vanilla: bool,
    /// Both start at 1, and the column counts characters. The line is 0 for the file as a whole.
    pub line: u32,
    pub column: usize,
    /// The number of characters.
    pub length: usize,
}

/// The scope types of `this` in one block.
#[derive(Debug, Deserialize)]
pub struct ScopeHint {
    /// The location of the block's opening brace. Both start at 1, and the column counts characters.
    pub line: u32,
    pub column: usize,
    pub scopes: String,
}

/// One report in the response from `vic3-tiger --serve`.
#[derive(Debug, Deserialize)]
pub struct Report {
    pub severity: Severity,
    pub key: String,
    pub message: String,
    pub info: Option<String>,
    pub wiki: Option<String>,
    pub fix: Option<Fix>,
    pub locations: Vec<Location>,
}

/// A change to the script that solves the reported problem.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Fix {
    /// Add these modifiers and their totals to the `#tiger-inject` annotation of the modifier block
    /// that contains the first location of the report.
    AnnotateInject(Vec<(String, String)>),
    /// Replace the text at the first location of the report. If there are several `new` texts, then
    /// the user has to choose one.
    Replace {
        /// The text that should be there now.
        old: String,
        new: Vec<String>,
    },
    /// Change the `=` after the scope chain at the first location to `?=`.
    UseQuestionMark {
        /// The part of the scope chain that should be at the first location now.
        link: String,
    },
    /// Put a check around the effect or trigger that contains the first location of the report.
    Guard(Guard),
    /// Change the global variable at the first location to a local one, everywhere in the file.
    UseLocalVariable {
        name: String,
        /// How many uses of the variable there are.
        places: usize,
    },
}

/// An effect or trigger that should only be reached if `condition` is true.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Guard {
    /// The key of the effect or trigger.
    pub key: String,
    /// The whole word that should be at the first location now.
    pub word: String,
    /// A trigger such as `exists = c:GER`, for the scope that `key` is used in.
    pub condition: String,
    pub is_trigger: bool,
    /// An effect that makes `condition` true. The user can choose to use it before `key` if the
    /// condition is false, instead of skipping `key`.
    pub default: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Severity {
    Tips,
    Untidy,
    Warning,
    Error,
    Fatal,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Location {
    /// Which part of the loaded files this is in. It is "MOD" for the mod being checked.
    pub from: String,
    pub fullpath: PathBuf,
    /// Starts at 1. It is `None` if the report is about the whole file.
    pub linenr: Option<u32>,
    /// Starts at 1, and counts characters.
    pub column: Option<usize>,
    /// The number of characters to highlight. It is `None` in reports that list whole files.
    pub length: Option<usize>,
    /// The text of the line.
    pub line: Option<String>,
    /// A message about this location.
    pub tag: Option<String>,
}

/// Something that a tiger process did.
#[derive(Debug)]
pub struct Event {
    /// The id of the [`Worker`].
    pub worker: u64,
    pub kind: EventKind,
}

#[derive(Debug)]
pub enum EventKind {
    /// A line that was written to stderr.
    Log(String),
    /// The response to a request.
    Response(Vec<u8>),
    /// The process has stopped. Contains everything that it wrote to stderr.
    Exited(String),
}

/// A running tiger process, which can check one mod or its files repeatedly. It is killed when dropped.
#[derive(Debug)]
pub struct Worker {
    pub id: u64,
    pub root: PathBuf,
    child: Child,
    stdin: Option<ChildStdin>,
}

impl Worker {
    /// Start a process for the mod in `root`. What it does is sent to `events`.
    /// `mode` is the option for the kind of requests that it should accept.
    pub fn start(
        id: u64,
        mode: &str,
        tiger: &Path,
        args: &[OsString],
        root: PathBuf,
        events: Sender<Event>,
    ) -> Result<Self> {
        let mut child = Command::new(tiger)
            .arg(mode)
            .args(args)
            .arg("--")
            .arg(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("could not run {}", tiger.display()))?;

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // Sending only fails if the server is shutting down.
        let send = move |kind| _ = events.send(Event { worker: id, kind });
        thread::spawn(move || {
            // Read both at the same time, so that tiger can't block on a full pipe.
            let send_log = send.clone();
            let log = thread::spawn(move || {
                let mut log = String::new();
                for line in stderr.into_iter().flat_map(lines) {
                    let line = String::from_utf8_lossy(&line);
                    log.push_str(&line);
                    if !line.trim().is_empty() {
                        send_log(EventKind::Log(line.trim_end().to_owned()));
                    }
                }
                log
            });
            for line in stdout.into_iter().flat_map(lines) {
                // The last line is incomplete if the process was killed.
                if line.ends_with(b"\n") {
                    send(EventKind::Response(line));
                }
            }
            send(EventKind::Exited(log.join().unwrap_or_default()));
        });
        Ok(Self { id, root, child, stdin })
    }

    /// Send a request. With `--serve`, a request for a check cancels the one in progress, which still
    /// gets a response.
    pub fn request<R: Serialize>(&mut self, request: &R) -> Result<()> {
        let mut line = serde_json::to_vec(request)?;
        line.push(b'\n');
        if let Some(stdin) = &mut self.stdin {
            // This fails if the process has stopped. The reason comes with `EventKind::Exited`.
            let _ = stdin.write_all(&line);
        }
        Ok(())
    }

    /// Describe why the process stopped, given what it wrote to stderr.
    pub fn failure(mut self, stderr: &str) -> String {
        let status = self.child.wait().map_or_else(|e| e.to_string(), |status| status.to_string());
        let stderr = stderr.trim();
        let message = stderr.rfind("Error: ").map_or(stderr, |i| &stderr[i + 7..]);
        format!("vic3-tiger failed ({status}): {message}")
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Both are harmless if the process has already finished.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Iterate over the lines, including their newlines.
fn lines<R: std::io::Read>(pipe: R) -> impl Iterator<Item = Vec<u8>> {
    let mut reader = BufReader::new(pipe);
    std::iter::from_fn(move || {
        let mut line = Vec::new();
        reader.read_until(b'\n', &mut line).ok().filter(|&n| n > 0).map(|_| line)
    })
}
