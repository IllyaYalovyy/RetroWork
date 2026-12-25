//! Confirmation questions using the component library's modal and button controls.

use super::*;
use gpui::component::{
    Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
};
use retrowork_platform::{Answer, Confirmation};

impl Workbench {
    /// Holds the window open until the user acknowledges a shutdown failure.
    pub(super) fn show_quit_error(
        &mut self,
        error: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dialog_open = true;
        self.leave_menus(window, cx);
        self.defer_exit_for_plugin_launch(window, cx);
        let owner = cx.weak_entity();
        let frame = self.frame.clone();
        let automation = self.automation_enabled;
        window.open_dialog(cx, move |dialog, _, cx| {
            let pending = owner
                .upgrade()
                .is_some_and(|owner| owner.read(cx).platform.process_launch_pending());
            let owner = owner.clone();
            let footer = DialogFooter::new().child(
                div()
                    .relative()
                    .child(
                        Button::new("dialog.quit-error.exit")
                            .label("Exit")
                            .small()
                            .on_click(move |_, window, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    if this.defer_exit_for_plugin_launch(window, cx) {
                                        return;
                                    }
                                    this.record_quit("incomplete");
                                    window.close_dialog(cx);
                                    cx.quit();
                                });
                            }),
                    )
                    .child(
                        Probe::new("dialog.quit-error.exit", Role::Button, "Exit").element(&frame),
                    ),
            );
            dialog
                .text_size(px(FONT_SIZE))
                .title("Could not finish saving")
                .child(
                    div()
                        .id("quit-error-detail")
                        .max_h(px(320.))
                        .overflow_y_scroll()
                        .relative()
                        .child(error.clone())
                        .child(
                            Probe::new("dialog.quit-error.message", Role::Text, error.clone())
                                .element(&frame),
                        ),
                )
                .when(pending, |dialog| dialog.child(QUIT_LAUNCH_STATUS))
                .close_button(false)
                .overlay_closable(false)
                .footer(footer)
                .when(automation, |dialog| {
                    dialog.child(crate::semantics::frame_marker(&frame))
                })
                .on_ok(|_, _, _| false)
                .on_cancel(|_, _, _| false)
        });
    }

    /// Puts a question to the user. Escape refuses it. Enter presses the
    /// button with the keyboard, at first the one that stands out.
    pub(super) fn ask(
        &mut self,
        confirmation: Confirmation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if confirmation
            .document()
            .is_some_and(|document| self.platform.shell().document(document).is_none())
        {
            return;
        }
        let question = confirmation.question().clone();
        let confirmation = Rc::new(confirmation);
        self.dialog_open = true;
        self.leave_menus(window, cx);
        let owner = cx.weak_entity();
        let frame = self.frame.clone();
        let automation = self.automation_enabled;
        self.platform
            .shell_mut()
            .trace_mut()
            .record("dialog.opened", question.kind);
        let save = (question.enter == Answer::Save).then_some((Answer::Save, "save", "Save"));
        let answers = [
            (Answer::Cancel, "cancel", "Cancel"),
            (Answer::Agree, "confirm", question.agree),
        ];
        let answers: Rc<[_]> = (answers.into_iter().chain(save))
            .map(|answer| (answer, cx.focus_handle()))
            .collect();
        let first = (answers.iter())
            .find(|((answer, ..), _)| *answer == question.enter)
            .map(|(_, focus)| focus.clone());
        window.open_dialog(cx, move |dialog, window, _| {
            let [cancel, enter] = [(); 2].map(|()| (owner.clone(), Rc::clone(&confirmation)));
            let footer = DialogFooter::new().children(answers.iter().map(
                |((answer, part, label), focus)| {
                    let (answer, label) = (*answer, *label);
                    let (owner, confirmation) = (owner.clone(), Rc::clone(&confirmation));
                    let id = format!("dialog.{}.{part}", question.kind);
                    let button = Button::new(SharedString::from(id.clone()))
                        .label(label)
                        .small()
                        .track_focus(focus)
                        .when(answer == question.enter, |button| button.primary())
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = owner.update(cx, |this, cx| {
                                this.answer(&confirmation, answer, window, cx)
                            });
                        });
                    div().relative().child(button).child(
                        Probe::new(id, Role::Button, label)
                            .focused(focus.is_focused(window))
                            .element(&frame),
                    )
                },
            ));
            let message = format!("dialog.{}.message", question.kind);
            let (answers, on_enter) = (Rc::clone(&answers), question.enter);
            dialog
                .text_size(px(FONT_SIZE))
                .title(question.title.clone())
                .child(
                    div()
                        .id("confirmation-detail")
                        .max_h(px(320.))
                        .overflow_y_scroll()
                        .relative()
                        .child(question.detail.clone())
                        .child(
                            Probe::new(
                                message,
                                Role::Text,
                                format!("{} {}", question.title, question.detail),
                            )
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
                    let (owner, confirmation) = &cancel;
                    let _ = owner.update(cx, |this, cx| {
                        this.answer(confirmation, Answer::Cancel, window, cx)
                    });
                    true
                })
                .on_ok(move |_, window, cx| {
                    let (owner, confirmation) = &enter;
                    let answer = (answers.iter())
                        .find(|(_, focus)| focus.is_focused(window))
                        .map_or(on_enter, |((answer, ..), _)| *answer);
                    let _ =
                        owner.update(cx, |this, cx| this.answer(confirmation, answer, window, cx));
                    true
                })
        });
        if let Some(first) = first {
            first.focus(window, cx);
        }
    }

    /// Lets the library finish dismissal before another question can open.
    fn answer(
        &mut self,
        confirmation: &Confirmation,
        answer: Answer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.dialog_open {
            return;
        }
        let outcome = match answer {
            Answer::Cancel => "cancel",
            Answer::Agree => "confirm",
            Answer::Save => "save",
        };
        self.platform.shell_mut().trace_mut().record(
            "dialog.closed",
            format!("{}.{outcome}", confirmation.question().kind),
        );
        match answer {
            Answer::Save => self.platform.save_and_close(confirmation),
            _ => (self.platform).answer_confirmation(confirmation, answer == Answer::Agree),
        }
        let owner = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = owner.update(cx, |this, cx| {
                this.dialog_open = false;
                this.after_change(window, cx);
            });
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, test::TestWindowExt as _};
    use retrowork_platform::{
        ActivationContext, ActivationError, Module, ModuleManifest, ModuleResource, ShutdownWorker,
    };
    use std::{
        cell::RefCell,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
    };

    /// Holds a launch in the interval when shutdown cannot signal its group.
    #[derive(Clone)]
    struct HeldLaunch(Rc<RefCell<Option<ShutdownWorker>>>);

    impl ModuleResource for HeldLaunch {
        fn shutdown(&self) {
            drop(self.begin_shutdown());
        }

        fn begin_shutdown(&self) -> Option<ShutdownWorker> {
            self.0.take()
        }
    }

    impl Module for HeldLaunch {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.launch", "Held launch", semver::Version::new(0, 1, 0))
        }

        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.manage(Rc::new(self.clone()));
            Ok(())
        }
    }

    #[gpui::test]
    fn shutdown_wait_start_failure_cannot_exit_during_a_held_launch(cx: &mut TestAppContext) {
        const LIMIT: Duration = Duration::from_secs(3);
        let launching = Arc::new(AtomicBool::new(true));
        let (release, held) = mpsc::channel();
        let (finished, cleaned) = mpsc::channel();
        let pending = Arc::clone(&launching);
        let worker = std::thread::spawn(move || {
            let _ = held.recv_timeout(3 * LIMIT);
            pending.store(false, Ordering::SeqCst);
            let _ = finished.send(());
        });
        let launch = HeldLaunch(Rc::new(RefCell::new(Some(ShutdownWorker::Process {
            worker,
            launching,
        }))));
        let platform = Platform::builder().module(launch).build();
        let (window, workbench) = open_test_workbench(platform, cx);
        cx.update_window(window, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                // A failed thread spawn drops the shutdown handle and sender
                // captured by its closure, leaving this receiver cancelled.
                drop(workbench.platform.begin_shutdown());
                let (finished, wait) = futures::channel::oneshot::channel();
                drop(finished);
                workbench.watch_shutdown(wait, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        let click_exit = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.click("dialog.quit-error.exit", cx);
            })
            .unwrap();
        };
        let quit = |cx: &mut TestAppContext| {
            workbench.read_with(cx, |this, _| {
                this.platform
                    .shell()
                    .trace()
                    .since(0)
                    .into_iter()
                    .find(|event| event.kind == "workbench.quit")
                    .map(|event| event.detail)
            })
        };
        click_exit(cx);
        assert_eq!(quit(cx), None);
        assert!(workbench.read_with(cx, |this, _| this.dialog_open));
        release.send(()).unwrap();
        cleaned.recv_timeout(LIMIT).unwrap();
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        click_exit(cx);
        assert_eq!(quit(cx).as_deref(), Some("incomplete"));
    }
}
