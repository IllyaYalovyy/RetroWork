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
        let owner = cx.weak_entity();
        let frame = self.frame.clone();
        let automation = self.automation_enabled;
        window.open_dialog(cx, move |dialog, _, _| {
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
                                    this.leave_dialog(window, cx);
                                    this.exit_now("incomplete", cx);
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
                    false
                })
                .on_ok(move |_, window, cx| {
                    let (owner, confirmation) = &enter;
                    let answer = (answers.iter())
                        .find(|(_, focus)| focus.is_focused(window))
                        .map_or(on_enter, |((answer, ..), _)| *answer);
                    let _ =
                        owner.update(cx, |this, cx| this.answer(confirmation, answer, window, cx));
                    false
                })
        });
        if let Some(first) = first {
            first.focus(window, cx);
        }
    }

    /// Closes the dialog of the question and does what was answered.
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
        self.leave_dialog(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, test::TestWindowExt as _};
    use retrowork_host::place::Place;
    use std::cell::RefCell;

    #[gpui::test]
    fn an_exit_waits_for_a_program_that_is_just_starting(cx: &mut TestAppContext) {
        let starting = Rc::new(RefCell::new(None));
        let held = Rc::clone(&starting);
        let platform = Platform::builder()
            .place(move |works| {
                let place = Place::this_computer(works);
                held.replace(Some(place.hold_program_start()));
                place
            })
            .build();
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
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        assert_eq!(quit(cx), None);
        starting.take();
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert_eq!(quit(cx).as_deref(), Some("incomplete"));
    }
}
