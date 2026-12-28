//! Tracks the effects that are defined in the `.shader` and `.fxh` files.

use std::fs::read;
use std::path::PathBuf;

use crate::fileset::{FileEntry, FileHandler};
use crate::helpers::TigerHashSet;
use crate::parse::ParserMemory;
use crate::report::{ErrorKey, err};

/// Widgets add one of these to their `effectname`, depending on the widget type and its state.
const EFFECT_SUFFIXES: &[&str] = &["Up", "Over", "Down", "Disabled", "Default"];

#[derive(Clone, Debug, Default)]
pub struct Shaders {
    effects: TigerHashSet<String>,
}

impl Shaders {
    /// Check if `name` can be used as the `effectname` of a widget.
    pub fn gui_effect_exists(&self, name: &str) -> bool {
        self.effects.contains(name)
            || EFFECT_SUFFIXES
                .iter()
                .any(|suffix| self.effects.contains(&format!("{name}{suffix}")))
    }
}

/// Return the names from the `Effect name { ... }` definitions in a shader file.
fn parse_effects(content: &str) -> Vec<String> {
    content
        .lines()
        .filter_map(|line| {
            let rest = line.trim_start().strip_prefix("Effect")?;
            if !rest.starts_with(char::is_whitespace) {
                return None;
            }
            let name =
                rest.trim_start().split(|c: char| !c.is_alphanumeric() && c != '_').next()?;
            (!name.is_empty()).then(|| name.to_owned())
        })
        .collect()
}

impl FileHandler<Vec<String>> for Shaders {
    fn subpath(&self) -> PathBuf {
        PathBuf::from("gfx/FX")
    }

    fn load_file(&self, entry: &FileEntry, _parser: &ParserMemory) -> Option<Vec<String>> {
        let filename = entry.filename().to_string_lossy();
        // The .fxh files are included by the .shader files, and can define effects too.
        if !filename.ends_with(".shader") && !filename.ends_with(".fxh") {
            return None;
        }
        match read(entry.fullpath()) {
            Ok(content) => Some(parse_effects(&String::from_utf8_lossy(&content))),
            Err(e) => {
                err(ErrorKey::ReadError)
                    .msg("could not read shader file")
                    .info(format!("{e:#}"))
                    .loc(entry)
                    .push();
                None
            }
        }
    }

    fn handle_file(&mut self, _entry: &FileEntry, effects: Vec<String>) {
        self.effects.extend(effects);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effects_are_found_with_their_suffixes() {
        let content =
            "Effect NoHighlightUp\r\n{\n}\n\tEffect Blur{ }\n// Effect Old\nEffects Other\n";
        let shaders = Shaders { effects: parse_effects(content).into_iter().collect() };
        for (name, expected) in [
            ("NoHighlight", true),
            ("Blur", true),
            ("Old", false),
            ("Other", false),
            ("NoHigh", false),
        ] {
            assert_eq!(shaders.gui_effect_exists(name), expected, "{name}");
        }
    }
}
