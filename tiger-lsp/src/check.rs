//! Runs `vic3-tiger --json` in the background and reads its reports.

use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;

use anyhow::{Context, Result, bail};
use crossbeam_channel::Sender;
use serde::Deserialize;

/// One report in the output of `vic3-tiger --json`.
#[derive(Debug, Deserialize)]
pub struct Report {
    pub severity: Severity,
    pub key: String,
    pub message: String,
    pub info: Option<String>,
    pub wiki: Option<String>,
    pub locations: Vec<Location>,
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

#[derive(Debug, Deserialize)]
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

/// Everything a tiger process has written.
#[derive(Debug)]
pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: String,
}

/// A running tiger process. It is killed when dropped.
#[derive(Debug)]
pub struct Check {
    pub root: PathBuf,
    child: Child,
}

impl Check {
    /// Start checking the mod in `root`. The output is sent to `done` when tiger has finished.
    pub fn start(
        tiger: &Path,
        args: &[OsString],
        root: PathBuf,
        done: Sender<Output>,
    ) -> Result<Self> {
        let mut child = Command::new(tiger)
            .arg("--json")
            .args(args)
            .arg("--")
            .arg(&root)
            // Stdin is the connection to the editor, so don't let tiger inherit it.
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("could not run {}", tiger.display()))?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        thread::spawn(move || {
            // Read both at the same time, so that tiger can't block on a full pipe.
            let stderr = thread::spawn(move || read_all(stderr));
            let stdout = read_all(stdout).unwrap_or_default();
            let stderr = stderr.join().ok().and_then(Result::ok).unwrap_or_default();
            let stderr = String::from_utf8_lossy(&stderr).into_owned();
            // This only fails if the server is shutting down.
            let _ = done.send(Output { stdout, stderr });
        });
        Ok(Self { root, child })
    }

    /// Get the reports from the output of this check.
    pub fn finish(mut self, output: &Output) -> Result<Vec<Report>> {
        let status = self.child.wait()?;
        if !status.success() {
            let stderr = output.stderr.trim();
            let message = stderr.find("Error: ").map_or(stderr, |i| &stderr[i + 7..]);
            bail!("vic3-tiger failed ({status}): {message}");
        }
        serde_json::from_slice(&output.stdout).context("could not read the vic3-tiger reports")
    }
}

impl Drop for Check {
    fn drop(&mut self) {
        // Both are harmless if the process has already finished.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_all<R: Read>(pipe: Option<R>) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}
