//! Views that modules show in a modal dialog of the component library
//! instead of a dock.

use super::*;
use gpui::component::{Sizable as _, WindowExt as _, button::Button, dialog::DialogFooter};

impl Workbench {
    /// Opens the dialog of `view`, which draws the view's current content on
    /// every frame. Escape and the Close button close it; Enter only does on
    /// that button, so it can submit the view's input field.
    pub(super) fn show_dialog_view(
        &mut self,
        view: ViewId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ViewContent::Chooser(_)) = self.platform.view_content(&view) {
            return self.show_chooser(view, window, cx);
        }
        let title = (self.platform.contributions().view(&view))
            .map_or_else(|| view.to_string(), |spec| spec.title.clone());
        self.dialog_open = true;
        self.dialog_view = true;
        self.leave_menus(window, cx);
        self.platform
            .shell_mut()
            .trace_mut()
            .record("dialog.opened", view.as_str());
        let owner = cx.weak_entity();
        let frame = self.frame.clone();
        let close_button = cx.focus_handle();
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
            let [close, cancel, enter] = [(); 3].map(|()| owner.clone());
            let button = Button::new(eid(close_id.clone()))
                .label("Close")
                .small()
                .track_focus(&close_button)
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    let _ = close.update(cx, |this, cx| this.close_dialog_view(window, cx));
                });
            let footer = DialogFooter::new().child(
                div()
                    .relative()
                    .child(button)
                    .child(Probe::new(close_id, Role::Button, "Close").element(&frame)),
            );
            let close_button = close_button.clone();
            dialog
                .text_size(px(FONT_SIZE))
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
                .on_ok(move |_, window, cx| {
                    let closes = close_button.is_focused(window);
                    if closes {
                        let _ = enter.update(cx, |this, cx| this.close_dialog_view(window, cx));
                    }
                    closes
                })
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
        self.dialog_view = false;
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
