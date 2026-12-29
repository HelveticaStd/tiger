//! Formats what tiger knows about a name, to show it in the editor.

use lsp_types::{Hover, HoverContents, MarkupContent, MarkupKind};

use crate::check::{Definition, SymbolInfo};

/// The number of definitions to show for each name. Variables can be set in many places.
const MAX_DEFINITIONS: usize = 5;
/// The number of characters to show of a localization text.
const MAX_TEXT: usize = 600;

/// Return `None` if there is nothing to show.
pub fn hover(symbols: &[SymbolInfo], markup: &MarkupKind) -> Option<Hover> {
    if symbols.is_empty() {
        return None;
    }
    let markdown = *markup == MarkupKind::Markdown;
    let parts: Vec<_> = symbols.iter().map(|symbol| describe(symbol, markdown)).collect();
    let value = parts.join(if markdown { "\n\n---\n\n" } else { "\n\n" });
    let contents = HoverContents::Markup(MarkupContent { kind: markup.clone(), value });
    Some(Hover { contents, range: None })
}

fn describe(symbol: &SymbolInfo, markdown: bool) -> String {
    let code = |s: &str| if markdown { format!("`{s}`") } else { s.to_owned() };
    let mut paragraphs = vec![format!("{} {}", symbol.kind, code(&symbol.name))];
    if let Some(signature) = &symbol.signature {
        let block = format!("```text\n{signature}\n```");
        paragraphs.push(if markdown { block } else { signature.clone() });
    }
    if let Some(text) = &symbol.text {
        let mut shown: String = text.chars().take(MAX_TEXT).collect();
        if shown.len() < text.len() {
            shown.push('…');
        }
        let shown = shown.replace("\\n", "\n");
        // The text can have characters that mean something in Markdown
        paragraphs.push(if markdown { format!("```text\n{shown}\n```") } else { shown });
    }
    if let Some(value) = &symbol.value {
        paragraphs.push(format!("Value: {value}"));
    }
    for definition in symbol.definitions.iter().take(MAX_DEFINITIONS) {
        let Definition { local, line, vanilla, .. } = definition;
        let mut place = local.display().to_string();
        if *line > 0 {
            place = format!("{place}:{line}");
        }
        let game = if *vanilla { " (base game)" } else { "" };
        paragraphs.push(format!("Defined in {}{game}", code(&place)));
    }
    if let Some(more @ 1..) = symbol.definitions.len().checked_sub(MAX_DEFINITIONS) {
        paragraphs.push(format!("and in {more} more places"));
    }
    paragraphs.join(if markdown { "\n\n" } else { "\n" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(symbol: SymbolInfo, markup: &MarkupKind) -> String {
        let HoverContents::Markup(contents) = hover(&[symbol], markup).unwrap().contents else {
            panic!("expected markup");
        };
        contents.value
    }

    fn symbol(places: u32) -> SymbolInfo {
        let definition = |line| Definition {
            path: "/mod/common/x.txt".into(),
            local: "common/x.txt".into(),
            vanilla: line == 1,
            line,
            column: 1,
            length: 1,
        };
        SymbolInfo {
            kind: "variable".to_owned(),
            name: "x".to_owned(),
            text: Some("One\\nTwo".to_owned()),
            value: Some("country".to_owned()),
            signature: None,
            definitions: (1..=places).map(definition).collect(),
        }
    }

    #[test]
    fn everything_known_is_shown() {
        let expected =
            "variable x\nOne\nTwo\nValue: country\nDefined in common/x.txt:1 (base game)";
        assert_eq!(text(symbol(1), &MarkupKind::PlainText), expected);
        let markdown = text(symbol(1), &MarkupKind::Markdown);
        assert!(markdown.starts_with("variable `x`\n\n```text\nOne\nTwo\n```\n\n"), "{markdown}");
    }

    #[test]
    fn long_lists_are_cut_off() {
        assert!(text(symbol(7), &MarkupKind::PlainText).ends_with("x.txt:5\nand in 2 more places"));
        assert!(text(symbol(5), &MarkupKind::PlainText).ends_with("x.txt:5"));
    }
}
