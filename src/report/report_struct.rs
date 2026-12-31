use serde::Serialize;
use strum_macros::{Display, EnumCount, EnumIter, EnumString, IntoStaticStr};

use crate::report::ErrorKey;
use crate::token::{Loc, Token};

pub type LogReport = (LogReportMetadata, LogReportPointers);

#[derive(Debug, Copy, Clone, Hash, PartialEq, Eq)]
pub enum LogReportStyle {
    Full,
    Abbreviated,
}

/// Describes a report about a potentially problematic situation that can be logged.
#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub struct LogReportMetadata {
    /// Used for choosing output colors and for filtering reports.
    pub severity: Severity,
    /// Mostly used for filtering reports.
    pub confidence: Confidence,
    /// Defines the problem category. Used for filtering reports.
    pub key: ErrorKey,
    /// The primary error message. A short description of the problem.
    pub msg: String,
    /// Optional info message to be printed at the end.
    pub info: Option<String>,
    /// Optional wiki link to be printed at the end.
    pub wiki: Option<String>,
    /// Optional way to solve the problem, for editors to offer.
    pub fix: Option<Fix>,
    // /// Output style for this report
    pub style: LogReportStyle,
}

/// A change to the script that solves the reported problem.
#[derive(Debug, Clone, Hash, PartialEq, Eq, Serialize)]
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
#[derive(Debug, Clone, Hash, PartialEq, Eq, Serialize)]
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

impl Guard {
    /// Only use the effect or trigger `key` if `checked` exists. `target` is the argument at the first
    /// location of the report.
    pub fn new(key: &Token, target: &Token, checked: &str, is_trigger: bool) -> Self {
        Self {
            key: key.to_string(),
            word: target.to_string(),
            condition: format!("exists = {checked}"),
            is_trigger,
            default: None,
        }
    }
}

impl Fix {
    /// `token` must be the first location of the report.
    pub fn replace<S: Into<String>>(token: &Token, new: S) -> Self {
        Self::Replace { old: token.to_string(), new: vec![new.into()] }
    }

    /// Put one of these prefixes, such as `REPLACE`, before `token`.
    pub fn add_prefix(token: &Token, prefixes: &[&str]) -> Self {
        let new = prefixes.iter().map(|prefix| format!("{prefix}:{token}")).collect();
        Self::Replace { old: token.to_string(), new }
    }
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub struct PointedMessage {
    /// Which file and where in the file the error occurs.
    /// Might point to a whole file, rather than a specific location in the file.
    pub loc: Loc,
    /// The length of the offending phrase in characters.
    /// Set this to 1 if the length cannot be determined.
    /// This will determine the number of carets that are printed at the given location.
    /// e.g.:     ^^^^^^^^^
    /// A length of 0 will hide the carets
    /// TODO: If we end up adding length to Loc, this field can be deleted.
    pub length: usize,
    /// A short message that will be printed at the caret location.
    pub msg: Option<String>,
}

impl PointedMessage {
    pub fn new(loc: Loc) -> Self {
        Self { loc, msg: None, length: 0 }
    }
}

/// Should contain one or more elements.
pub type LogReportPointers = Vec<PointedMessage>;

pub fn pointer_indentation(pointers: &LogReportPointers) -> usize {
    pointers.iter().map(|pointer| pointer.loc.line.to_string().len()).max().unwrap_or(0)
}

/// Determines the output colour.
/// User can also filter by minimum severity level: e.g. don't show me Info-level messages.
///
/// The order of these enum values determines the level of severity they denote.
/// Do not change the order unless you mean to change the logic of the program!
#[derive(
    Default,
    Debug,
    Display,
    Clone,
    Copy,
    Ord,
    PartialOrd,
    Eq,
    PartialEq,
    Hash,
    IntoStaticStr,
    EnumString,
    EnumCount,
    EnumIter,
    Serialize,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum Severity {
    /// These are things that aren't necessarily wrong, but there may be a better, more
    /// idiomatic way to do it. This may also include performance issues.
    Tips,
    /// This code smells.
    /// The player is unlikely to be impacted directly, but developers working on this codebase
    /// will likely experience maintenance headaches.
    Untidy,
    /// This will result in glitches that will noticeably impact the player's gaming experience.
    /// Missing translations are an example.
    #[default]
    Warning,
    /// This code probably doesn't work as intended. The player may experience bugs.
    Error,
    /// This is likely to cause crashes.
    Fatal,
}

impl Severity {
    /// Reduce the severity to at most `max_sev`, unless severity is `Fatal`, then stays `Fatal`.
    #[must_use]
    pub fn at_most(self, max_sev: Severity) -> Severity {
        if self == Severity::Fatal { Severity::Fatal } else { self.min(max_sev) }
    }
}

/// Mostly invisible in the output.
/// User can filter by minimum confidence level.
/// This would be a dial for how many false positives they're willing to put up with.
///
/// The order of these enum values determines the level of confidence they denote.
/// Do not change the order unless you mean to change the logic of the program!
#[derive(
    Default,
    Debug,
    Clone,
    Copy,
    Ord,
    PartialOrd,
    Eq,
    PartialEq,
    Hash,
    IntoStaticStr,
    EnumIter,
    EnumString,
    Serialize,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum Confidence {
    /// Quite likely to be a false positive.
    Weak,
    /// Reasonably confident that the problem is real.
    #[default]
    Reasonable,
    /// Very confident that this problem is real.
    Strong,
}
