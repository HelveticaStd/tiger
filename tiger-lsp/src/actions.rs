//! Converts the fixes from tiger to LSP code actions.

use std::collections::HashMap;

use lsp_types::{
    CodeAction, CodeActionKind, Diagnostic, Position, Range, TextEdit, Uri, WorkspaceEdit,
};

use crate::check::{Fix, Guard};
use crate::definition::offset;
use crate::script::{Token, TokenKind, Tokens};
use crate::shift::advance;

const INJECT: &str = "tiger-inject";

/// One way to solve a problem.
#[derive(Debug, PartialEq, Eq)]
struct Solution {
    title: String,
    edits: Vec<TextEdit>,
    /// Is this the only solution? If not, the user has to choose.
    is_only: bool,
}

/// Return the fixes for the diagnostics that touch `range`. `text` is the contents of the file.
pub fn quick_fixes(
    uri: &Uri,
    text: &str,
    diagnostics: Vec<Diagnostic>,
    range: Range,
) -> Vec<CodeAction> {
    let text = text.trim_start_matches('\u{feff}');
    let mut fixes: Vec<(Solution, Vec<Diagnostic>)> = Vec::new();
    for diagnostic in diagnostics {
        if diagnostic.range.start > range.end || diagnostic.range.end < range.start {
            continue;
        }
        let fix = diagnostic.data.clone().and_then(|data| serde_json::from_value(data).ok());
        let Some(fix) = fix else { continue };
        for solution in solutions(text, diagnostic.range.start, &fix) {
            // The problems in one modifier block have the same fix.
            if let Some((_, solved)) = fixes.iter_mut().find(|(other, _)| *other == solution) {
                solved.push(diagnostic.clone());
            } else {
                fixes.push((solution, vec![diagnostic.clone()]));
            }
        }
    }
    fixes
        .into_iter()
        .map(|(Solution { title, edits, is_only }, solved)| CodeAction {
            title,
            kind: Some(CodeActionKind::QUICKFIX),
            diagnostics: Some(solved),
            edit: Some(WorkspaceEdit::new(HashMap::from([(uri.clone(), edits)]))),
            is_preferred: Some(is_only),
            ..CodeAction::default()
        })
        .collect()
}

/// Return the ways to apply `fix` to the problem at `position`.
fn solutions(text: &str, position: Position, fix: &Fix) -> Vec<Solution> {
    let only = |title: String, edits: Option<Vec<TextEdit>>| {
        edits.map(|edits| Solution { title, edits, is_only: true }).into_iter().collect()
    };
    match fix {
        Fix::AnnotateInject(totals) => {
            let title = format!("Add the current totals to a `#{INJECT}` annotation");
            only(title, annotate_inject(text, position, totals).map(|edit| vec![edit]))
        }
        Fix::Replace { old, new } => {
            let Some(range) = find_word(text, position, old) else { return Vec::new() };
            let alone = new.len() == 1;
            let solution = |new: &String| Solution {
                title: format!("Replace with `{new}`"),
                edits: vec![TextEdit::new(range, new.clone())],
                is_only: alone,
            };
            new.iter().map(solution).collect()
        }
        Fix::UseQuestionMark { link } => {
            let edit = use_question_mark(text, position, link);
            only("Use `?=` instead of `=`".to_owned(), edit.map(|edit| vec![edit]))
        }
        Fix::Guard(guard) => guard_solutions(text, position, guard).unwrap_or_default(),
        Fix::UseLocalVariable { name, places } => {
            let title = format!("Change `{name}` to a local variable");
            only(title, use_local_variable(text, name, *places))
        }
    }
}

/// Return the range of `word`, if that is the text at `position`. It can be the last part of a longer
/// name, because iterators are reported without their `any_`.
fn find_word(text: &str, position: Position, word: &str) -> Option<Range> {
    let after = text[offset(text, position)..].strip_prefix(word)?;
    if after.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
        return None;
    }
    Some(Range::new(position, advance(position, word)))
}

/// Return the tokens of the script without the comments.
fn code(text: &str) -> Vec<Token<'_>> {
    Tokens::new(text).filter(|token| token.kind != TokenKind::Comment).collect()
}

/// Return the index of the word in `tokens` that contains `offset`.
fn word_at(tokens: &[Token], offset: usize) -> Option<usize> {
    let contains =
        |token: &Token| (token.offset..token.offset + token.text.len()).contains(&offset);
    tokens.iter().position(|token| token.kind == TokenKind::Word && contains(token))
}

/// Change the `=` after the scope chain that has `link` at `position`.
fn use_question_mark(text: &str, position: Position, link: &str) -> Option<TextEdit> {
    find_word(text, position, link)?;
    let tokens = code(text);
    let word = word_at(&tokens, offset(text, position))?;
    let operator = tokens.get(word + 1).filter(|token| token.text == "=")?;
    if tokens.get(word + 2)?.kind == TokenKind::Operator {
        return None;
    }
    Some(insertion(text, operator.offset, "?".to_owned()))
}

/// A key with its value.
#[derive(Debug)]
struct Statement<'a> {
    start: usize,
    end: usize,
    /// The key of the block that contains it
    parent: Option<&'a str>,
}

/// Return the innermost statement with the key `key` around the word at index `word`.
fn enclosing_statement<'a>(tokens: &[Token<'a>], word: usize, key: &str) -> Option<Statement<'a>> {
    // The indices of the keys of the blocks around the current token
    let mut blocks: Vec<Option<usize>> = Vec::new();
    let mut latest_key = None;
    let mut after_operator = false;
    for (i, token) in tokens.iter().enumerate().take(word + 1) {
        match token.kind {
            TokenKind::Word if !after_operator => latest_key = Some(i),
            TokenKind::Open => blocks.push(latest_key.take()),
            TokenKind::Close => {
                blocks.pop();
                latest_key = None;
            }
            _ => (),
        }
        after_operator = token.kind == TokenKind::Operator;
    }
    blocks.push(latest_key);
    let depth = blocks.iter().rposition(|k| k.is_some_and(|k| tokens[k].text == key))?;
    let start = blocks[depth]?;
    let parent = depth.checked_sub(1).and_then(|outer| blocks[outer]).map(|k| tokens[k].text);

    let is_operator = |token: &&Token| token.kind == TokenKind::Operator;
    let operators = tokens[start + 1..].iter().take_while(is_operator).count();
    if operators == 0 {
        return None;
    }
    let mut open = 0;
    for token in &tokens[start + 1 + operators..] {
        match token.kind {
            TokenKind::Open => open += 1,
            TokenKind::Close if open == 0 => return None,
            TokenKind::Close => open -= 1,
            _ => (),
        }
        if open == 0 {
            let quote = usize::from(token.kind == TokenKind::Quoted);
            let end = token.offset + token.text.len() + quote;
            return Some(Statement { start: tokens[start].offset, end, parent });
        }
    }
    None
}

/// Return the ways to make sure that the effect or trigger around `position` is only reached if the
/// condition of `guard` is true. Return `None` if the text was changed.
fn guard_solutions(text: &str, position: Position, guard: &Guard) -> Option<Vec<Solution>> {
    let Guard { key, word, condition, is_trigger, default } = guard;
    let tokens = code(text);
    let index = word_at(&tokens, offset(text, position))?;
    if tokens[index].text != word {
        return None;
    }
    let statement = enclosing_statement(&tokens, index, key)?;
    let mut solutions = vec![Solution {
        title: format!("Check `{condition}` first"),
        edits: vec![add_guard(text, &statement, condition, *is_trigger)?],
        is_only: default.is_none(),
    }];
    if let Some(default) = default {
        let before = text[..statement.start].rsplit('\n').next()?;
        let is_inline = !before.trim().is_empty();
        let newline = if is_inline { " ".to_owned() } else { format!("\n{before}") };
        let step = match before.chars().next() {
            _ if is_inline => "",
            Some(' ') => "    ",
            _ => "\t",
        };
        let check = format!("limit = {{ NOT = {{ {condition} }} }}");
        let new_text =
            format!("if = {{{newline}{step}{check}{newline}{step}{default}{newline}}}{newline}");
        solutions.push(Solution {
            title: format!("Use `{default}` first if it's not set"),
            edits: vec![insertion(text, statement.start, new_text)],
            is_only: false,
        });
    }
    Some(solutions)
}

/// Make sure that `statement` is only reached if `condition` is true.
fn add_guard(
    text: &str,
    statement: &Statement,
    condition: &str,
    is_trigger: bool,
) -> Option<TextEdit> {
    let Statement { start, end, parent } = *statement;
    let statement = &text[start..end];
    let before = text[..start].rsplit('\n').next()?;
    // Keep it on one line if there is something else before it
    let is_inline = !before.trim().is_empty();
    let newline = if is_inline { " ".to_owned() } else { format!("\n{before}") };

    // All the triggers in these blocks have to be true, and they are evaluated in order.
    let is_conjunction =
        parent.is_some_and(|parent| ["limit", "and"].contains(&&*parent.to_ascii_lowercase()));
    if is_trigger && is_conjunction {
        return Some(insertion(text, start, format!("{condition}{newline}")));
    }

    let (block, check) = if is_trigger {
        ("AND", condition.to_owned())
    } else {
        ("if", format!("limit = {{ {condition} }}"))
    };
    let new_text = if is_inline {
        format!("{block} = {{ {check} {statement} }}")
    } else {
        let step = if before.starts_with(' ') { "    " } else { "\t" };
        let mut lines = vec![format!("{block} = {{"), format!("{before}{step}{check}")];
        for (i, line) in statement.split('\n').enumerate() {
            lines.push(match i {
                0 => format!("{before}{step}{line}"),
                _ if line.trim().is_empty() => line.to_owned(),
                _ => format!("{step}{line}"),
            });
        }
        lines.push(format!("{before}}}"));
        lines.join("\n")
    };
    let start = advance(Position::default(), &text[..start]);
    Some(TextEdit::new(Range::new(start, advance(start, statement)), new_text))
}

/// Change the global variable `name` to a local one. Return `None` if that would not change exactly
/// `places` uses of it, because then some of them are not understood here.
fn use_local_variable(text: &str, name: &str, places: usize) -> Option<Vec<TextEdit>> {
    const GLOBAL: &str = "global";
    const DURATIONS: &[&str] = &["days", "weeks", "months", "years"];
    let tokens = code(text);
    let is_named = |i: usize| tokens.get(i).is_some_and(|token| token.text == name);
    let is_equals = |i: usize| tokens.get(i).is_some_and(|token| token.text == "=");
    let mut found = Vec::new();
    for (i, token) in tokens.iter().enumerate().filter(|(_, t)| t.kind == TokenKind::Word) {
        for link in token.text.split('.') {
            match link.split_once(':') {
                Some(("global_var", other)) if other == name => {
                    found.push(
                        token.offset + (link.as_ptr() as usize - token.text.as_ptr() as usize),
                    );
                }
                // There already is a local variable with that name
                Some(("local_var", other)) if other == name => return None,
                _ => (),
            }
        }
        let Some(verb) = token.text.strip_suffix("_global_variable") else { continue };
        if !is_equals(i + 1) {
            continue;
        }
        let is_use = if tokens.get(i + 2)?.kind == TokenKind::Open {
            let mut depth = 0;
            let mut fields = Vec::new();
            for (j, token) in tokens.iter().enumerate().skip(i + 2) {
                match token.kind {
                    TokenKind::Open => depth += 1,
                    TokenKind::Close => depth -= 1,
                    TokenKind::Word if depth == 1 && is_equals(j + 1) => fields.push(j),
                    _ => (),
                }
                if depth == 0 {
                    break;
                }
            }
            let is_use = fields.iter().any(|&j| tokens[j].text == "name" && is_named(j + 2));
            // It expires by itself
            if is_use && fields.iter().any(|&j| DURATIONS.contains(&tokens[j].text)) {
                return None;
            }
            is_use
        } else {
            is_named(i + 2)
        };
        if is_use {
            found.push(token.offset + verb.len() + 1);
        }
    }
    let edit = |start: usize| {
        let start = advance(Position::default(), &text[..start]);
        TextEdit::new(Range::new(start, advance(start, GLOBAL)), "local".to_owned())
    };
    (found.len() == places).then(|| found.into_iter().map(edit).collect())
}

/// Annotate the modifier block that contains the modifier at `position`. Return `None` if the text
/// there is not one of the modifiers in `totals`.
fn annotate_inject(
    text: &str,
    position: Position,
    totals: &[(String, String)],
) -> Option<TextEdit> {
    let modifier = offset(text, position);
    let (key, annotation) = enclosing_block(text, modifier)?;
    let name = Tokens::new(&text[modifier..]).next()?.text;
    if !totals.iter().any(|(other, _)| other == name) {
        return None;
    }

    let listed: Vec<&str> = annotation
        .iter()
        .flat_map(|(_, values)| values.split(','))
        .filter_map(|value| Some(value.split_once('=')?.0.trim()))
        .collect();
    let missing: Vec<String> = totals
        .iter()
        .filter(|(name, _)| !listed.contains(&name.as_str()))
        .map(|(name, total)| format!("{name} = {total}"))
        .collect();
    if missing.is_empty() {
        return None;
    }
    let missing = missing.join(", ");

    if let Some((start, values)) = annotation {
        let values = values.trim_end();
        let separator = if values.is_empty() { "" } else { ", " };
        return Some(insertion(text, start + values.len(), format!("{separator}{missing}")));
    }
    let before = text[..key].rsplit('\n').next()?;
    let code = before.trim_start();
    let indent = &before[..before.len() - code.len()];
    // The annotation has to be on the line before the key, so split the line if necessary.
    let newline = if code.is_empty() { String::new() } else { format!("\n{indent}") };
    Some(insertion(text, key, format!("{newline}#{INJECT}({missing})\n{indent}")))
}

fn insertion(text: &str, offset: usize, new_text: String) -> TextEdit {
    let position = advance(Position::default(), &text[..offset]);
    TextEdit::new(Range::new(position, position), new_text)
}

/// An annotation's text between the parentheses, and the offset of that.
type Annotation<'a> = (usize, &'a str);

/// Return the offset of the key of the innermost block around `offset`, and the block's annotation.
fn enclosing_block(text: &str, offset: usize) -> Option<(usize, Option<Annotation<'_>>)> {
    let mut blocks = Vec::new();
    let mut key = None;
    let mut after_operator = false;
    // The latest annotation that no code has followed yet
    let mut pending = None;
    // The latest annotation that was followed by code, and the offset of that code
    let mut applied: Option<(usize, Annotation)> = None;
    for token in Tokens::new(text).take_while(|token| token.offset < offset) {
        if token.kind == TokenKind::Comment {
            pending = annotation(&token).or(pending);
            continue;
        }
        if let Some(annotation) = pending.take() {
            applied = Some((token.offset, annotation));
        }
        match token.kind {
            TokenKind::Word if !after_operator => {
                // An annotation is for the whole line that follows it.
                let annotation = applied
                    .filter(|&(start, _)| !text[start..token.offset].contains('\n'))
                    .map(|(_, annotation)| annotation);
                key = Some((token.offset, annotation));
            }
            TokenKind::Open => blocks.push(key.take()),
            TokenKind::Close => {
                blocks.pop();
                key = None;
            }
            _ => (),
        }
        after_operator = token.kind == TokenKind::Operator;
    }
    blocks.pop()?
}

fn annotation<'a>(comment: &Token<'a>) -> Option<Annotation<'a>> {
    let (directive, rest) = comment.text.split_once('(')?;
    let (values, _) = rest.split_once(')')?;
    let is_inject = directive.strip_prefix('#')?.trim() == INJECT;
    is_inject.then_some((comment.offset + directive.len() + 1, values))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Apply the fix for the last occurrence of `foo`.
    fn fixed(text: &str) -> Option<String> {
        let position = advance(Position::default(), &text[..text.rfind("foo").unwrap()]);
        let totals = [("foo", "3"), ("bar", "-0.5")];
        let totals = totals.map(|(name, total)| (name.to_owned(), total.to_owned()));
        let edit = annotate_inject(text, position, &totals)?;
        let at = offset(text, edit.range.start);
        Some(format!("{}{}{}", &text[..at], edit.new_text, &text[at..]))
    }

    #[test]
    fn annotation_is_inserted_before_the_block() {
        assert_eq!(
            fixed("a = { b = c }\nINJECT:x = {\n\tfoo = 1\n}\n").unwrap(),
            "a = { b = c }\n#tiger-inject(foo = 3, bar = -0.5)\nINJECT:x = {\n\tfoo = 1\n}\n"
        );
        assert_eq!(
            fixed("INJECT:x = {\n\ticon = \"é\"\n\tmodifier = {\n\t\tfoo = 1\n").unwrap(),
            "INJECT:x = {\n\ticon = \"é\"\n\t#tiger-inject(foo = 3, bar = -0.5)\n\tmodifier = {\n\t\tfoo = 1\n"
        );
    }

    #[test]
    fn line_is_split_before_the_block() {
        assert_eq!(
            fixed("INJECT:x = { modifier = { foo = 1 } }").unwrap(),
            "INJECT:x = { \n#tiger-inject(foo = 3, bar = -0.5)\nmodifier = { foo = 1 } }"
        );
    }

    #[test]
    fn existing_annotation_is_extended() {
        assert_eq!(
            fixed("# tiger-inject(bar = 1 ) note\n# other\nINJECT:x = {\n\tfoo = 1\n}").unwrap(),
            "# tiger-inject(bar = 1, foo = 3 ) note\n# other\nINJECT:x = {\n\tfoo = 1\n}"
        );
        // This one is for another block
        assert_eq!(
            fixed("#tiger-inject(z = 1)\nINJECT:x = {\n\tfoo = 1\n}\nINJECT:y = {\n\tfoo = 1\n}")
                .unwrap(),
            "#tiger-inject(z = 1)\nINJECT:x = {\n\tfoo = 1\n}\n#tiger-inject(foo = 3, bar = -0.5)\nINJECT:y = {\n\tfoo = 1\n}"
        );
    }

    #[test]
    fn no_fix_for_changed_text() {
        assert_eq!(fixed("INJECT:x = {\n\tfood = 1\n}"), None);
        assert_eq!(fixed("#tiger-inject(foo = 3, bar = 1)\nINJECT:x = {\n\tfoo = 1\n}"), None);
    }

    #[test]
    fn word_is_replaced() {
        let text = "a = {\n\tany_heir = { is_heir = yes }\n}";
        let fix = |new: &[&str]| Fix::Replace {
            old: "is_heir".to_owned(),
            new: new.iter().map(|&new| new.to_owned()).collect(),
        };
        let at = Position::new(1, 14);
        let found = solutions(text, at, &fix(&["is_heir_of_own_country"]));
        let range = Range::new(at, Position::new(1, 21));
        let edit = TextEdit::new(range, "is_heir_of_own_country".to_owned());
        let title = "Replace with `is_heir_of_own_country`".to_owned();
        assert_eq!(found, [Solution { title, edits: vec![edit], is_only: true }]);

        let found = solutions(text, at, &fix(&["x", "y"]));
        assert!(found.len() == 2 && found.iter().all(|solution| !solution.is_only));
        // The text was changed
        assert_eq!(solutions(&text.replace("is_heir", "is_heir_x"), at, &fix(&["x"])), []);
        assert_eq!(solutions(text, Position::new(1, 13), &fix(&["x"])), []);
    }

    /// Apply the last solution of `fix` for the problem at the first occurrence of `at`.
    fn solved(text: &str, at: &str, fix: &Fix) -> Option<String> {
        let position = advance(Position::default(), &text[..text.find(at).unwrap()]);
        let mut edits = solutions(text, position, fix).pop()?.edits;
        edits.sort_by_key(|edit| edit.range.start);
        let mut result = text.to_owned();
        for edit in edits.iter().rev() {
            let range = offset(text, edit.range.start)..offset(text, edit.range.end);
            result.replace_range(range, &edit.new_text);
        }
        Some(result)
    }

    #[test]
    fn question_mark_is_added() {
        let fix = Fix::UseQuestionMark { link: "c:GER".to_owned() };
        let solved = |text| solved(text, "c:GER", &fix);
        assert_eq!(solved("c:GER = { a = b }").unwrap(), "c:GER ?= { a = b }");
        assert_eq!(solved("prev.c:GER.ruler=x").unwrap(), "prev.c:GER.ruler?=x");
        assert_eq!(solved("c:GER ?= x"), None);
        assert_eq!(solved("c:GER == x"), None);
        assert_eq!(solved("c:GER > x"), None);
        assert_eq!(solved("c:GERM = x"), None);
        // This is a `switch`
        assert_eq!(solved("trigger = c:GER x = { }"), None);
    }

    fn guard(key: &str, word: &str, is_trigger: bool) -> Fix {
        let [key, word] = [key, word].map(str::to_owned);
        let condition = "exists = X".to_owned();
        Fix::Guard(Guard { key, word, condition, is_trigger, default: None })
    }

    #[test]
    fn effect_is_guarded() {
        let fix = guard("foo", "c:GER", false);
        assert_eq!(
            solved("a = {\n\tfoo = {\n\t\tb = c:GER # x\n\n\t}\n\tc = d\n}", "c:GER", &fix)
                .unwrap(),
            "a = {\n\tif = {\n\t\tlimit = { exists = X }\n\t\tfoo = {\n\t\t\tb = c:GER # x\n\n\t\t}\n\t}\n\tc = d\n}"
        );
        assert_eq!(
            solved("a = { foo = c:GER c = d }", "c:GER", &fix).unwrap(),
            "a = { if = { limit = { exists = X } foo = c:GER } c = d }"
        );
        // The text was changed
        assert_eq!(solved("a = { foo = c:GER.ruler }", "c:GER", &fix), None);
        assert_eq!(solved("a = { food = c:GER }", "c:GER", &fix), None);
        assert_eq!(solved("a = { foo = { b = c:GER ", "c:GER", &fix), None);
    }

    #[test]
    fn trigger_is_guarded() {
        let fix = guard("var:x", "var:x", true);
        assert_eq!(
            solved("NOT = { var:x > 5 }", "var:x", &fix).unwrap(),
            "NOT = { AND = { exists = X var:x > 5 } }"
        );
        assert_eq!(
            solved("limit = { var:x > \"a b\" }", "var:x", &fix).unwrap(),
            "limit = { exists = X var:x > \"a b\" }"
        );
        assert_eq!(
            solved("limit = {\n    var:x > 5\n}", "var:x", &fix).unwrap(),
            "limit = {\n    exists = X\n    var:x > 5\n}"
        );
        assert_eq!(
            solved("OR = {\n    var:x > 5\n}", "var:x", &fix).unwrap(),
            "OR = {\n    AND = {\n        exists = X\n        var:x > 5\n    }\n}"
        );
    }

    #[test]
    fn default_is_set_first() {
        let Fix::Guard(guard) = guard("foo", "x", false) else { unreachable!() };
        let fix = Fix::Guard(Guard { default: Some("bar = x".to_owned()), ..guard });
        let text = "a = {\n\tfoo = { name = x }\n}";
        let found = solutions(text, Position::new(1, 16), &fix);
        assert!(found.len() == 2 && found.iter().all(|solution| !solution.is_only));
        // `solved` applies the last one
        assert_eq!(
            solved(text, "x", &fix).unwrap(),
            "a = {\n\tif = {\n\t\tlimit = { NOT = { exists = X } }\n\t\tbar = x\n\t}\n\tfoo = { name = x }\n}"
        );
        assert_eq!(
            solved("a = { foo = { name = x } }", "x", &fix).unwrap(),
            "a = { if = { limit = { NOT = { exists = X } } bar = x } foo = { name = x } }"
        );
    }
    #[test]
    fn global_variable_becomes_local() {
        let fix = |places| Fix::UseLocalVariable { name: "x".to_owned(), places };
        let text = "set_global_variable = { name = x value = { add = 1 } } \
                    set_global_variable = { name = y value = global_var:x } \
                    a = global_var:x.b c = global_var:xy remove_global_variable = x";
        assert_eq!(
            solved(text, "x", &fix(4)).unwrap(),
            "set_local_variable = { name = x value = { add = 1 } } \
             set_global_variable = { name = y value = local_var:x } \
             a = local_var:x.b c = global_var:xy remove_local_variable = x"
        );
        // There is another use somewhere
        assert_eq!(solved(text, "x", &fix(5)), None);
        let text = "set_global_variable = { name = x days = 5 }";
        assert_eq!(solved(text, "x", &fix(1)), None);
    }
}
