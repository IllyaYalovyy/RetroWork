//! What a server's answers to assistance requests offer, as choices that change
//! text.
//!
//! Nothing here edits a document; a [`Choice`] only carries the edits to apply
//! if the user picks it.

use std::collections::HashMap;

use lsp_types::{CodeActionKind, Command, ExecuteCommandParams};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{
    MAX_RESULTS,
    window::edits::{self, Operation, WorkspaceEdit},
};

/// Something the user can pick to change text.
#[derive(Clone, Debug, Default)]
pub(crate) struct Choice {
    pub(crate) label: String,
    /// What kind of code action it is.
    pub(crate) detail: String,
    /// What it changes; empty as long as only the server knows that.
    pub(crate) files: Vec<Operation>,
    /// What the server runs after the change. It may ask for changes of its own.
    pub(crate) command: Option<ExecuteCommandParams>,
    /// The action as the server sent it, if the server computes the change once it is
    /// chosen.
    pub(crate) deferred: Option<Value>,
    /// Why the server does not allow it here.
    pub(crate) disabled: Option<String>,
    /// Whether this action shares its title and kind with another offered action.
    pub(crate) ambiguous: bool,
}

/// What a server does for an action that the user has chosen.
#[derive(Clone, Debug, Default)]
pub(crate) struct Abilities {
    /// Whether it computes changes that it left out of its list.
    pub(crate) resolves: bool,
    /// The names of the commands that it runs.
    pub(crate) commands: Vec<String>,
}

/// A code action, or a command that a server offers in its place.
#[derive(Deserialize)]
struct CodeAction {
    title: String,
    kind: Option<CodeActionKind>,
    edit: Option<WorkspaceEdit>,
    command: Option<Named>,
    /// Belongs to a command in the place of an action.
    arguments: Option<Vec<Value>>,
    disabled: Option<Disabled>,
}

/// The command of an action, or the name of one in the place of an action.
#[derive(Deserialize)]
#[serde(untagged)]
enum Named {
    Name(String),
    Command(Command),
}

#[derive(Deserialize)]
struct Disabled {
    reason: String,
}

/// The choices of an answer, at most [`MAX_RESULTS`]. Those that the server does not
/// allow come last.
pub(crate) struct Choices {
    pub(crate) choices: Vec<Choice>,
    /// How many items the server offered that nobody can carry out, such as a command
    /// that the server expects of the editor.
    pub(crate) hidden: usize,
}

/// Reads `value` as a `T`; `null` means nothing.
fn read<T: DeserializeOwned>(value: Value) -> Result<Option<T>, String> {
    serde_json::from_value(value).map_err(invalid)
}

fn invalid(error: serde_json::Error) -> String {
    format!("the server sent an invalid answer ({error})")
}

/// Reads the actions of an answer, each with what the server sent.
fn actions(value: Value) -> Result<Vec<(CodeAction, Value)>, String> {
    let offered = read::<Vec<Value>>(value)?.unwrap_or_default();
    (offered.into_iter())
        .map(|sent| Ok((CodeAction::deserialize(&sent).map_err(invalid)?, sent)))
        .collect()
}

/// Lists the code actions that the server can carry out with its `abilities`, and those
/// that it does not allow.
pub(crate) fn code_actions(
    value: Value,
    abilities: &Abilities,
    accepts_kind: impl Fn(&str) -> bool,
) -> Result<Choices, String> {
    let mut offered = actions(value)?;
    offered.retain(|(action, _)| accepts_kind(action_key(action).1));
    let total = offered.len();
    let mut ambiguous = vec![false; total];
    let mut first = HashMap::new();
    for (index, (action, _)) in offered.iter().enumerate() {
        if let Some(previous) = first.insert(action_key(action), index) {
            ambiguous[previous] = true;
            ambiguous[index] = true;
        }
    }
    let mut choices = Vec::new();
    for ((action, sent), ambiguous) in offered.into_iter().zip(ambiguous) {
        if let Some(mut choice) = decode_action(action, sent, abilities) {
            choice.ambiguous = ambiguous;
            choices.push(choice);
        }
    }
    let hidden = total - choices.len();
    choices.sort_by_key(|choice| choice.disabled.is_some());
    choices.truncate(MAX_RESULTS);
    Ok(Choices { choices, hidden })
}

/// Finds the selected action in the entire refreshed answer. Even an
/// unavailable duplicate makes its identity ambiguous.
pub(crate) fn retried_code_action(
    value: Value,
    selected: &Choice,
    abilities: &Abilities,
) -> Result<Choice, String> {
    let expected = (selected.label.as_str(), selected.detail.as_str());
    let mut matching =
        (actions(value)?.into_iter()).filter(|(action, _)| action_key(action) == expected);
    matching
        .next()
        .filter(|_| matching.next().is_none())
        .and_then(|(action, sent)| decode_action(action, sent, abilities))
        .filter(|choice| choice.deferred.is_none() && choice.disabled.is_none())
        .ok_or_else(|| {
            format!(
                "The server no longer offers a unique `{}` action",
                selected.label
            )
        })
}

/// Completes the `chosen` action with the change that the server has computed for it.
pub(crate) fn resolved_code_action(
    value: Value,
    chosen: &Choice,
    abilities: &Abilities,
) -> Result<Choice, String> {
    let action = CodeAction::deserialize(&value).map_err(invalid)?;
    if let Some(Disabled { reason }) = action.disabled {
        return Err(reason);
    }
    let files = (action.edit.map(edits::files).transpose()).map_err(|error| error.to_string())?;
    let command = runnable(action.command, action.arguments, abilities)
        .map_err(|name| format!("the server cannot run its command {name}"))?;
    if files.is_none() && command.is_none() {
        return Err("the server did not say what it changes".into());
    }
    Ok(Choice {
        files: files.unwrap_or_default(),
        command,
        ..chosen.clone()
    })
}

fn action_key(action: &CodeAction) -> (&str, &str) {
    (
        &action.title,
        action.kind.as_ref().map_or("", |kind| kind.as_str()),
    )
}

/// What the server is asked to run, or the name of a command that it does not know.
fn runnable(
    command: Option<Named>,
    arguments: Option<Vec<Value>>,
    abilities: &Abilities,
) -> Result<Option<ExecuteCommandParams>, String> {
    let (command, arguments) = match command {
        None => return Ok(None),
        Some(Named::Name(name)) => (name, arguments),
        Some(Named::Command(command)) => (command.command, command.arguments),
    };
    if !abilities.commands.contains(&command) {
        return Err(command);
    }
    Ok(Some(ExecuteCommandParams {
        command,
        arguments: arguments.unwrap_or_default(),
        work_done_progress_params: Default::default(),
    }))
}

/// The choice for an action, unless nobody can carry it out.
fn decode_action(action: CodeAction, sent: Value, abilities: &Abilities) -> Option<Choice> {
    let choice = Choice {
        label: action.title,
        detail: action
            .kind
            .map_or_else(String::new, |kind| kind.as_str().to_owned()),
        ..Choice::default()
    };
    if let Some(Disabled { reason }) = action.disabled {
        return Some(Choice {
            disabled: Some(reason),
            ..choice
        });
    }
    let command = runnable(action.command, action.arguments, abilities).ok()?;
    let files = action.edit.map(edits::files).transpose().ok()?;
    let is_deferred = files.is_none() && abilities.resolves;
    if files.is_none() && command.is_none() && !is_deferred {
        return None;
    }
    Some(Choice {
        files: files.unwrap_or_default(),
        command,
        deferred: is_deferred.then_some(sent),
        ..choice
    })
}

/// The change that a server asks for while it runs a command.
pub(crate) fn requested_edit(params: Value) -> Result<Vec<Operation>, String> {
    #[derive(Deserialize)]
    struct Params {
        edit: WorkspaceEdit,
    }
    let Params { edit } = serde_json::from_value(params).map_err(invalid)?;
    edits::files(edit).map_err(|error| error.to_string())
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
        let first = code_actions(json!(offered), &Abilities::default(), |_| true).unwrap();
        assert!(!first.choices[0].ambiguous);
        offered.push(selected.clone());
        let duplicate = code_actions(json!(offered), &Abilities::default(), |_| true).unwrap();
        assert_eq!(duplicate.choices.len(), MAX_RESULTS);
        assert!(duplicate.choices[0].ambiguous);
        assert!(
            retried_code_action(json!(offered), &first.choices[0], &Abilities::default()).is_err()
        );

        offered.remove(0);
        offered.insert(0, action("New action"));
        let found =
            retried_code_action(json!(offered), &first.choices[0], &Abilities::default()).unwrap();
        assert_eq!(found.label, "Fix greeting");
    }

    #[test]
    fn actions_are_listed_if_the_server_can_carry_them_out() {
        let edit = json!({ "changes": { "file:///work/main.rs": [] } });
        let command = |name: &str| json!({ "title": "run", "command": name, "arguments": [1] });
        let answer = json!([
            { "title": "disabled", "edit": edit, "disabled": { "reason": "no" } },
            { "title": "edit", "edit": edit },
            { "title": "command", "edit": {}, "command": command("server.run") },
            { "title": "both", "edit": edit, "command": command("server.run") },
            { "title": "of the editor", "edit": edit, "command": command("editor.run") },
            { "title": "deferred", "data": 7 },
            command("server.run"),
        ]);
        let listed = |resolves| {
            let commands = vec!["server.run".to_owned()];
            let abilities = Abilities { resolves, commands };
            let found = code_actions(answer.clone(), &abilities, |_| true).unwrap();
            let labels: Vec<_> = found.choices.iter().map(|c| c.label.clone()).collect();
            (labels, found)
        };
        let (labels, found) = listed(true);
        let all = ["edit", "command", "both", "deferred", "run", "disabled"];
        assert_eq!(labels, all);
        assert_eq!(found.hidden, 1);
        let [edit, command, both, deferred, bare, disabled] = &found.choices[..] else {
            panic!("{:?}", found.choices)
        };
        assert!(edit.command.is_none() && edit.deferred.is_none());
        assert!(command.files.is_empty() && command.deferred.is_none());
        assert_eq!(both.files.len(), 1);
        assert_eq!(deferred.deferred.as_ref().unwrap()["data"], 7);
        for run in [command, both, bare] {
            assert_eq!(run.command.as_ref().unwrap().arguments, [json!(1)]);
        }
        assert_eq!(disabled.disabled.as_deref(), Some("no"));

        let (labels, found) = listed(false);
        assert!(!labels.contains(&"deferred".to_owned()));
        assert_eq!(found.hidden, 2);
    }
}
