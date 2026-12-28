//! The choice between restoring and discarding unsaved changes an interrupted
//! session left, and the way to save changes that could not be restored, using
//! the component library's modal and button controls.

use super::*;
use futures::FutureExt as _;
use gpui::component::{
    Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
};
use retrowork_platform::{RecoveryOffer, RefusedDraft};
use std::path::{Path, PathBuf};

impl Workbench {
    /// Lists the documents with recovered changes. Escape restores, and so
    /// does Enter at first, which keeps the work; only the Discard button
    /// deletes it.
    pub(super) fn offer_recovery(
        &mut self,
        offer: RecoveryOffer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dialog_open = true;
        self.leave_menus(window, cx);
        let owner = cx.weak_entity();
        let frame = self.frame.clone();
        self.platform
            .shell_mut()
            .trace_mut()
            .record("dialog.opened", "recovery");
        // The offer can open before automation starts, so the builder, which
        // runs for every frame, reads the flag.
        let buttons = [(false, "Discard"), (true, "Restore")]
            .map(|(restore, label)| (restore, label, cx.focus_handle()));
        let first = buttons[1].2.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let automation = owner
                .upgrade()
                .is_some_and(|this| this.read(cx).automation_enabled);
            let cancel = owner.clone();
            let enter = owner.clone();
            let discard = buttons[0].2.clone();
            let footer =
                DialogFooter::new().children(buttons.clone().map(|(restore, label, focus)| {
                    let owner = owner.clone();
                    let id = if restore {
                        "dialog.recovery.restore"
                    } else {
                        "dialog.recovery.discard"
                    };
                    div()
                        .relative()
                        .child(
                            Button::new(id)
                                .label(label)
                                .small()
                                .track_focus(&focus)
                                .when(restore, |button| button.primary())
                                .on_click(move |_, window, cx| {
                                    let _ = owner.update(cx, |this, cx| {
                                        this.finish_recovery(restore, window, cx)
                                    });
                                }),
                        )
                        .child(Probe::new(id, Role::Button, label).element(&frame))
                }));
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
                .text_size(px(FONT_SIZE))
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
                    false
                })
                .on_ok(move |_, window, cx| {
                    let restore = !discard.is_focused(window);
                    let _ = enter.update(cx, |this, cx| this.finish_recovery(restore, window, cx));
                    false
                })
        });
        first.focus(window, cx);
    }

    /// Closes the dialog, does what was chosen and goes on with what could not be
    /// restored.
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
        self.leave_dialog(window, cx);
    }

    /// Offers to save the recovered changes that could not be restored, once for each.
    /// That is known only after their files were read.
    pub(super) fn offer_new_refusals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let refused = self.platform.refused_drafts();
        let is_new = |draft: &RefusedDraft| !self.offered_drafts.contains(&draft.id);
        if self.dialog_open || !refused.iter().any(is_new) {
            return;
        }
        // Another dialog may be closing in this turn.
        let owner = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = owner.update(cx, |this, cx| this.offer_refused_drafts(window, cx));
        });
    }

    /// Lists the recovered changes that could not be restored, for example because
    /// their path leads to a different file now, each with a button that saves it to a
    /// new file. The list follows the platform, so a draft whose copy failed
    /// returns for another try. Enter and Escape close the dialog; the changes
    /// stay stored.
    fn offer_refused_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let refused = self.platform.refused_drafts();
        if self.dialog_open || refused.is_empty() {
            return;
        }
        (self.offered_drafts).extend(refused.iter().map(|draft| draft.id));
        self.dialog_open = true;
        self.leave_menus(window, cx);
        let owner = cx.weak_entity();
        let frame = self.frame.clone();
        self.platform
            .shell_mut()
            .trace_mut()
            .record("dialog.opened", "recovery.drafts");
        window.open_dialog(cx, move |dialog, _, cx| {
            let (automation, drafts) = owner.upgrade().map_or((false, Vec::new()), |this| {
                let this = this.read(cx);
                (this.automation_enabled, this.platform.refused_drafts())
            });
            let close = owner.clone();
            let cancel = owner.clone();
            let enter = owner.clone();
            let rows = drafts.into_iter().map(|draft| {
                let owner = owner.clone();
                let id = format!("dialog.recovery.draft.save.{}", draft.id);
                let what = format!("{}: {}", draft.resource, draft.reason);
                let button = Button::new(gpui::SharedString::from(id.clone()))
                    .label("Save a copy to a new file…")
                    .small()
                    .on_click(move |_, window, cx| {
                        let draft = draft.clone();
                        let _ =
                            owner.update(cx, |this, cx| this.choose_draft_copy(draft, window, cx));
                    });
                div()
                    .relative()
                    .child(what.clone())
                    .child(
                        Probe::new(
                            id.replace(".save.", "."),
                            Role::Text,
                            what,
                        )
                        .element(&frame),
                    )
                    .child(div().relative().child(button).child(
                        Probe::new(id, Role::Button, "Save a copy to a new file…").element(&frame),
                    ))
            });
            dialog
                .text_size(px(FONT_SIZE))
                .title("Save recovered changes")
                .child("These recovered changes could not be restored. They are kept until you save them to a new file.")
                .children(rows)
                .close_button(false)
                .overlay_closable(false)
                .footer(DialogFooter::new().child(div().relative().child(
                    Button::new("dialog.recovery.drafts.close").label("Close").small().on_click(
                        move |_, window, cx| {
                            let _ = close.update(cx, |this, cx| this.finish_drafts(window, cx));
                        },
                    ),
                ).child(
                    Probe::new("dialog.recovery.drafts.close", Role::Button, "Close")
                        .element(&frame),
                )))
                .when(automation, |dialog| {
                    dialog.child(crate::semantics::frame_marker(&frame))
                })
                .on_cancel(move |_, window, cx| {
                    let _ = cancel.update(cx, |this, cx| this.finish_drafts(window, cx));
                    false
                })
                .on_ok(move |_, window, cx| {
                    let _ = enter.update(cx, |this, cx| this.finish_drafts(window, cx));
                    false
                })
        });
    }

    /// Releases the modal guard as soon as the dialog returns keyboard focus.
    fn finish_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dialog_open {
            return;
        }
        window.close_dialog(cx);
        self.platform
            .shell_mut()
            .trace_mut()
            .record("dialog.closed", "recovery.drafts");
        self.dialog_open = false;
        self.after_change(window, cx);
    }

    /// Asks where to save `draft` and starts writing it there. Cancelling leaves
    /// the draft as it was.
    fn choose_draft_copy(
        &mut self,
        draft: RefusedDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let original = PathBuf::from(&draft.resource);
        let start: super::paths::Prompt<PathBuf> = Box::new(move |cx| {
            let directory = original.parent().unwrap_or(Path::new("."));
            let name = original.file_name().map(|name| name.to_string_lossy());
            let response = cx.prompt_for_new_path(directory, name.as_deref());
            async move {
                response
                    .await
                    .map_err(|error| error.to_string())?
                    .map_err(|error| error.to_string())
            }
            .boxed_local()
        });
        self.prompt_path("save-file", start, window, cx, move |this, path, _, cx| {
            this.platform.save_draft_copy(draft.id, path);
            cx.notify();
        });
    }
}
