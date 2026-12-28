//! Collects the scope types of script blocks, so that an editor can show them.

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::Serialize;

use crate::fileset::FileKind;
use crate::helpers::TigerHashMap;
use crate::pathtable::{PathTable, PathTableIndex};
use crate::scopes::Scopes;
use crate::token::Loc;

/// Don't show the scope types if there are more than this.
const MAX_SCOPE_TYPES: u32 = 3;

/// Return `None` if the scope types say too little to be useful.
pub(crate) fn describe_scopes(scopes: Scopes) -> Option<String> {
    let is_useful = !scopes.is_empty() && scopes.bits().count_ones() <= MAX_SCOPE_TYPES;
    is_useful.then(|| scopes.to_string())
}

/// The scope types of `this` in one block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScopeHint {
    /// The location of the block's opening brace. Both start at 1, and the column counts characters.
    pub line: u32,
    pub column: u32,
    pub scopes: String,
}

/// The scope types by file, line and column.
type HintMap = TigerHashMap<(PathTableIndex, u32, u32), Scopes>;

/// It is `None` if the scope types are not needed.
#[derive(Debug, Default)]
pub(crate) struct ScopeHints(Option<Mutex<HintMap>>);

impl ScopeHints {
    pub fn enable(&mut self) {
        self.0 = Some(Mutex::default());
    }

    /// Is the block at `loc` one to collect the scope types of?
    pub fn wants(&self, loc: Loc) -> bool {
        self.0.is_some() && loc.kind == FileKind::Mod
    }

    /// Blocks can be validated more than once, for example for each call of a scripted effect.
    /// The result has the scope types from all of those.
    pub fn add(&self, loc: Loc, scopes: Scopes) {
        if let Some(hints) = &self.0 {
            let mut hints = hints.lock().unwrap();
            *hints.entry((loc.idx, loc.line, loc.column)).or_insert(Scopes::empty()) |= scopes;
        }
    }

    pub fn clear(&self) {
        if let Some(hints) = &self.0 {
            hints.lock().unwrap().clear();
        }
    }

    /// Return the hints in order, by the full path of the file.
    pub fn by_file(&self) -> BTreeMap<String, Vec<ScopeHint>> {
        let mut files: BTreeMap<PathTableIndex, Vec<ScopeHint>> = BTreeMap::new();
        if let Some(hints) = &self.0 {
            for (&(idx, line, column), &scopes) in hints.lock().unwrap().iter() {
                if let Some(scopes) = describe_scopes(scopes) {
                    let hint = ScopeHint { line, column, scopes };
                    files.entry(idx).or_default().push(hint);
                }
            }
        }
        files
            .into_iter()
            .map(|(idx, mut hints)| {
                hints.sort_unstable_by_key(|hint| (hint.line, hint.column));
                (PathTable::lookup_fullpath(idx).to_string_lossy().into_owned(), hints)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn types_are_combined_and_unknown_ones_left_out() {
        let mut hints = ScopeHints::default();
        hints.enable();
        let mut loc = Loc::for_file(Path::new("hints"), FileKind::Mod, Path::new("hints"));
        loc.line = 2;
        hints.add(loc, Scopes::all());
        loc.line = 1;
        hints.add(loc, Scopes::Country);
        hints.add(loc, Scopes::State);
        let files = hints.by_file();
        let scopes = "country or state".to_owned();
        assert_eq!(files["hints"], [ScopeHint { line: 1, column: 0, scopes }]);
    }
}
