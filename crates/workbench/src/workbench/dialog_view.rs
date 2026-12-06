//! Views that modules show in a modal dialog of the component library
//! instead of a dock.

use super::*;
use gpui::component::{WindowExt as _, button::Button, dialog::DialogFooter};

impl Workbench {
    /// Opens the dialog of `view`, which draws the view's current content on
    /// every frame. Escape and the Close button close it; Enter does not, so
    /// it can submit the view's input field.
    pub(super) fn show_dialog_view(
        &mut self,
        view: ViewId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = (self.platform.contributions().view(&view))
            .map_or_else(|| view.to_string(), |spec| spec.title.clone());
        self.dialog_open = true;
        self.open_menu = None;
        self.platform
            .shell_mut()
            .trace_mut()
            .record("dialog.opened", view.as_str());
        let owner = cx.weak_entity();
        let frame = self.frame.clone();
        window.open_dialog(cx, move |dialog, window, cx| {
            let prefix = format!("view.{view}");
            let content = owner.update(cx, |this, cx| {
                let content = this.platform.view_content(&view)?;
                let compact = matches!(content, ViewContent::InputForm(..));
                let element = this.render_content(
                    prefix.clone(),
                    ViewTarget::View(view.clone()),
                    content,
                    window,
                    cx,
                );
                Some((element, compact))
            });
            let (content, compact) = content.ok().flatten().unzip();
            let compact = compact.unwrap_or_default();
            let automation = owner
                .upgrade()
                .is_some_and(|this| this.read(cx).automation_enabled);
            let close_id = format!("dialog.{view}.close");
            let close = owner.clone();
            let cancel = owner.clone();
            let footer = DialogFooter::new().child(
                div()
                    .relative()
                    .child(Button::new(eid(close_id.clone())).label("Close").on_click(
                        move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = close.update(cx, |this, cx| this.close_dialog_view(window, cx));
                        },
                    ))
                    .child(Probe::new(close_id, Role::Button, "Close").element(&frame)),
            );
            dialog
                .title(title.clone())
                .w(px(if compact { 620. } else { 760. }))
                .margin_top(px(16.))
                .child(
                    div()
                        .when(!compact, |body| body.h(px(600.)))
                        .flex()
                        .flex_col()
                        .children(content),
                )
                .close_button(false)
                .overlay_closable(false)
                .footer(footer)
                .when(automation, |dialog| {
                    dialog.child(crate::semantics::frame_marker(&frame))
                })
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, window, cx| {
                    let _ = cancel.update(cx, |this, cx| this.close_dialog_view(window, cx));
                    true
                })
        });
    }

    /// Tells the platform the dialog closed and lets the library finish
    /// dismissal before another dialog can open.
    pub(super) fn close_dialog_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dialog_open {
            return;
        }
        self.platform.close_dialog();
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
