//! Confirmation questions using the component library's modal and button controls.

use super::*;
use gpui::component::{WindowExt as _, button::Button, dialog::DialogFooter};
use retrowork_platform::Confirmation;

impl Workbench {
    /// Holds the window open until the user acknowledges a shutdown failure.
    pub(super) fn show_quit_error(
        &mut self,
        error: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dialog_open = true;
        self.open_menu = None;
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
                            .on_click(move |_, window, cx| {
                                let _ = owner.update(cx, |this, cx| {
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

    /// Puts a question to the user. Cancel, Escape and Enter
    /// all refuse it; only its button agrees.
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
        self.open_menu = None;
        let owner = cx.weak_entity();
        let frame = self.frame.clone();
        let automation = self.automation_enabled;
        self.platform
            .shell_mut()
            .trace_mut()
            .record("dialog.opened", question.kind);
        window.open_dialog(cx, move |dialog, _, _| {
            let [cancel, enter] = [(); 2].map(|()| (owner.clone(), Rc::clone(&confirmation)));
            let footer = DialogFooter::new().children(
                [
                    (false, "cancel", "Cancel"),
                    (true, "confirm", question.agree),
                ]
                .map(|(agreed, part, label)| {
                    let (owner, confirmation) = (owner.clone(), Rc::clone(&confirmation));
                    let id = format!("dialog.{}.{part}", question.kind);
                    let button = Button::new(SharedString::from(id.clone()))
                        .label(label)
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = owner.update(cx, |this, cx| {
                                this.answer(&confirmation, agreed, window, cx)
                            });
                        });
                    div()
                        .relative()
                        .child(button)
                        .child(Probe::new(id, Role::Button, label).element(&frame))
                }),
            );
            let message = format!("dialog.{}.message", question.kind);
            dialog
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
                    let _ =
                        owner.update(cx, |this, cx| this.answer(confirmation, false, window, cx));
                    true
                })
                .on_ok(move |_, window, cx| {
                    let (owner, confirmation) = &enter;
                    let _ =
                        owner.update(cx, |this, cx| this.answer(confirmation, false, window, cx));
                    true
                })
        });
    }

    /// Lets the library finish dismissal before another question can open.
    fn answer(
        &mut self,
        confirmation: &Confirmation,
        agreed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.dialog_open {
            return;
        }
        let outcome = if agreed { "confirm" } else { "cancel" };
        self.platform.shell_mut().trace_mut().record(
            "dialog.closed",
            format!("{}.{outcome}", confirmation.question().kind),
        );
        self.platform.answer_confirmation(confirmation, agreed);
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
