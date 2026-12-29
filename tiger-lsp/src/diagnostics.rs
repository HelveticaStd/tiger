//! Converts tiger's reports to LSP diagnostics.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::str::FromStr;

use lsp_types::{
    CodeDescription, Diagnostic, DiagnosticRelatedInformation, DiagnosticSeverity,
    Location as LspLocation, NumberOrString, Position, Range, Uri,
};

use crate::check::{Location, Report, Severity};
use crate::uri::path_to_uri;

/// Convert the reports to diagnostics, grouped by file.
/// `with_related` is whether the editor supports related locations.
pub fn from_reports(reports: &[Report], with_related: bool) -> BTreeMap<Uri, Vec<Diagnostic>> {
    let mut files: BTreeMap<Uri, Vec<Diagnostic>> = BTreeMap::new();
    let mut add = |report: &Report, primary: &Location, others: &[&Location]| {
        if let Some(uri) = path_to_uri(&primary.fullpath) {
            let diagnostic = diagnostic(report, primary, others, with_related);
            files.entry(uri).or_default().push(diagnostic);
        }
    };

    for report in reports {
        if report.locations.iter().all(|loc| loc.length.is_none()) {
            // An abbreviated report, which lists all the files that have the same problem.
            for loc in &report.locations {
                add(report, loc, &[]);
            }
        } else {
            // The first location is the most important one, but it can be in a vanilla file.
            // Prefer one that the user can edit.
            let index = report.locations.iter().position(|loc| loc.from == "MOD").unwrap_or(0);
            let primary = &report.locations[index];
            let others: Vec<_> = report
                .locations
                .iter()
                .enumerate()
                .filter_map(|(i, loc)| (i != index).then_some(loc))
                .collect();
            add(report, primary, &others);
        }
    }
    files
}

fn diagnostic(
    report: &Report,
    primary: &Location,
    others: &[&Location],
    with_related: bool,
) -> Diagnostic {
    let mut message = report.message.clone();
    for extra in [&primary.tag, &report.info].into_iter().flatten() {
        message.push('\n');
        message.push_str(extra);
    }

    let related: Vec<_> = others
        .iter()
        .filter_map(|loc| {
            Some(DiagnosticRelatedInformation {
                location: LspLocation::new(path_to_uri(&loc.fullpath)?, range(loc)),
                message: loc.tag.clone().unwrap_or_else(|| report.message.clone()),
            })
        })
        .collect();

    // The fix is for the first location, which is not always the primary one.
    let is_first = report.locations.first().is_some_and(|first| std::ptr::eq(first, primary));
    let fix = report.fix.as_ref().filter(|_| is_first);
    Diagnostic {
        range: range(primary),
        severity: Some(match report.severity {
            Severity::Fatal | Severity::Error => DiagnosticSeverity::ERROR,
            Severity::Warning => DiagnosticSeverity::WARNING,
            Severity::Untidy => DiagnosticSeverity::INFORMATION,
            Severity::Tips => DiagnosticSeverity::HINT,
        }),
        code: Some(NumberOrString::String(report.key.clone())),
        code_description: report
            .wiki
            .as_deref()
            .and_then(|wiki| Uri::from_str(wiki).ok())
            .map(|href| CodeDescription { href }),
        source: Some("tiger".to_owned()),
        message,
        related_information: (with_related && !related.is_empty()).then_some(related),
        tags: None,
        data: fix.and_then(|fix| serde_json::to_value(fix).ok()),
    }
}

fn range(loc: &Location) -> Range {
    let Some(linenr) = loc.linenr else {
        return Range::default();
    };
    let mut start = loc.column.unwrap_or(1).saturating_sub(1);
    if linenr == 1 && column_includes_bom(&loc.fullpath) {
        start = start.saturating_sub(1);
    }
    let end = start + loc.length.unwrap_or(0);

    let text = loc.line.as_deref().unwrap_or_default();
    let line = linenr.saturating_sub(1);
    Range::new(
        Position::new(line, utf16_column(text, start)),
        Position::new(line, utf16_column(text, end)),
    )
}

/// Convert a character count to the UTF-16 count that LSP uses. It is limited to the end of the line.
pub fn utf16_column(text: &str, chars: usize) -> u32 {
    text.chars().take(chars).map(|c| if c.len_utf16() == 2 { 2 } else { 1 }).sum()
}

/// Tiger counts the byte order mark as a character in localization files. Editors don't.
pub fn column_includes_bom(path: &Path) -> bool {
    let mut start = [0; 3];
    path.extension().is_some_and(|ext| ext == "yml")
        && File::open(path).and_then(|mut file| file.read_exact(&mut start)).is_ok()
        && start == *b"\xef\xbb\xbf"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    const ROOT: &str = "C:/";
    #[cfg(not(windows))]
    const ROOT: &str = "/";

    fn location(from: &str, file: &str, length: Option<usize>) -> Location {
        Location {
            from: from.to_owned(),
            fullpath: Path::new(ROOT).join(file),
            linenr: Some(3),
            column: Some(1),
            length,
            line: Some("key = value".to_owned()),
            tag: None,
        }
    }

    fn report(locations: Vec<Location>) -> Report {
        Report {
            severity: Severity::Warning,
            key: "validation".to_owned(),
            message: "message".to_owned(),
            info: None,
            wiki: None,
            fix: None,
            locations,
        }
    }

    fn uri(file: &str) -> Uri {
        path_to_uri(&Path::new(ROOT).join(file)).unwrap()
    }

    #[test]
    fn range_is_in_utf16_units() {
        let mut loc = location("MOD", "a.txt", Some(3));
        loc.line = Some("\té😀 abc d".to_owned());
        loc.column = Some(5);
        assert_eq!(range(&loc), Range::new(Position::new(2, 5), Position::new(2, 8)));
    }

    #[test]
    fn range_stops_at_end_of_line() {
        let mut loc = location("MOD", "a.txt", Some(100));
        loc.column = Some(7);
        assert_eq!(range(&loc), Range::new(Position::new(2, 6), Position::new(2, 11)));
    }

    #[test]
    fn mod_location_is_preferred() {
        let locations =
            vec![location("Vic3", "vanilla.txt", Some(3)), location("MOD", "mod.txt", Some(3))];
        let files = from_reports(&[report(locations)], true);
        assert_eq!(files.len(), 1);
        let related = files[&uri("mod.txt")][0].related_information.as_ref().unwrap();
        assert_eq!(related.len(), 1);
        assert_eq!(related[0].location.uri, uri("vanilla.txt"));
    }

    #[test]
    fn abbreviated_report_is_split_by_file() {
        let locations = vec![location("MOD", "a.txt", None), location("MOD", "b.txt", None)];
        let files = from_reports(&[report(locations)], true);
        assert_eq!(files.into_keys().collect::<Vec<_>>(), [uri("a.txt"), uri("b.txt")]);
    }
}
