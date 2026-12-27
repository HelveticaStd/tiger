//! `#tiger-no-ideology` annotations.
//!
//! The annotation exempts the law defined on the following line from the check that ideologies
//! list every law of a lawgroup.

use std::sync::{LazyLock, Mutex};

use crate::filecache::{SideEffect, record};
use crate::helpers::TigerHashMap;
use crate::pathtable::PathTableIndex;
use crate::report::{ErrorKey, warn};
use crate::token::{Loc, Token};

const DIRECTIVE: &str = "tiger-no-ideology";

/// The locations of the comments, by the file and line of the law they precede.
type AnnotationMap = TigerHashMap<(PathTableIndex, u32), Loc>;

static ANNOTATIONS: LazyLock<Mutex<AnnotationMap>> =
    LazyLock::new(|| Mutex::new(AnnotationMap::default()));

/// Check if a comment (without the leading `#`) is a `tiger-no-ideology` annotation.
/// The directive can be followed by an explanation.
pub fn is_no_ideology_comment(comment: &Token) -> bool {
    comment.as_str().split_whitespace().next() == Some(DIRECTIVE)
}

/// Attach the annotation at `comment_loc` to the item that starts on the line of `item`.
pub fn register_no_ideology_annotation(item: Loc, comment_loc: Loc) {
    record(|| SideEffect::NoIdeology(item, comment_loc));
    ANNOTATIONS.lock().unwrap().insert((item.idx, item.line), comment_loc);
}

/// Remove the annotation attached to the item at `loc`, and return whether there was one.
pub fn take_no_ideology_annotation(loc: Loc) -> bool {
    ANNOTATIONS.lock().unwrap().remove(&(loc.idx, loc.line)).is_some()
}

/// Report the annotations that were not consumed by a law.
pub fn report_unused_no_ideology_annotations() {
    let map = std::mem::take(&mut *ANNOTATIONS.lock().unwrap());
    for loc in map.into_values() {
        let msg = format!("`{DIRECTIVE}` is not followed by a law definition");
        warn(ErrorKey::WrongUse).msg(msg).loc(loc).push();
    }
}

/// Forget the annotations. Some are registered again when macros are expanded during validation.
pub fn clear_no_ideology_annotations() {
    ANNOTATIONS.lock().unwrap().clear();
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::fileset::FileKind;

    fn is_annotation(s: &str) -> bool {
        let path = PathBuf::from("common/laws/test.txt");
        is_no_ideology_comment(&Token::new(s, Loc::for_file(path.clone(), FileKind::Mod, path)))
    }

    #[test]
    fn test_annotation() {
        assert!(is_annotation("tiger-no-ideology"));
        assert!(is_annotation(" tiger-no-ideology only used by events\r"));
    }

    #[test]
    fn test_other_comments() {
        assert!(!is_annotation(""));
        assert!(!is_annotation("tiger-ignore"));
        assert!(!is_annotation("tiger-no-ideology-check"));
        assert!(!is_annotation("see tiger-no-ideology"));
    }
}
