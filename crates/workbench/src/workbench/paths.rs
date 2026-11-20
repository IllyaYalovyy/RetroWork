//! System path selection through GPUI's platform dialog APIs.

use super::*;
use futures::{FutureExt as _, future::LocalBoxFuture};
use retrowork_platform::PathRequest;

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
            PathRequest::Folder(request) => (
                "folder",
                request.command,
                Box::new(move |cx: &mut Context<Self>| {
                    let response = cx.prompt_for_paths(gpui::PathPromptOptions {
                        files: false,
                        directories: true,
                        multiple: false,
                        prompt: Some(request.confirm.into()),
                    });
                    async move {
                        let paths = response
                            .await
                            .map_err(|e| e.to_string())?
                            .map_err(|e| e.to_string())?;
                        Ok::<_, String>(
                            paths
                                .filter(|paths| paths.len() == 1)
                                .map(|paths| serde_json::json!({"directory": paths[0]})),
                        )
                    }
                    .boxed_local()
                }) as Prompt<serde_json::Value>,
            ),
            PathRequest::Save(request) => (
                "save-file",
                request.command,
                Box::new(move |cx: &mut Context<Self>| {
                    let response = cx.prompt_for_new_path(&request.directory, Some(&request.name));
                    async move {
                        let path = response
                            .await
                            .map_err(|e| e.to_string())?
                            .map_err(|e| e.to_string())?;
                        Ok(path.map(
                            |path| serde_json::json!({"document": request.document, "path": path}),
                        ))
                    }
                    .boxed_local()
                }) as Prompt<serde_json::Value>,
            ),
        };
        self.prompt_path(kind, response, window, cx, move |this, args, window, cx| {
            this.execute(&command, Some(&args), window, cx)
        });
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
