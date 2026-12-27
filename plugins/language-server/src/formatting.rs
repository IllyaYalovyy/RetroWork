//! Requests document or selection formatting and applies one checked replacement.

use std::{ops::Range as Bytes, path::Path, rc::Rc};

use lsp_types::{
    DocumentFormattingParams, DocumentRangeFormattingParams, FormattingOptions, Range, TextEdit,
    request::{Formatting, RangeFormatting, Request},
};
use retrowork_editor::{FormatReply, FormatResult, SaveFormatter, SaveFormatters};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    DocumentId, MenuId, Setting, SettingDefinition, Shell, Tone, ViewContent,
    document_session::DocumentSession,
};
use ropey::Rope;
use serde_json::Value;

use crate::{LanguageServers, MENU_CODE, RequestError, edits, navigation::active_session, text};

/// Formats the active document through its language server.
pub const COMMAND_FORMAT_DOCUMENT: &str = "language-server.format-document";
/// Formats the active selection through its language server.
pub const COMMAND_FORMAT_SELECTION: &str = "language-server.format-selection";

pub(crate) fn activate(
    cx: &mut ActivationContext<'_>,
    servers: Rc<LanguageServers>,
) -> Result<(), ActivationError> {
    let registry = cx.require_service::<SaveFormatters>()?;
    let on_save = cx.setting(SettingDefinition::new(
        "editor.format-on-save",
        false,
        "Ask the language server to format source text before Save or Save All.",
    ))?;
    let formatter = Rc::new(Formatter { servers, on_save });
    registry.register(cx, "language-server", formatter.clone())?;
    for (order, (id, item, title, selection)) in [
        (
            COMMAND_FORMAT_DOCUMENT,
            "format-document",
            "Format Document",
            false,
        ),
        (
            COMMAND_FORMAT_SELECTION,
            "format-selection",
            "Format Selection",
            true,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let runner = Rc::clone(&formatter);
        let checker = Rc::clone(&formatter);
        cx.register_command(
            CommandDefinition::new(CommandId::literal(id), title, move |cx| {
                let (document, session, range) = runner
                    .target(cx.shell, selection)
                    .map_err(CommandError::failed)?;
                let revision = session.revision();
                cx.shell.set_status(format!("{title}…"));
                runner.request(
                    document,
                    range,
                    Box::new(move |result, cx| {
                        let result = result.and_then(|edit| {
                            let Some((text, cursor)) = edit else {
                                return Ok("No formatting changes");
                            };
                            let path = session.path();
                            if session.status().saving
                                || cx.shell.file_reserved(&path, session.file_identity())
                            {
                                return Err(
                                    "The file is being saved or changed by a workspace edit".into(),
                                );
                            }
                            session.replace(revision, text, Some(cursor))?;
                            Ok("Formatting complete")
                        });
                        match result {
                            Ok(message) => cx.shell.set_status(message),
                            Err(reason) => {
                                let message = format!("{title}: {reason}");
                                cx.shell.set_status(&message);
                                cx.shell.output().append(message, Tone::Error);
                            }
                        }
                    }),
                    cx,
                );
                Ok(())
            })
            .available_when(move |shell, _, _| checker.target(shell, selection).map(drop)),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_CODE),
            item,
            title,
            CommandId::literal(id),
            None,
            200 + order as i32,
        )?;
    }
    cx.key_binding(
        "alt-shift-f",
        CommandId::literal(COMMAND_FORMAT_DOCUMENT),
        None,
    )
}

struct Formatter {
    servers: Rc<LanguageServers>,
    on_save: Setting<bool>,
}

impl SaveFormatter for Formatter {
    fn enabled(&self, path: &Path) -> bool {
        self.on_save.get() && self.servers.handles_extension(path).is_some()
    }

    fn format(&self, document: DocumentId, reply: FormatReply, cx: &mut CommandContext<'_>) {
        self.request(document, None, reply, cx);
    }
}

impl Formatter {
    fn target(
        &self,
        shell: &Shell,
        selection: bool,
    ) -> Result<(DocumentId, DocumentSession, Option<Bytes<usize>>), String> {
        let (document, session) = active_session(shell).map_err(|error| error.to_string())?;
        if session.is_read_only() {
            return Err("Dependency source is read-only".into());
        }
        if session.status().saving || shell.file_reserved(&session.path(), session.file_identity())
        {
            return Err("The file is being saved or changed by a workspace edit".into());
        }
        let range = if selection {
            Some(
                session
                    .selection()
                    .filter(|range| !range.is_empty())
                    .ok_or("Select the text to format")?,
            )
        } else {
            None
        };
        self.servers
            .check(document, method(&range))
            .map_err(|error| error.to_string())?;
        Ok((document, session, range))
    }

    fn request(
        &self,
        document: DocumentId,
        range: Option<Bytes<usize>>,
        reply: FormatReply,
        cx: &mut CommandContext<'_>,
    ) {
        let Some(ViewContent::Source(model)) = cx
            .shell
            .document(document)
            .map(|tab| tab.provider.content(cx.shell))
        else {
            reply(Err("The source document closed".into()), cx);
            return;
        };
        let Some(session) = model.editing else {
            reply(Err("The document is no longer editable".into()), cx);
            return;
        };
        let path = session.path();
        let rust = self
            .servers
            .handles_extension(&path)
            .is_some_and(|spec| spec.name == "rust-analyzer");
        let encoding = self.servers.encoding(document);
        let source = session.text();
        let options = FormattingOptions {
            tab_size: model.style.indentation.width as u32,
            insert_spaces: !model.style.indentation.tabs,
            ..FormattingOptions::default()
        };
        let method = method(&range);
        let range = range.map(|range| {
            Range::new(
                text::position_at(&source, range.start, encoding),
                text::position_at(&source, range.end, encoding),
            )
        });
        // Admission can fail before the server takes ownership of the reply.
        let reply = Rc::new(std::cell::Cell::new(Some(reply)));
        let completion = Rc::clone(&reply);
        let result = self.servers.request(
            cx.shell,
            document,
            method,
            |identifier| {
                if let Some(range) = range {
                    serde_json::to_value(DocumentRangeFormattingParams {
                        text_document: identifier,
                        range,
                        options,
                        work_done_progress_params: Default::default(),
                    })
                } else {
                    serde_json::to_value(DocumentFormattingParams {
                        text_document: identifier,
                        options,
                        work_done_progress_params: Default::default(),
                    })
                }
                .expect("formatting parameters serialize")
            },
            move |result, cx| {
                let result = result
                    .map_err(|error| {
                        let reason = match error {
                            RequestError::Server { message, .. } => message,
                            error => error.to_string(),
                        };
                        format_error(&reason, rust)
                    })
                    .and_then(|value| {
                        if rust && value.is_null() {
                            let selection = method == RangeFormatting::METHOD;
                            return Err(syntax_error(&session)
                                .unwrap_or_else(|| unconfirmed_rustfmt(selection)));
                        }
                        decode(value, path, &source, session.cursor(), encoding)
                    });
                completion.take().expect("one formatting reply")(result, cx);
            },
        );
        if let Err(error) = result {
            reply.take().expect("request was refused")(Err(error.to_string()), cx);
        }
    }
}

fn decode(
    value: Value,
    path: std::path::PathBuf,
    source: &Rope,
    cursor: retrowork_platform::TextPoint,
    encoding: text::Encoding,
) -> FormatResult {
    let changes = serde_json::from_value::<Option<Vec<TextEdit>>>(value)
        .map_err(|error| format!("The server sent invalid formatting edits ({error})"))?
        .unwrap_or_default();
    if changes.is_empty() {
        return Ok(None);
    }
    let position = text::position(source, cursor, encoding);
    let offset = text::offset(source, position, encoding).ok();
    let name = crate::servers::file_name(&path);
    let file = edits::FileEdit {
        path,
        version: None,
        edits: changes,
        blanks: Vec::new(),
    };
    let after =
        edits::edited(source, &file, encoding, &name, offset).map_err(|error| error.to_string())?;
    Ok(Some((after.text, after.cursor.unwrap_or(cursor))))
}

/// The first syntax error that the analysis found in the text. Rustfmt formats
/// only what it can parse.
fn syntax_error(session: &DocumentSession) -> Option<String> {
    let problems = session.analysis_diagnostics();
    let error = (problems.iter())
        .find(|problem| problem.details.code.as_deref() == Some("syntax-error"))?;
    let message = error.message.trim_start_matches("Syntax Error: ");
    Some(format!(
        "Syntax error in line {}: {message}",
        error.start.line
    ))
}

/// A null reply has no per-request diagnostic. The server log belongs to the process.
fn unconfirmed_rustfmt(selection: bool) -> String {
    let prerequisite = if selection {
        " Selection formatting requires nightly rustfmt."
    } else {
        ""
    };
    format!(
        "No edits returned. Formatting could not be confirmed.{prerequisite} If rustfmt is missing, run `rustup component add rustfmt`. See the Language Server Log for details."
    )
}

fn method(range: &Option<Bytes<usize>>) -> &'static str {
    if range.is_some() {
        RangeFormatting::METHOD
    } else {
        Formatting::METHOD
    }
}

fn format_error(reason: &str, rust: bool) -> String {
    let lower = reason.to_ascii_lowercase();
    if rust
        && lower.contains("rustfmt")
        && [
            "not installed",
            "not available",
            "failed to spawn",
            "not found",
            "no such file",
        ]
        .iter()
        .any(|phrase| lower.contains(phrase))
    {
        format!("{reason}. Run `rustup component add rustfmt`.")
    } else {
        reason.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use retrowork_platform::TextPoint;
    use serde_json::json;
    use std::path::PathBuf;

    #[test]
    fn formatting_rejects_overlapping_edits() {
        let edit = json!({
            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 2 } },
            "newText": "new",
        });
        let text = Rope::from_str("old");
        let result = decode(
            json!([edit, edit]),
            PathBuf::from("main.rs"),
            &text,
            TextPoint::new(1, 1),
            text::Encoding::default(),
        );
        assert!(result.unwrap_err().contains("two changes overlap"));
    }
}
