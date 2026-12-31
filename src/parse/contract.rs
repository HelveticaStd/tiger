//! `#tiger-requires(target, ...)` and `#tiger-ensures(target, ...)` annotations.
//!
//! They state what must exist when the script on the following line is run, and what exists after it.
//! See [`Contract`](crate::contract::Contract) for how they are checked.

use std::sync::{LazyLock, Mutex};

use crate::filecache::{SideEffect, record};
use crate::helpers::TigerHashMap;
use crate::pathtable::PathTableIndex;
use crate::report::{ErrorKey, err, warn};
use crate::token::{Loc, Token};

const REQUIRES: &str = "tiger-requires";
const ENSURES: &str = "tiger-ensures";

#[derive(Debug, Clone)]
pub struct ContractAnnotation {
    /// The location of the comment.
    loc: Loc,
    is_ensures: bool,
    /// Scope chains such as `scope:target` or `var:claimant`
    targets: Vec<Token>,
}

/// Annotations by the file and line of the item they precede.
type AnnotationMap = TigerHashMap<(PathTableIndex, u32), Vec<ContractAnnotation>>;

static ANNOTATIONS: LazyLock<Mutex<AnnotationMap>> =
    LazyLock::new(|| Mutex::new(AnnotationMap::default()));

/// Parse a comment (without the leading `#`) as a `tiger-requires` or `tiger-ensures` annotation.
/// Returns `None` if it is not one. Malformed annotations are reported.
pub fn parse_contract_comment(comment: &Token) -> Option<ContractAnnotation> {
    // Shortcut for performance
    if !comment.as_str().trim_start().starts_with("tiger-") {
        return None;
    }
    let trimmed = comment.trim();
    let (directive, rest) = if let Some(rest) = trimmed.strip_prefix(REQUIRES) {
        (REQUIRES, rest.trim())
    } else {
        (ENSURES, trimmed.strip_prefix(ENSURES)?.trim())
    };
    let Some(rest) = rest.strip_prefix("(") else {
        let msg = format!("expected `(` after `{directive}`");
        err(ErrorKey::ParseError).msg(msg).loc(comment).push();
        return None;
    };
    let Some((inside, _)) = rest.split_once(')') else {
        err(ErrorKey::ParseError).msg("missing `)`").loc(comment).push();
        return None;
    };
    let mut targets = Vec::new();
    for target in inside.split(',') {
        let target = target.trim();
        let is_word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | ':' | '.');
        if target.as_str().is_empty() || !target.as_str().chars().all(is_word) {
            let msg = "expected a target such as `scope:name` or `var:name`";
            err(ErrorKey::ParseError).msg(msg).loc(comment).push();
        } else {
            targets.push(target);
        }
    }
    let is_ensures = directive == ENSURES;
    (!targets.is_empty()).then_some(ContractAnnotation { loc: comment.loc, is_ensures, targets })
}

/// Attach an annotation to the item that starts on the line of `item`.
pub fn register_contract_annotation(item: Loc, annotation: ContractAnnotation) {
    record(|| SideEffect::Contract(item, annotation.clone()));
    let mut map = ANNOTATIONS.lock().unwrap();
    let entry = map.entry((item.idx, item.line)).or_default();
    // Files with macros are lexed again when the macros are expanded.
    if !entry.iter().any(|a| a.loc == annotation.loc) {
        entry.push(annotation);
    }
}

/// Remove the annotations attached to the item at `loc`, and return what it requires and ensures.
pub fn take_contract_annotations(loc: Loc) -> (Vec<Token>, Vec<Token>) {
    let annotations = ANNOTATIONS.lock().unwrap().remove(&(loc.idx, loc.line)).unwrap_or_default();
    let (ensures, requires): (Vec<_>, Vec<_>) = annotations.into_iter().partition(|a| a.is_ensures);
    let targets =
        |list: Vec<ContractAnnotation>| list.into_iter().flat_map(|a| a.targets).collect();
    (targets(requires), targets(ensures))
}

/// Report the annotations that were not consumed by an item.
pub fn report_unused_contract_annotations() {
    let map = std::mem::take(&mut *ANNOTATIONS.lock().unwrap());
    for annotation in map.into_values().flatten() {
        let directive = if annotation.is_ensures { ENSURES } else { REQUIRES };
        let msg = format!("`{directive}` is not followed by script that it can apply to");
        let info = "it can be used before a scripted effect, scripted trigger, script value, event, scripted gui or on_action";
        warn(ErrorKey::WrongUse).msg(msg).info(info).loc(annotation.loc).push();
    }
}

/// Forget the annotations. Some are registered again when macros are expanded during validation.
pub fn clear_contract_annotations() {
    ANNOTATIONS.lock().unwrap().clear();
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::fileset::FileKind;

    fn parsed(s: &str) -> Option<(bool, Vec<String>)> {
        let path = Path::new("common/scripted_effects/test.txt");
        let a = parse_contract_comment(&Token::new(s, Loc::for_file(path, FileKind::Mod, path)))?;
        Some((a.is_ensures, a.targets.iter().map(ToString::to_string).collect()))
    }

    #[test]
    fn test_targets() {
        let expected = vec!["scope:a".to_owned(), "scope:b.var:c".to_owned()];
        assert_eq!(parsed(" tiger-requires(scope:a, scope:b.var:c) note"), Some((false, expected)));
        assert_eq!(parsed("tiger-ensures(var:x)"), Some((true, vec!["var:x".to_owned()])));
    }

    #[test]
    fn test_other_comments() {
        assert_eq!(parsed("tiger-ignore"), None);
        assert_eq!(parsed("requires(scope:a)"), None);
    }

    #[test]
    fn test_invalid_target() {
        assert_eq!(parsed("tiger-requires($X$)"), None);
        assert_eq!(parsed("tiger-requires(scope:a"), None);
    }
}
