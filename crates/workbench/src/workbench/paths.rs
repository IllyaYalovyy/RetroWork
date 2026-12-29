//! System path selection through GPUI's platform dialog APIs.

use super::*;
use futures::{FutureExt as _, future::LocalBoxFuture};
use gpui::component::{
    Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
};
use retrowork_platform::{NameRequest, PathRequest};
use std::cell::RefCell;

/// Opens a system picker and returns its answer.
pub(super) type Prompt<T> =
    Box<dyn FnOnce(&mut Context<Workbench>) -> LocalBoxFuture<'static, Result<Option<T>, String>>>;

/// The dialog that asks for a name, while it is open.
pub(super) struct NameDialog {
    pub(super) request: RefCell<NameRequest>,
    pub(super) input: Entity<InputState>,
}

impl Workbench {
    /// Delivers confirmed paths to the requesting command; cancellation never invokes it.
    pub(super) fn choose_path(
        &mut self,
        request: PathRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_elsewhere = self.platform.shell().computer().name.is_some();
        if is_elsewhere && !matches!(request, PathRequest::Name(_)) {
            self.platform.choose_path(request);
            self.after_change(window, cx);
            return;
        }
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
            PathRequest::Name(request) => {
                self.ask_name(request, window, cx);
                return;
            }
        };
        self.prompt_path(kind, response, window, cx, move |this, args, window, cx| {
            this.execute(&command, Some(&args), window, cx)
        });
    }

    /// Asks for a name in a small dialog, unless the user has to do something else first.
    pub(super) fn ask_name(
        &mut self,
        request: NameRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.path_prompt.is_some() || self.dialog_open {
            return;
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(request.name.clone())
                .masked(request.is_secret)
        });
        let owner = cx.weak_entity();
        let frame = self.frame.clone();
        let automation = self.automation_enabled;
        let selected = 0..request.selected.length(&request.name);
        let kind = request.kind;
        let question = Rc::new(NameDialog {
            request: RefCell::new(request),
            input: input.clone(),
        });
        self.name_dialog = Some(question.clone());
        let cancel_button = cx.focus_handle();
        self.dialog_open = true;
        self.leave_menus(window, cx);
        (self.platform.shell_mut().trace_mut()).record("dialog.opened", kind);
        window.open_dialog(cx, {
            move |dialog, window, cx| {
                let request = question.request.borrow();
                let input = question.input.read(cx);
                let value = match request.is_secret {
                    true => "•".repeat(input.value().chars().count()),
                    false => input.value().to_string(),
                };
                let focused = input.focus_handle(cx).is_focused(window);
                let answer = |agree| {
                    let (owner, question) = (owner.clone(), question.clone());
                    move |window: &mut Window, cx: &mut App| {
                        let name = question.input.read(cx).value().to_string();
                        let _ = owner.update(cx, |this, cx| {
                            let outcome = if agree { "confirm" } else { "cancel" };
                            (this.platform.shell_mut().trace_mut())
                                .record("dialog.closed", format!("{kind}.{outcome}"));
                            this.name_dialog = None;
                            this.close_dialog_view(window, cx);
                            let request = question.request.borrow().clone();
                            if agree {
                                this.platform.answer_name(request, name);
                            } else {
                                this.platform.refuse_name(request);
                            }
                            this.after_change(window, cx);
                        });
                    }
                };
                let footer = DialogFooter::new().children(
                    [
                        (false, "cancel", "Cancel"),
                        (true, "confirm", request.confirm),
                    ]
                    .map(|(agree, name, label)| {
                        let id = format!("dialog.{kind}.{name}");
                        let answer = answer(agree);
                        div()
                            .relative()
                            .child(
                                Button::new(eid(id.clone()))
                                    .label(label)
                                    .small()
                                    .when(agree, |button| button.primary())
                                    .when(!agree, |button| button.track_focus(&cancel_button))
                                    .on_click(move |_, window, cx| answer(window, cx)),
                            )
                            .child(Probe::new(id, Role::Button, label).element(&frame))
                    }),
                );
                let [cancel, refuse] = [answer(false), answer(false)];
                let confirm = answer(true);
                let cancel_button = cancel_button.clone();
                let field = format!("dialog.{kind}.name");
                let problem = request.problem.clone().map(|problem| {
                    let id = format!("dialog.{kind}.problem");
                    (div().relative().text_color(tone(Tone::Error)))
                        .child(problem.clone())
                        .child(Probe::new(id, Role::Text, problem).element(&frame))
                });
                dialog
                    .text_size(px(FONT_SIZE))
                    .title(request.title.clone())
                    .child(div().text_color(text_muted()).child(request.detail.clone()))
                    .child(
                        (div().relative().mt_2())
                            .child(Input::new(&question.input))
                            .child(
                                Probe::new(field, Role::TextField, "Name")
                                    .value(value)
                                    .focused(focused)
                                    .element(&frame),
                            ),
                    )
                    .children(problem)
                    .close_button(false)
                    .overlay_closable(false)
                    .footer(footer)
                    .when(automation, |dialog| {
                        dialog.child(crate::semantics::frame_marker(&frame))
                    })
                    .on_cancel(move |_, window, cx| {
                        cancel(window, cx);
                        false
                    })
                    .on_ok(move |_, window, cx| {
                        if cancel_button.is_focused(window) {
                            refuse(window, cx);
                        } else {
                            confirm(window, cx);
                        }
                        false
                    })
            }
        });
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.set_selections(vec![(selected, false)], cx);
        });
    }

    /// Shows what changed in the question of the open dialog. A name that was typed stays.
    pub(super) fn change_name_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let change = self.platform.shell_mut().take_name_change();
        let Some((change, dialog)) = change.zip(self.name_dialog.clone()) else {
            return;
        };
        let mut request = dialog.request.borrow_mut();
        if change.kind != request.kind {
            return;
        }
        if dialog.input.read(cx).value() == request.name && change.name != request.name {
            let selected = 0..change.selected.length(&change.name);
            dialog.input.update(cx, |input, cx| {
                input.set_value(change.name.clone(), window, cx);
                input.set_selections(vec![(selected, false)], cx);
            });
        }
        *request = change;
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
                    Ok(Some(answer)) => return chosen(this, answer, window, cx),
                    Ok(None) => {}
                    Err(reason) => {
                        let message = format!("Cannot open system picker: {reason}");
                        this.platform.shell_mut().report_failure(message);
                    }
                }
                // A program may have asked something meanwhile.
                this.after_change(window, cx);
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

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use retrowork_host::ask::{Asked, Expects};
    use retrowork_platform::{ActivationContext, ActivationError, Module, ModuleManifest};

    use super::*;

    /// Lets a program ask with the command `test.ask`, and remembers the answers.
    struct Asking(Rc<RefCell<Vec<Option<String>>>>);

    impl Module for Asking {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.asking", "Asking", semver::Version::new(0, 1, 0))
        }

        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            let answers = Rc::clone(&self.0);
            cx.command(CommandId::literal("test.ask"), "Ask", move |cx| {
                let asked = Asked {
                    number: 1,
                    text: "Password:".into(),
                    expects: Expects::Secret,
                    is_again: false,
                };
                let answers = Rc::clone(&answers);
                cx.ask_for_program("Git push", asked, move |answer| {
                    answers.borrow_mut().push(answer.text);
                });
                Ok(())
            })
        }
    }

    #[gpui::test]
    fn a_program_asks_as_soon_as_the_user_can_answer(cx: &mut TestAppContext) {
        let answers = Rc::<RefCell<Vec<_>>>::default();
        let platform = Platform::builder().module(Asking(Rc::clone(&answers)));
        let (window, workbench) = open_test_workbench(platform.build(), cx);
        let (close, closed) = futures::channel::oneshot::channel::<()>();
        cx.update_window(window, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                let picker: Prompt<()> = Box::new(|_| {
                    let ended = async move { closed.await.map(|()| None).map_err(|_| "".into()) };
                    ended.boxed_local()
                });
                workbench.prompt_path("open-file", picker, window, cx, |_, (), _, _| {});
                for _ in 0..2 {
                    workbench.execute(&CommandId::literal("test.ask"), None, window, cx);
                }
                assert!(workbench.name_dialog.is_none(), "the picker is in front");
            });
        })
        .unwrap();
        close.send(()).unwrap();
        cx.run_until_parked();
        for typed in ["o n e enter", "escape"] {
            draw(cx, window);
            assert!(workbench.read_with(cx, |workbench, _| workbench.name_dialog.is_some()));
            cx.simulate_keystrokes(window, typed);
            draw(cx, window);
        }
        assert_eq!(*answers.borrow(), [Some("one".into()), None]);
        assert!(workbench.read_with(cx, |workbench, _| workbench.name_dialog.is_none()));
    }
}
