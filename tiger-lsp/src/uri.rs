//! Conversion between file paths and the URIs used by LSP.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use lsp_types::Uri;
use url::Url;

/// Returns `None` if the path is not absolute.
pub fn path_to_uri(path: &Path) -> Option<Uri> {
    let url = Url::from_file_path(path).ok()?;
    // `Url` leaves some characters as they are that `Uri` doesn't accept.
    let mut encoded = String::with_capacity(url.as_str().len());
    for c in url.as_str().chars() {
        match c {
            '[' => encoded.push_str("%5B"),
            ']' => encoded.push_str("%5D"),
            '^' => encoded.push_str("%5E"),
            '|' => encoded.push_str("%7C"),
            '\\' => encoded.push_str("%5C"),
            _ => encoded.push(c),
        }
    }
    Uri::from_str(&encoded).ok()
}

/// Returns `None` if the URI is not for a file.
pub fn uri_to_path(uri: &Uri) -> Option<PathBuf> {
    let url = Url::parse(uri.as_str()).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    url.to_file_path().ok()
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn special_characters_round_trip() {
        let path = Path::new("/mods/[1.15] KTR + BPM (new)/100% é^|\\#?.txt");
        assert_eq!(uri_to_path(&path_to_uri(path).unwrap()).unwrap(), path);
    }
}
