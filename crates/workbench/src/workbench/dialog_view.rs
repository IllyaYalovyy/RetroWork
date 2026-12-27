//! Views that modules show in a modal dialog of the component library
//! instead of a dock.

use super::*;
use gpui::component::{Sizable as _, WindowExt as _, button::Button, dialog::DialogFooter};

/// The height of a dialog that does not follow its content.
const HEIGHT: f32 = 600.;

/// How much of the window's height a dialog needs around its content.
const AROUND: f32 = 160.;

/// The width of a dialog for `content`, and its height unless it is as high as
/// that.
fn dialog_size(content: &ViewContent) -> (f32, Option<f32>) {
    match content {
        ViewContent::InputForm(..) => (620., None),
        ViewContent::TreeForm(..) => (920., Some(HEIGHT)),
        ViewContent::Text(text) => {
            let rows = text.lines.len() + text.unfinished.len() + 2;
            (560., Some((rows as f32 * ROW_HEIGHT).min(HEIGHT)))
        }
        _ => (760., Some(HEIGHT)),
    }
}

impl Workbench {
    /// Opens the dialog of `view`, which draws the view's current content on
    /// every frame. Escape and the Close button close it, unless a form in it
    /// has a text that the view refuses. Enter only closes it on that button, so
    /// it can submit the view's input field.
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
                let size = dialog_size(&content);
                let element = this.render_content(
                    prefix.clone(),
                    ViewTarget::View(view.clone()),
                    content,
                    window,
                    cx,
                );
                Some((element, size))
            });
            let (content, size) = content.ok().flatten().unzip();
            let (width, height) = size.unwrap_or((760., Some(HEIGHT)));
            let fits = window.viewport_size().height - px(AROUND);
            let automation = owner
                .upgrade()
                .is_some_and(|this| this.read(cx).automation_enabled);
            let close_id = format!("dialog.{view}.close");
            let leave = Rc::new({
                let (owner, view) = (owner.clone(), view.clone());
                move |window: &mut Window, cx: &mut App| {
                    let _ = owner.update(cx, |this, cx| {
                        if this.send_texts(&ViewTarget::View(view.clone()), window, cx) {
                            this.close_dialog_view(window, cx);
                        }
                    });
                }
            });
            let [close, cancel, enter] = [(); 3].map(|()| Rc::clone(&leave));
            let button = Button::new(eid(close_id.clone()))
                .label("Close")
                .small()
                .track_focus(&close_button)
                .on_click(move |_, window, cx| close(window, cx));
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
                .w(px(width))
                .margin_top(px(16.))
                .child(
                    div()
                        .when_some(height, |body, height| body.h(px(height).min(fits)))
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
                    if close_button.is_focused(window) {
                        enter(window, cx);
                    }
                    false
                })
                .on_cancel(move |_, window, cx| {
                    cancel(window, cx);
                    false
                })
        });
    }

    /// Closes the dialog and the view in it, if there is one.
    pub(super) fn close_dialog_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dialog_open {
            return;
        }
        self.dialog_view = false;
        let shell = self.platform.shell();
        if let Some(view) = shell.active_view(ViewLocation::Dialog).cloned() {
            self.forget_form(&view);
        }
        self.platform.close_dialog();
        self.leave_dialog(window, cx);
    }

    /// Closes the dialog, which gives the keyboard back to what had it at once. The
    /// library would take a moment for that. Another dialog can open in the next frame.
    pub(super) fn leave_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.close_dialog(cx);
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
