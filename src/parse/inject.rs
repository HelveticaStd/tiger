//! `#tiger-inject(modifier = total, ...)` annotations.
//!
//! Injecting into a modifier block sums the values of duplicate modifiers. The annotation states
//! the expected totals after injection, so that changes to the game's own values get noticed.

use std::sync::{LazyLock, Mutex};

use crate::filecache::{SideEffect, record};
use crate::helpers::TigerHashMap;
use crate::pathtable::PathTableIndex;
use crate::report::{ErrorKey, err, warn};
use crate::token::{Loc, Token};

const DIRECTIVE: &str = "tiger-inject";

#[derive(Debug, Clone)]
pub struct InjectAnnotation {
    /// The location of the comment.
    pub loc: Loc,
    /// The expected totals, as `(modifier, value)` pairs.
    pub values: Vec<(Token, Token)>,
}

/// Annotations by the file and line of the item or modifier block they precede.
type AnnotationMap = TigerHashMap<(PathTableIndex, u32), Vec<InjectAnnotation>>;

static ANNOTATIONS: LazyLock<Mutex<AnnotationMap>> =
    LazyLock::new(|| Mutex::new(AnnotationMap::default()));

/// Parse a comment (without the leading `#`) as a `tiger-inject` annotation.
/// Returns `None` if it is not one. Malformed annotations are reported.
pub fn parse_inject_comment(comment: &Token) -> Option<InjectAnnotation> {
    // Shortcut for performance
    if !comment.as_str().trim_start().starts_with(DIRECTIVE) {
        return None;
    }
    let rest = comment.trim().strip_prefix(DIRECTIVE)?.trim();
    let Some(rest) = rest.strip_prefix("(") else {
        let msg = format!("expected `(` after `{DIRECTIVE}`");
        err(ErrorKey::ParseError).msg(msg).loc(&rest).push();
        return None;
    };
    let Some((inside, _)) = rest.split_once(')') else {
        err(ErrorKey::ParseError).msg("missing `)`").loc(&rest).push();
        return None;
    };
    let mut values = Vec::new();
    for part in inside.split(',') {
        let part = part.trim();
        let Some((name, value)) = part.split_once('=') else {
            let msg = "expected `modifier = total`";
            err(ErrorKey::ParseError).msg(msg).loc(&part).push();
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        if name.as_str().is_empty() {
            err(ErrorKey::ParseError).msg("expected a modifier name").loc(&name).push();
        } else if value.get_fixed_number().is_none() {
            let msg = "expected a number with at most 5 decimals";
            err(ErrorKey::ParseError).msg(msg).loc(&value).push();
        } else {
            values.push((name, value));
        }
    }
    if values.is_empty() {
        return None;
    }
    Some(InjectAnnotation { loc: comment.loc, values })
}

/// Attach an annotation to the item that starts on the line of `item`.
pub fn register_inject_annotation(item: Loc, annotation: InjectAnnotation) {
    record(|| SideEffect::Inject(item, annotation.clone()));
    let mut map = ANNOTATIONS.lock().unwrap();
    let entry = map.entry((item.idx, item.line)).or_default();
    // Files with macros are lexed again when the macros are expanded.
    if !entry.iter().any(|a| a.loc == annotation.loc) {
        entry.push(annotation);
    }
}

/// Remove and return the annotations attached to the item or modifier block at `loc`, merged
/// into one.
pub fn take_inject_annotation(loc: Loc) -> Option<InjectAnnotation> {
    let mut annotations = ANNOTATIONS.lock().unwrap().remove(&(loc.idx, loc.line))?;
    let mut merged = annotations.remove(0);
    for mut a in annotations {
        merged.values.append(&mut a.values);
    }
    Some(merged)
}

/// Report the annotations that were not consumed by an injection.
pub fn report_unused_inject_annotations() {
    let map = std::mem::take(&mut *ANNOTATIONS.lock().unwrap());
    for annotation in map.into_values().flatten() {
        let msg = format!("`{DIRECTIVE}` is not followed by an injected modifier block");
        warn(ErrorKey::InjectedValue).msg(msg).loc(annotation.loc).push();
    }
}

/// Forget the annotations. Some are registered again when macros are expanded during validation.
pub fn clear_inject_annotations() {
    ANNOTATIONS.lock().unwrap().clear();
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::fileset::FileKind;

    fn token(s: &str) -> Token {
        let path = PathBuf::from("common/static_modifiers/test.txt");
        Token::new(s, Loc::for_file(path.clone(), FileKind::Mod, path))
    }

    fn pairs(annotation: &InjectAnnotation) -> Vec<(&str, &str)> {
        annotation.values.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
    }

    #[test]
    fn test_values() {
        let a = parse_inject_comment(&token(" tiger-inject(modifier_foo = 3, bar=-0.25) note"));
        assert_eq!(pairs(&a.unwrap()), vec![("modifier_foo", "3"), ("bar", "-0.25")]);
    }

    #[test]
    fn test_other_comments() {
        assert!(parse_inject_comment(&token("tiger-ignore")).is_none());
        assert!(parse_inject_comment(&token("inject things")).is_none());
    }

    #[test]
    fn test_invalid_value() {
        let a = parse_inject_comment(&token("tiger-inject(foo = x, bar = 1)"));
        assert_eq!(pairs(&a.unwrap()), vec![("bar", "1")]);
    }
}
