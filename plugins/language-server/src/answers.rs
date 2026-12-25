//! What a server's answers to assistance requests offer, as choices that change
//! text.
//!
//! Nothing here edits a document; a [`Choice`] only carries the edits to apply
//! if the user picks it.

use std::collections::HashMap;

use lsp_types::{CodeAction, CodeActionOrCommand, WorkspaceEdit};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{
    MAX_RESULTS,
    edits::{self, Operation},
};

/// Something the user can pick to change text.
#[derive(Clone, Debug)]
pub(crate) struct Choice {
    pub(crate) label: String,
    /// What kind of code action it is.
    pub(crate) detail: String,
    pub(crate) files: Vec<Operation>,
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
}
