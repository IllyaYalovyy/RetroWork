//! The editor's commands: Save, Save As, Save All, Reload from Disk, Find,
//! Replace, Go to Line and the line commands.
//!
//! The file commands act on the active source document or on the document
//! named by a `document` argument, and hand the work to that document so its
//! worker performs all file access. The search commands only ask the front end
//! to show its bar for the active source; the text is searched and changed
//! there, as the user's own edits. The line commands do the same: they ask the
//! front end to change the selected lines of the active editable source.

use crate::{
    COMMAND_NEW_FILE, COMMAND_OPEN_FILE, COMMAND_SAVE_AS, DOCUMENT_SOURCE,
    document::{PathEvent, Reload, SourceFactory},
};
use retrowork_platform::{
    CloseError, CommandContext, CommandError, CommandId, Document, DocumentId, FocusTarget,
    LineCommand, LineEdit, NativeValue, NewPathRequest, SavePathRequest, SettingSource, Settings,
    Shell, SourceModel, Tone, ViewContent, ViewEvent,
    document_session::{DocumentSession, SaveStatus, SourceEvent},
};
use std::path::{Path, PathBuf};

/// Requests an empty file or creates the path confirmed by the system picker.
pub(crate) fn new_file(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    if let Some(path) = chosen_path(cx)? {
        return cx
            .services
            .get::<SourceFactory>()
            .ok_or_else(|| CommandError::failed("Source worker is closed"))?
            .create(path, cx);
    }
    let directory = cx
        .shell
        .active_document()
        .and_then(|tab| tab.backing_file())
        .and_then(Path::parent)
        .map(Path::to_owned)
        .or_else(|| {
            let file = cx
                .services
                .get::<Settings>()?
                .file(SettingSource::Project)?;
            file.parent()?.parent().map(Path::to_owned)
        })
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    cx.shell.choose_new_path(NewPathRequest {
        directory,
        name: "untitled.rs".into(),
        command: CommandId::literal(COMMAND_NEW_FILE),
    });
    Ok(())
}

/// Opens any selected path through the editor's ordinary document factory.
pub(crate) fn open_file(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    if let Some(path) = chosen_path(cx)? {
        crate::open_source_file(cx.shell, &path);
    } else {
        cx.shell.choose_file(CommandId::literal(COMMAND_OPEN_FILE));
    }
    Ok(())
}

fn chosen_path(cx: &CommandContext<'_>) -> Result<Option<PathBuf>, CommandError> {
    cx.args
        .and_then(|args| args.get("path"))
        .map(|value| {
            value
                .as_str()
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .ok_or_else(|| CommandError::failed("Invalid file path"))
        })
        .transpose()
}

/// Saves the target document on its worker.
pub(crate) fn save(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    let (document, _) = save_target(cx.shell, cx.args).map_err(CommandError::failed)?;
    deliver(
        document,
        SourceEvent::SaveDocument {
            document,
            through: Vec::new(),
        }
        .into(),
        cx,
    )
}

/// Hands `event` to an open document that [`save_target`] has just validated.
fn deliver(
    document: DocumentId,
    event: ViewEvent,
    cx: &mut CommandContext<'_>,
) -> Result<(), CommandError> {
    let provider = cx
        .shell
        .document(document)
        .expect("validated document")
        .provider
        .clone();
    provider.handle(event, cx)
}

/// Save is available only while the target has unsaved changes.
pub(crate) fn can_save(shell: &Shell, args: Option<&serde_json::Value>) -> Result<(), String> {
    let (_, session) = save_target(shell, args)?;
    if session.status().dirty {
        Ok(())
    } else {
        Err("No changes to save".into())
    }
}

/// Requests a disk reload without applying discard consent to another tab.
pub(crate) fn reload(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    let (document, _) = save_target(cx.shell, cx.args).map_err(CommandError::failed)?;
    cx.shell
        .discard_then(
            document,
            ViewEvent::Native(NativeValue::new(Reload(document))),
        )
        .map_err(CommandError::failed)
}

/// Validates a source target, including a captured system-picker response.
pub(crate) fn save_target(
    shell: &Shell,
    args: Option<&serde_json::Value>,
) -> Result<(DocumentId, DocumentSession), String> {
    let document = if let Some(id) = args.and_then(|args| args.get("document")) {
        let id = serde_json::from_value(id.clone()).map_err(|_| "Invalid document identity")?;
        shell.document(id)
    } else {
        shell.active_document()
    }
    .ok_or("Document is closed")?;
    if document.kind.as_str() != DOCUMENT_SOURCE {
        return Err("This document is not a source file".into());
    }
    if let Err(CloseError::Blocked(reason)) = document.provider.can_close() {
        return Err(reason);
    }
    let ViewContent::Source(model) = document.provider.content(shell) else {
        return Err("Source is not loaded".into());
    };
    let session = model.editing.ok_or_else(|| {
        if model.message.is_empty() {
            "Source is not editable".into()
        } else {
            model.message
        }
    })?;
    Ok((document.id, session))
}

/// Finds dirty sources without an outstanding write, including background tabs.
fn pending_sources(shell: &Shell) -> impl Iterator<Item = (&Document, SaveStatus)> {
    shell.documents().iter().filter_map(|document| {
        if document.kind.as_str() != DOCUMENT_SOURCE {
            return None;
        }
        let ViewContent::Source(model) = document.provider.content(shell) else {
            return None;
        };
        let status = model.editing?.status();
        (status.dirty && !status.saving).then_some((document, status))
    })
}

/// Starts to save the pending sources that are `wanted`, and returns why some of
/// them cannot be saved. Accepted writes finish later.
pub(crate) fn save_sources(
    cx: &mut CommandContext<'_>,
    wanted: impl Fn(DocumentId, &SaveStatus) -> bool,
) -> Vec<String> {
    let sources: Vec<_> = pending_sources(cx.shell)
        .filter(|(document, status)| wanted(document.id, status))
        .map(|(document, _)| {
            let resource = document.resource.clone();
            (document.id, resource, document.provider.clone())
        })
        .collect();
    let mut problems = Vec::new();
    for (document, resource, provider) in sources {
        let event = SourceEvent::SaveDocument {
            document,
            through: Vec::new(),
        };
        if let Err(error) = provider.handle(event.into(), cx) {
            problems.push(format!("Cannot save {resource}: {error}"));
        }
    }
    problems
}

/// Save All is available even when the active tab is not an editable source.
pub(crate) fn can_save_all(shell: &Shell) -> Result<(), String> {
    pending_sources(shell)
        .next()
        .map(|_| ())
        .ok_or_else(|| "No changes waiting to be saved".into())
}

/// Attempts every pending source independently without changing the active tab.
/// Admission failures are reported individually; accepted writes finish asynchronously.
pub(crate) fn save_all(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    let problems = save_sources(cx, |_, _| true);
    if problems.is_empty() {
        return Ok(());
    }
    for problem in problems {
        cx.shell.output().append(problem, Tone::Error);
    }
    Err(CommandError::failed(
        "Some saves could not start; see Output",
    ))
}

/// Opens the system Save As picker or handles its response for the original document.
pub(crate) fn save_as(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    let (document, session) = save_target(cx.shell, cx.args).map_err(CommandError::failed)?;
    if let Some(path) = cx.args.and_then(|args| args.get("path")) {
        let path = serde_json::from_value(path.clone())
            .map_err(|_| CommandError::failed("Invalid destination path"))?;
        deliver(
            document,
            ViewEvent::Native(NativeValue::new(PathEvent::Selected { document, path })),
            cx,
        )
    } else {
        let path = session.path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        cx.shell.choose_save_path(SavePathRequest {
            document,
            directory: path.parent().unwrap_or(Path::new(".")).to_owned(),
            name,
            command: CommandId::literal(COMMAND_SAVE_AS),
        });
        Ok(())
    }
}

/// The loaded model of the active source document, which may be read-only.
fn active_source(shell: &Shell) -> Result<SourceModel, String> {
    let document = shell.active_document().ok_or("No document is open")?;
    if document.kind.as_str() != DOCUMENT_SOURCE {
        return Err("The active document is not a source file".into());
    }
    match document.provider.content(shell) {
        ViewContent::Source(model) => Ok(model),
        _ => Err("Source is not loaded".into()),
    }
}

/// Find and Go to Line work on every loaded source, also a read-only one.
pub(crate) fn can_search(shell: &Shell) -> Result<(), String> {
    match shell.focused_text() {
        Some(_) => Ok(()),
        None => can_go_to_line(shell),
    }
}

/// Go to Line needs a loaded source, also a read-only one.
pub(crate) fn can_go_to_line(shell: &Shell) -> Result<(), String> {
    active_source(shell).map(|_| ())
}

/// Replace needs a source that accepts edits.
pub(crate) fn can_replace(shell: &Shell) -> Result<(), String> {
    is_source_focused(shell)?;
    match active_source(shell)?.editing {
        Some(_) => Ok(()),
        None => Err("This source is read-only; it can be searched but not changed".into()),
    }
}

/// Shows the find bar, with its focus in the search field.
pub(crate) fn find(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    can_search(cx.shell).map_err(CommandError::failed)?;
    cx.shell.request_focus(FocusTarget::Find);
    Ok(())
}

/// Shows the find bar with its replacement field.
pub(crate) fn replace(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    can_replace(cx.shell).map_err(CommandError::failed)?;
    cx.shell.request_focus(FocusTarget::DocumentReplace);
    Ok(())
}

/// Shows the line field of the go-to-line bar.
pub(crate) fn go_to_line(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    can_go_to_line(cx.shell).map_err(CommandError::failed)?;
    cx.shell.request_focus(FocusTarget::DocumentGoToLine);
    Ok(())
}

/// Refuses to change the active source while the user works in other text. The
/// change would be somewhere they do not look.
fn is_source_focused(shell: &Shell) -> Result<(), String> {
    match shell.focused_text() {
        Some(_) => Err("The text of this pane cannot be changed".into()),
        None => Ok(()),
    }
}

/// A source that accepts edits, which the line and clipboard commands change.
fn editable_source(shell: &Shell) -> Result<SourceModel, String> {
    is_source_focused(shell)?;
    let model = active_source(shell)?;
    match model.editing {
        Some(_) => Ok(model),
        None => Err("This source is read-only; its text cannot be changed".into()),
    }
}

/// Toggle Comment needs an editable source in a language with a line comment.
pub(crate) fn toggle_comment(
    shell: &Shell,
    languages: &crate::SourceLanguages,
) -> Result<LineCommand, String> {
    let model = editable_source(shell)?;
    let language = model.language.and_then(|name| languages.get(name));
    let (open, close) = language
        .and_then(|language| Some((language.line_comment?, language.line_comment_end)))
        .ok_or("This document's language has no known line-comment syntax")?;
    Ok(LineCommand::Edit(LineEdit::ToggleComment(open, close)))
}

/// Joining lines works in every source that accepts edits. In a known language
/// a comment that goes on in the next line loses the token there.
pub(crate) fn join_lines(
    shell: &Shell,
    languages: &crate::SourceLanguages,
) -> Result<LineCommand, String> {
    let model = editable_source(shell)?;
    let language = model.language.and_then(|name| languages.get(name));
    let comment = language.and_then(|language| language.line_comment);
    let edit = LineEdit::Join(comment.unwrap_or_default());
    Ok(LineCommand::Edit(edit))
}

/// Cut needs selected text in a source that accepts edits.
pub(crate) fn can_cut(shell: &Shell) -> Result<LineCommand, String> {
    editable_source(shell)?;
    text_selected(shell).map(|()| LineCommand::Cut)
}

/// Copy needs selected text, in a view or in a loaded source, also a
/// read-only one.
pub(crate) fn can_copy(shell: &Shell) -> Result<LineCommand, String> {
    if shell.focused_text().is_none() {
        active_source(shell)?;
    }
    text_selected(shell).map(|()| LineCommand::Copy)
}

/// Folding and adding carets work in every loaded source, also a read-only one.
pub(crate) fn in_source(shell: &Shell) -> Result<(), String> {
    is_source_focused(shell)?;
    active_source(shell).map(|_| ())
}

/// Select All works on the text of a view and on every loaded source.
pub(crate) fn can_select_all(shell: &Shell) -> Result<LineCommand, String> {
    can_search(shell).map(|()| LineCommand::SelectAll)
}

/// Whether some of the text that has the keyboard, or else of the active
/// document, is selected.
fn text_selected(shell: &Shell) -> Result<(), String> {
    let is_selected = match (shell.focused_text(), shell.active_document()) {
        (Some(text), _) => text.selected,
        (None, Some(document)) => shell.text_selected(document.id),
        (None, None) => false,
    };
    if is_selected {
        Ok(())
    } else {
        Err("Nothing is selected".into())
    }
}

/// The other line commands need only an editable source.
pub(crate) fn line_edit(shell: &Shell, command: LineCommand) -> Result<LineCommand, String> {
    editable_source(shell).map(|_| command)
}

/// Asks the front end for the line command that `resolve` allows now.
pub(crate) fn run_line_command(
    cx: &mut CommandContext<'_>,
    resolve: impl FnOnce(&Shell) -> Result<LineCommand, String>,
) -> Result<(), CommandError> {
    let command = resolve(cx.shell).map_err(CommandError::failed)?;
    cx.shell.request_line_command(command);
    Ok(())
}
