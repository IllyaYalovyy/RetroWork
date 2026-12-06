//! System path selection through GPUI's platform dialog APIs.

use super::*;
use futures::{FutureExt as _, future::LocalBoxFuture};
use gpui::component::{WindowExt as _, button::Button, dialog::DialogFooter};
use retrowork_platform::{PathRequest, RenamePathRequest};

/// Opens a system picker and returns its answer.
pub(super) type Prompt<T> =
    Box<dyn FnOnce(&mut Context<Workbench>) -> LocalBoxFuture<'static, Result<Option<T>, String>>>;

impl Workbench {
    /// Delivers confirmed paths to the requesting command; cancellation never invokes it.
    pub(super) fn choose_path(
        &mut self,
        request: PathRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (kind, command, response) = match request {
            PathRequest::Folder(request) => {
                self.prompt_path(
                    "folder",
                    open_path(true, request.confirm),
                    window,
                    cx,
                    move |this, answer, window, cx| {
                        let mut args = request.args;
                        args.insert("directory".into(), answer["directory"].clone());
                        this.execute(&request.command, Some(&args.into()), window, cx);
                    },
                );
                return;
            }
            PathRequest::File(command) => ("open-file", command, open_path(false, "Open".into())),
            PathRequest::New(request) => (
                "save-file",
                request.command,
                save_path(request.directory, request.name, None),
            ),
            PathRequest::Save(request) => (
                "save-file",
                request.command,
                save_path(request.directory, request.name, Some(request.document)),
            ),
            PathRequest::Rename(request) => {
                self.rename_path(request, window, cx);
                return;
            }
        };
        self.prompt_path(kind, response, window, cx, move |this, args, window, cx| {
            this.execute(&command, Some(&args), window, cx)
        });
    }

    /// Asks for a sibling name in a modal that owns the captured source path.
    fn rename_path(
        &mut self,
        request: RenamePathRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.path_prompt.is_some() {
            return;
        }
        let name = request
            .source
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let title = format!("Rename {name}");
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("New file name")
                .default_value(name.as_ref())
        });
        let owner = cx.weak_entity();
        let frame = self.frame.clone();
        let automation = self.automation_enabled;
        let request = Rc::new(request);
        self.dialog_open = true;
        self.open_menu = None;
        self.platform
            .shell_mut()
            .trace_mut()
            .record("dialog.opened", "rename-file");
        window.open_dialog(cx, {
            let input = input.clone();
            move |dialog, window, cx| {
                let value = input.read(cx).value().to_string();
                let focused = input.read(cx).focus_handle(cx).is_focused(window);
                let answer = |agree| {
                    let (owner, request, input) = (owner.clone(), request.clone(), input.clone());
                    move |window: &mut Window, cx: &mut App| {
                        let name = input.read(cx).value().to_string();
                        let _ = owner.update(cx, |this, cx| {
                            let outcome = if agree { "confirm" } else { "cancel" };
                            this.platform
                                .shell_mut()
                                .trace_mut()
                                .record("dialog.closed", format!("rename-file.{outcome}"));
                            this.close_dialog_view(window, cx);
                            if agree {
                                let args =
                                    serde_json::json!({"source": request.source, "name": name});
                                this.execute(&request.command, Some(&args), window, cx);
                            }
                        });
                    }
                };
                let footer = DialogFooter::new().children(
                    [
                        (false, "dialog.rename-file.cancel", "Cancel"),
                        (true, "dialog.rename-file.confirm", "Rename"),
                    ]
                    .map(|(agree, id, label)| {
                        let answer = answer(agree);
                        div()
                            .relative()
                            .child(Button::new(id).label(label).on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                answer(window, cx);
                            }))
                            .child(Probe::new(id, Role::Button, label).element(&frame))
                    }),
                );
                let cancel = answer(false);
                let confirm = answer(true);
                dialog
                    .title(title.clone())
                    .child("Update module declarations and references separately.")
                    .child(
                        div().relative().child(Input::new(&input)).child(
                            Probe::new("dialog.rename-file.name", Role::TextField, "New file name")
                                .value(value)
                                .focused(focused)
                                .element(&frame),
                        ),
                    )
                    .close_button(false)
                    .overlay_closable(false)
                    .footer(footer)
                    .when(automation, |dialog| {
                        dialog.child(crate::semantics::frame_marker(&frame))
                    })
                    .on_cancel(move |_, window, cx| {
                        cancel(window, cx);
                        true
                    })
                    .on_ok(move |_, window, cx| {
                        confirm(window, cx);
                        true
                    })
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Shows a system picker unless one is already open. `start` opens it and
    /// returns its answer; `chosen` receives a confirmed answer, while
    /// cancellation changes nothing.
    pub(super) fn prompt_path<T: 'static>(
        &mut self,
        kind: &'static str,
        start: Prompt<T>,
        window: &mut Window,
        cx: &mut Context<Self>,
        chosen: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.path_prompt.is_some() {
            return;
        }
        let response = start(cx);
        self.platform
            .shell_mut()
            .trace_mut()
            .record("dialog.opened", kind);
        self.path_prompt = Some(cx.spawn_in(window, async move |this, cx| {
            let result = response.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.path_prompt = None;
                this.platform
                    .shell_mut()
                    .trace_mut()
                    .record("dialog.closed", kind);
                // An open dialog keeps the focus it was given.
                if !this.dialog_open {
                    this.focus.focus(window, cx);
                }
                match result {
                    Ok(Some(answer)) => chosen(this, answer, window, cx),
                    Ok(None) => cx.notify(),
                    Err(reason) => {
                        let message = format!("Cannot open system picker: {reason}");
                        this.platform.shell_mut().set_status(&message);
                        this.platform.shell().output().append(message, Tone::Error);
                        cx.notify();
                    }
                }
            });
        }));
    }
}

fn open_path(folder: bool, confirm: String) -> Prompt<serde_json::Value> {
    Box::new(move |cx| {
        let response = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: !folder,
            directories: folder,
            multiple: false,
            prompt: Some(confirm.into()),
        });
        async move {
            let paths = response
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            let Some(paths) = paths.filter(|paths| paths.len() == 1) else {
                return Ok(None);
            };
            let path = path_text(&paths[0])?;
            Ok(Some(if folder {
                serde_json::json!({"directory": path})
            } else {
                serde_json::json!({"path": path})
            }))
        }
        .boxed_local()
    })
}

fn save_path(
    directory: std::path::PathBuf,
    name: String,
    document: Option<retrowork_platform::DocumentId>,
) -> Prompt<serde_json::Value> {
    Box::new(move |cx| {
        let response = cx.prompt_for_new_path(&directory, Some(&name));
        async move {
            let path = response
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            let Some(path) = path else {
                return Ok(None);
            };
            let path = path_text(&path)?;
            Ok(Some(match document {
                Some(document) => serde_json::json!({"document": document, "path": path}),
                None => serde_json::json!({"path": path}),
            }))
        }
        .boxed_local()
    })
}

fn path_text(path: &std::path::Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| "Selected path is not UTF-8".into())
}
