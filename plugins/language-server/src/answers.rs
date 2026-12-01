//! What a server's answers to assistance requests say, as lines of text and
//! as choices that change text.
//!
//! Servers' answers are shown as they are. Nothing here edits a document;
//! a [`Choice`] only carries the edits to apply if the user picks it.

use std::{collections::HashMap, path::Path};

use lsp_types::{
    CodeAction, CodeActionOrCommand, CompletionItem, CompletionTextEdit, Documentation, Hover,
    HoverContents, MarkedString, ParameterLabel, Range, SignatureHelp, TextEdit, WorkspaceEdit,
};
use retrowork_platform::TextPoint;
use ropey::Rope;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{
    MAX_RESULTS,
    edits::{self, FileEdit, Operation},
    text::{self, Encoding},
};

/// Lines of documentation or signature text shown at most.
const MAX_LINES: usize = 200;

/// Characters shown of one line.
const MAX_LINE_CHARS: usize = 300;

/// Something the user can pick to change text.
#[derive(Clone, Debug)]
pub(crate) struct Choice {
    pub(crate) label: String,
    /// What kind of completion or code action it is.
    pub(crate) detail: String,
    pub(crate) files: Vec<Operation>,
    /// The original completion item when the server can still add edits.
    pub(crate) resolve: Option<Value>,
    /// Whether this action shares its title and kind with another offered action.
    pub(crate) ambiguous: bool,
}

/// The choices of an answer, at most [`MAX_RESULTS`].
pub(crate) struct Choices {
    pub(crate) choices: Vec<Choice>,
    /// How many items the server offered that cannot be applied as text
    /// edits, such as actions that only run a server command.
    pub(crate) hidden: usize,
}

/// Reads `value` as a `T`; `null` means nothing.
fn read<T: DeserializeOwned>(value: Value) -> Result<Option<T>, String> {
    serde_json::from_value(value)
        .map_err(|error| format!("the server sent an invalid answer ({error})"))
}

/// The lines of a hover answer.
pub(crate) fn documentation(value: Value) -> Result<Vec<String>, String> {
    let Some(Hover { contents, .. }) = read(value)? else {
        return Ok(Vec::new());
    };
    let marked = |marked: MarkedString| match marked {
        MarkedString::String(text) => text,
        MarkedString::LanguageString(code) => code.value,
    };
    let texts = match contents {
        HoverContents::Scalar(text) => vec![marked(text)],
        HoverContents::Array(texts) => texts.into_iter().map(marked).collect(),
        HoverContents::Markup(markup) => vec![markup.value],
    };
    Ok(lines(texts.iter().map(String::as_str), ""))
}

/// The lines of a signature help answer: every signature, the active one
/// marked and followed by its active parameter and documentation.
pub(crate) fn signatures(value: Value) -> Result<Vec<String>, String> {
    let Some(help) = read::<SignatureHelp>(value)? else {
        return Ok(Vec::new());
    };
    let active = help.active_signature.unwrap_or(0) as usize;
    let mut shown = Vec::new();
    for (index, signature) in help.signatures.iter().enumerate() {
        let marker = if index == active { "▶ " } else { "  " };
        shown.push(format!("{marker}{}", signature.label));
        if index != active {
            continue;
        }
        let parameter = signature.active_parameter.or(help.active_parameter);
        let label = (signature.parameters.iter().flatten())
            .nth(parameter.unwrap_or(u32::MAX) as usize)
            .map(|parameter| &parameter.label);
        if let Some(ParameterLabel::Simple(label)) = label {
            shown.push(format!("    parameter: {label}"));
        }
        let documentation = match &signature.documentation {
            Some(Documentation::String(text)) => text.as_str(),
            Some(Documentation::MarkupContent(markup)) => markup.value.as_str(),
            None => "",
        };
        shown.extend(lines([documentation], "    "));
    }
    shown.truncate(MAX_LINES);
    Ok(shown)
}

/// Non-empty lines of `texts` without code fences, each indented by
/// `indent`, at most [`MAX_LINES`] of at most [`MAX_LINE_CHARS`] characters.
fn lines<'a>(texts: impl IntoIterator<Item = &'a str>, indent: &str) -> Vec<String> {
    (texts.into_iter().flat_map(str::lines))
        .map(str::trim_end)
        .filter(|line| !line.is_empty() && !line.starts_with("```"))
        .take(MAX_LINES)
        .map(|line| {
            format!(
                "{indent}{}",
                line.chars().take(MAX_LINE_CHARS).collect::<String>()
            )
        })
        .collect()
}

/// The completions of an answer for the cursor at `point` of `text`, sorted
/// as the server asks. An item without its own edit replaces the word
/// before the cursor.
pub(crate) fn completions(
    value: Value,
    path: &Path,
    text: &Rope,
    point: TextPoint,
    encoding: Encoding,
    can_resolve: bool,
) -> Result<Choices, String> {
    let raw = match value {
        Value::Object(mut list) => list
            .remove("items")
            .ok_or("the server sent a completion list without items")?,
        value => value,
    };
    let mut items = read::<Vec<Value>>(raw)?
        .unwrap_or_default()
        .into_iter()
        .map(|raw| {
            let item = CompletionItem::deserialize(&raw)
                .map_err(|error| format!("the server sent an invalid completion ({error})"))?;
            Ok((item, raw))
        })
        .collect::<Result<Vec<_>, String>>()?;
    items.sort_by(|(a, _), (b, _)| {
        a.sort_text
            .as_ref()
            .unwrap_or(&a.label)
            .cmp(b.sort_text.as_ref().unwrap_or(&b.label))
    });
    items.truncate(MAX_RESULTS);
    let choices = items
        .into_iter()
        .map(|(item, raw)| {
            let mut edits = vec![completion_edit(&item, text, point, encoding)];
            let resolve = (can_resolve && item.additional_text_edits.is_none()).then_some(raw);
            edits.extend(item.additional_text_edits.into_iter().flatten());
            let kind = item.kind.map(|kind| format!("{kind:?}"));
            Choice {
                label: item.label,
                ambiguous: false,
                detail: [kind, item.detail]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" "),
                files: vec![Operation::Edit(FileEdit {
                    path: path.to_path_buf(),
                    version: None,
                    edits,
                    cursor_after: Some(0),
                })],
                resolve,
            }
        })
        .collect();
    Ok(Choices { choices, hidden: 0 })
}

/// Adds only the lazy edits. The insertion already offered to the user
/// remains the first edit, which also determines the cursor position.
pub(crate) fn resolved_completion(value: Value, choice: &mut Choice) -> Result<(), String> {
    let item = read::<CompletionItem>(value)?
        .filter(|item| item.label == choice.label)
        .ok_or("the server did not return the selected completion")?;
    let [Operation::Edit(file)] = choice.files.as_mut_slice() else {
        unreachable!("a completion edits one file");
    };
    file.edits
        .extend(item.additional_text_edits.into_iter().flatten());
    Ok(())
}

/// The edit that inserts a completion.
fn completion_edit(
    item: &CompletionItem,
    text: &Rope,
    point: TextPoint,
    encoding: Encoding,
) -> TextEdit {
    match &item.text_edit {
        Some(CompletionTextEdit::Edit(edit)) => edit.clone(),
        Some(CompletionTextEdit::InsertAndReplace(edit)) => TextEdit {
            range: edit.insert,
            new_text: edit.new_text.clone(),
        },
        None => TextEdit {
            range: Range {
                start: text::position(text, text::word_start(text, point), encoding),
                end: text::position(text, point, encoding),
            },
            new_text: item
                .insert_text
                .clone()
                .unwrap_or_else(|| item.label.clone()),
        },
    }
}

/// Lists edit-only code actions, including file operations. Hides disabled
/// or command-bearing actions because applying the edit alone is incomplete.
pub(crate) fn code_actions(
    value: Value,
    accepts_kind: impl Fn(&str) -> bool,
) -> Result<Choices, String> {
    let mut offered = read::<Vec<CodeActionOrCommand>>(value)?.unwrap_or_default();
    offered.retain(|item| match item {
        CodeActionOrCommand::CodeAction(action) => accepts_kind(action_key(action).1),
        CodeActionOrCommand::Command(_) => accepts_kind(""),
    });
    let total = offered.len();
    let mut ambiguous = vec![false; total];
    let mut first = HashMap::new();
    for (index, item) in offered.iter().enumerate() {
        if let CodeActionOrCommand::CodeAction(action) = item
            && let Some(previous) = first.insert(action_key(action), index)
        {
            ambiguous[previous] = true;
            ambiguous[index] = true;
        }
    }
    let mut choices = Vec::new();
    for (item, ambiguous) in offered.into_iter().zip(ambiguous) {
        if let CodeActionOrCommand::CodeAction(action) = item
            && let Some(mut choice) = decode_action(action)
        {
            choice.ambiguous = ambiguous;
            choices.push(choice);
        }
    }
    let hidden = total - choices.len();
    choices.truncate(MAX_RESULTS);
    Ok(Choices { choices, hidden })
}

/// Finds the selected action in the entire refreshed answer. Even an
/// unavailable duplicate makes its identity ambiguous.
pub(crate) fn retried_code_action(value: Value, selected: &Choice) -> Result<Choice, String> {
    let offered = read::<Vec<CodeActionOrCommand>>(value)?.unwrap_or_default();
    let expected = (selected.label.as_str(), selected.detail.as_str());
    let mut matching = offered.into_iter().filter_map(|item| match item {
        CodeActionOrCommand::CodeAction(action) if action_key(&action) == expected => Some(action),
        _ => None,
    });
    matching
        .next()
        .filter(|_| matching.next().is_none())
        .and_then(decode_action)
        .ok_or_else(|| {
            format!(
                "The server no longer offers a unique `{}` action",
                selected.label
            )
        })
}

fn action_key(action: &CodeAction) -> (&str, &str) {
    (
        &action.title,
        action.kind.as_ref().map_or("", |kind| kind.as_str()),
    )
}

fn decode_action(action: CodeAction) -> Option<Choice> {
    if action.command.is_some() || action.disabled.is_some() {
        return None;
    }
    Some(Choice {
        label: action.title,
        detail: action
            .kind
            .map_or_else(String::new, |kind| kind.as_str().to_owned()),
        files: edits::files(action.edit?).ok()?,
        ambiguous: false,
        resolve: None,
    })
}

/// The files a rename changes; `None` if the server has nothing to rename.
pub(crate) fn rename(value: Value) -> Result<Option<Vec<Operation>>, String> {
    let edit = read::<WorkspaceEdit>(value)?;
    edit.map(edits::files)
        .transpose()
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn code_action_identity_accounts_for_duplicates_beyond_the_display_limit() {
        let action =
            |title: &str| json!({ "title": title, "kind": "quickfix", "edit": { "changes": {} } });
        let selected = action("Fix greeting");
        let mut offered = vec![selected.clone()];
        offered.extend((1..MAX_RESULTS).map(|index| action(&format!("Action {index}"))));
        let first = code_actions(json!(offered), |_| true).unwrap();
        assert!(!first.choices[0].ambiguous);
        offered.push(selected.clone());
        let duplicate = code_actions(json!(offered), |_| true).unwrap();
        assert_eq!(duplicate.choices.len(), MAX_RESULTS);
        assert!(duplicate.choices[0].ambiguous);
        assert!(retried_code_action(json!(offered), &first.choices[0]).is_err());

        offered.remove(0);
        offered.insert(0, action("New action"));
        let found = retried_code_action(json!(offered), &first.choices[0]).unwrap();
        assert_eq!(found.label, "Fix greeting");
    }

    #[test]
    fn documentation_lines_come_from_every_form_of_hover_contents() {
        let shown = |contents| documentation(json!({ "contents": contents })).unwrap();
        assert_eq!(shown(json!("one\n\ntwo")), ["one", "two"]);
        assert_eq!(
            shown(json!(["plain", { "language": "rust", "value": "fn x()" }])),
            ["plain", "fn x()"]
        );
        assert_eq!(
            shown(json!({ "kind": "markdown", "value": "```rust\nfn x()\n```\nText" })),
            ["fn x()", "Text"]
        );
        assert!(documentation(json!(null)).unwrap().is_empty());
        assert!(
            documentation(json!(7))
                .unwrap_err()
                .contains("invalid answer")
        );
    }

    #[test]
    fn long_documentation_is_cut_to_a_bounded_size() {
        let text = format!("{}\n", "x".repeat(MAX_LINE_CHARS + 50)).repeat(MAX_LINES + 5);
        let shown = documentation(json!({ "contents": text })).unwrap();
        assert_eq!(shown.len(), MAX_LINES);
        assert!(shown.iter().all(|line| line.len() == MAX_LINE_CHARS));
    }

    #[test]
    fn signatures_mark_the_active_one_and_parameter() {
        let help = json!({
            "signatures": [
                { "label": "a()" },
                { "label": "b(x, y)", "activeParameter": 1,
                  "documentation": { "kind": "plaintext", "value": "About b." },
                  "parameters": [{ "label": "x" }, { "label": [3, 4] }] },
            ],
            "activeSignature": 1,
        });
        assert_eq!(
            signatures(help).unwrap(),
            ["  a()", "▶ b(x, y)", "    About b."]
        );
        let no_parameter = json!({ "signatures": [{ "label": "c()" }] });
        assert_eq!(signatures(no_parameter).unwrap(), ["▶ c()"]);
        assert!(signatures(json!(null)).unwrap().is_empty());
    }

    #[test]
    fn only_code_actions_that_are_plain_edits_are_listed() {
        let edit = json!({ "changes": { "file:///work/main.rs": [] } });
        let command = json!({ "title": "run", "command": "server.run" });
        let answer = json!([
            { "title": "edit", "edit": edit },
            { "title": "command", "command": command },
            { "title": "both", "edit": edit, "command": command },
            { "title": "disabled", "edit": edit, "disabled": { "reason": "no" } },
            command,
        ]);
        let found = code_actions(answer, |_| true).unwrap();
        let labels: Vec<&str> = found.choices.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["edit"]);
        assert_eq!(found.hidden, 4);
    }

    #[test]
    fn a_completion_without_an_edit_replaces_the_word_before_the_cursor() {
        let text = Rope::from_str("let gre = 1;");
        let path = Path::new("/work/main.rs");
        let answer = json!([
            { "label": "greet", "insertText": "greet()" },
            { "label": "grey", "textEdit": { "insert": range(4, 7), "replace": range(4, 9),
                                             "newText": "grey" } },
        ]);
        let found = completions(
            answer,
            path,
            &text,
            TextPoint::new(1, 8),
            Encoding::Utf16,
            false,
        )
        .unwrap();
        let edit = |index: usize| match &found.choices[index].files[0] {
            Operation::Edit(edit) => edit,
            _ => panic!("expected a completion text edit"),
        };
        assert_eq!(edit(0).edits[0].new_text, "greet()");
        assert_eq!(edit(0).edits[0].range, range(4, 7));
        assert_eq!(edit(1).edits[0].range, range(4, 7));
        assert_eq!(edit(1).path, path);
        assert!(
            completions(
                json!(null),
                path,
                &text,
                TextPoint::default(),
                Encoding::Utf16,
                false
            )
            .unwrap()
            .choices
            .is_empty()
        );
    }

    fn range(start: u32, end: u32) -> Range {
        Range::new(
            lsp_types::Position::new(0, start),
            lsp_types::Position::new(0, end),
        )
    }
}
