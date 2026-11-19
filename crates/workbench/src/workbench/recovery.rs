//! The choice between restoring and discarding unsaved changes an interrupted
//! session left, using the component library's modal and button controls.

use super::*;
use gpui::component::{WindowExt as _, button::Button, dialog::DialogFooter};
use retrowork_platform::RecoveryOffer;

impl Workbench {
    /// Lists the documents with recovered changes. Enter and Escape both
    /// restore, which keeps the work; only the Discard button deletes it.
    pub(super) fn offer_recovery(
        &mut self,
        offer: RecoveryOffer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dialog_open = true;
        self.open_menu = None;
        let owner = cx.weak_entity();
        let frame = self.frame.clone();
        self.platform
            .shell_mut()
            .trace_mut()
            .record("dialog.opened", "recovery");
        // The offer can open before automation starts, so the builder, which
        // runs for every frame, reads the flag.
        window.open_dialog(cx, move |dialog, _, cx| {
            let automation = owner
                .upgrade()
                .is_some_and(|this| this.read(cx).automation_enabled);
            let cancel = owner.clone();
            let enter = owner.clone();
            let footer = DialogFooter::new().children(
                [(false, "Discard"), (true, "Restore")].map(|(restore, label)| {
                    let owner = owner.clone();
                    let id = if restore {
                        "dialog.recovery.restore"
                    } else {
                        "dialog.recovery.discard"
                    };
                    div()
                        .relative()
                        .child(Button::new(id).label(label).on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = owner.update(cx, |this, cx| {
                                this.finish_recovery(restore, window, cx)
                            });
                        }))
                        .child(Probe::new(id, Role::Button, label).element(&frame))
                }),
            );
            let documents = offer.documents.iter().enumerate().map(|(index, resource)| {
                div().relative().child(resource.clone()).child(
                    Probe::new(
                        format!("dialog.recovery.document.{index}"),
                        Role::Text,
                        resource.clone(),
                    )
                    .element(&frame),
                )
            });
            dialog
                .title("Restore unsaved changes?")
                .child("RetroWork stopped before these documents were saved:")
                .children(documents)
                .child(
                    "Restore opens them with the changes unsaved. Discard deletes the changes; the files stay as they are.",
                )
                .close_button(false)
                .overlay_closable(false)
                .footer(footer)
                .when(automation, |dialog| {
                    dialog.child(crate::semantics::frame_marker(&frame))
                })
                .on_cancel(move |_, window, cx| {
                    let _ = cancel.update(cx, |this, cx| this.finish_recovery(true, window, cx));
                    true
                })
                .on_ok(move |_, window, cx| {
                    let _ = enter.update(cx, |this, cx| this.finish_recovery(true, window, cx));
                    true
                })
        });
    }

    /// Lets the library finish dismissal before another dialog can open.
    fn finish_recovery(&mut self, restore: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dialog_open {
            return;
        }
        self.platform.shell_mut().trace_mut().record(
            "dialog.closed",
            if restore {
                "recovery.restore"
            } else {
                "recovery.discard"
            },
        );
        self.platform.answer_recovery(restore);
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
