//! The editor's commands: Save, Save As, Save All and Reload from Disk.
//!
//! Each command acts on the active source document or on the document named by
//! a `document` argument, and hands the work to that document so its worker
//! performs all file access.

use crate::{
    COMMAND_SAVE_AS, DOCUMENT_SOURCE,
    document::{PathEvent, Reload},
};
use retrowork_platform::{
    CloseError, CommandContext, CommandError, CommandId, Document, DocumentId, NativeValue,
    SavePathRequest, Shell, Tone, ViewContent, ViewEvent,
    document_session::{DocumentSession, SourceEvent},
};
use std::path::Path;

/// Saves the target document on its worker.
pub(crate) fn save(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    let (document, _) = save_target(cx.shell, cx.args).map_err(CommandError::failed)?;
    deliver(document, SourceEvent::Save.into(), cx)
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
fn pending_sources(shell: &Shell) -> impl Iterator<Item = &Document> {
    shell.documents().iter().filter(|document| {
        if document.kind.as_str() != DOCUMENT_SOURCE {
            return false;
        }
        let ViewContent::Source(model) = document.provider.content(shell) else {
            return false;
        };
        model.editing.is_some_and(|session| {
            let status = session.status();
            status.dirty && !status.saving
        })
    })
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
    let sources: Vec<_> = pending_sources(cx.shell)
        .map(|document| (document.resource.clone(), document.provider.clone()))
        .collect();
    let mut rejected = false;
    for (resource, provider) in sources {
        if let Err(error) = provider.handle(SourceEvent::Save.into(), cx) {
            rejected = true;
            cx.shell
                .output()
                .append(format!("Cannot save {resource}: {error}"), Tone::Error);
        }
    }
    if rejected {
        return Err(CommandError::failed(
            "Some saves could not start; see Output",
        ));
    }
    Ok(())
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
