//! Workbench layout and chrome.

use super::*;
use gpui::component::{
    ActiveTheme as _, Disableable as _, ElementExt as _, Size,
    button::{Button, ButtonVariants as _},
    menu::DropdownMenu as _,
    progress::Progress,
    spinner::Spinner,
};
use gpui::{
    ModifiersChangedEvent,
    assets::IconName,
    base::actions::{SelectLeft, SelectRight},
    component::Icon,
};
use retrowork_platform::{Choice, Severity};
mod carry;
mod components;
mod content;
mod docks;
mod form;
mod groups;
mod markdown;
mod status;
mod tables;
mod text;
mod toolbar;
mod tree;
pub(super) use carry::CarriedTitle;
pub(super) use components::{ComponentTable, bind_keys as bind_table_keys};
pub(super) use docks::ShownDocks;
pub(super) use form::Forms;
pub(super) use groups::DocumentView;
pub(super) use markdown::ShownMarkdown;
pub(super) use status::ShownMessage;
pub(super) use text::ShownText;
pub(super) use toolbar::icon_named;
pub(super) use tree::DrawnTree;

/// How strongly a button is drawn whose command cannot run now.
pub(super) const DISABLED: f32 = 0.4;

impl Workbench {
    /// A tab titled `title`. `detail`, such as the folder that tells two files
    /// of the same name apart, is shown after the title and is the value of its
    /// semantic node. A `selected` tab that is not `emphasized` is in front of
    /// a group that does not have the focus.
    fn tab(
        &self,
        element_id: String,
        title: &str,
        detail: Option<String>,
        selected: bool,
        emphasized: bool,
    ) -> Stateful<Div> {
        div()
            .id(eid(element_id.clone()))
            .relative()
            .h_full()
            .flex_none()
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .border_r_1()
            .border_color(border())
            .map(|this| {
                if selected {
                    this.bg(surface()).child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .h(px(2.))
                            .bg(if emphasized { accent() } else { border() }),
                    )
                } else {
                    this.bg(chrome_dark())
                        .text_color(text_muted())
                        .hover(|style| style.bg(hover()))
                }
            })
            .child(title.to_owned())
            .children((detail.clone()).map(|detail| div().text_color(text_muted()).child(detail)))
            .child({
                let probe = Probe::new(element_id, Role::Tab, title).selected(selected);
                match detail {
                    Some(detail) => probe.value(detail),
                    None => probe,
                }
                .element(&self.frame)
            })
    }

    /// A small button that shows `icon` and says in its tooltip what it does.
    /// The keyboard stays where it is.
    pub(super) fn icon_button(
        &self,
        id: String,
        icon: IconName,
        tip: impl Into<String>,
        cx: &Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let tip = tip.into();
        (self.small_button(id.clone(), tip.clone(), cx, act))
            .size(px(20.))
            .child(Icon::new(icon).size(px(14.)))
            .child(Probe::new(id, Role::Button, tip).element(&self.frame))
    }

    /// A small button without a face yet, with a tooltip.
    fn small_button(
        &self,
        id: String,
        tip: String,
        cx: &Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        div()
            .id(eid(id.clone()))
            .relative()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(3.))
            .text_color(text_muted())
            .hover(|style| style.bg(hover()).text_color(text()))
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener({
                let id = id.clone();
                move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.activated(&id);
                    act(this, window, cx);
                    cx.notify();
                }
            }))
            .tooltip(probed_tooltip(tip, format!("{id}.tooltip"), &self.frame))
    }

    /// A small button that shows `words`, with a tooltip. It is disabled for `reason`.
    pub(super) fn word_button(
        &self,
        id: String,
        words: String,
        tip: String,
        reason: Option<String>,
        cx: &Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        (self.small_button(id.clone(), tip, cx, act))
            .h(px(20.))
            .px_1p5()
            .whitespace_nowrap()
            .child(words.clone())
            .child(
                Probe::new(id, Role::Button, words)
                    .disabled_reason(reason)
                    .element(&self.frame),
            )
    }

    /// The row of tabs named `key`. Tabs keep their width; what does not fit
    /// scrolls sideways with the mouse wheel. `selected` is the position and
    /// element id of the selected tab, which is scrolled into view when one of
    /// them or the width of the row changes, so that a restored, moved or
    /// keyboard-selected tab can be seen, also after the editor was split.
    fn tab_strip(&mut self, key: &str, selected: Option<(usize, &str)>) -> Stateful<Div> {
        let strip = self.tab_strips.entry(key.to_owned()).or_default();
        let width = strip.scroll.bounds().size.width;
        let selected = selected.map(|(position, id)| (position, id.to_owned(), width));
        if let Some((position, ..)) = selected
            && strip.shown != selected
        {
            strip.scroll.scroll_to_item(position);
            strip.shown = selected;
        }
        div()
            .id(eid(format!("tabs.{key}")))
            .track_scroll(&strip.scroll)
            .overflow_x_scroll()
            .h(px(TAB_STRIP_HEIGHT))
            .flex_none()
            .flex()
            .bg(chrome())
            .border_b_1()
            .border_color(border())
    }

    pub(super) fn hint(&self, prefix: &str, text: &str) -> AnyElement {
        div()
            .relative()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .text_color(text_muted())
            // Wraps in a narrow dock instead of running into its neighbour.
            .child(
                div()
                    .max_w_full()
                    .px_2()
                    .text_center()
                    .child(text.to_owned()),
            )
            .child(Probe::new(format!("{prefix}.empty"), Role::Text, text).element(&self.frame))
            .into_any_element()
    }
}

/// How wide a tooltip can be before its text continues on another line.
const TOOLTIP_WIDTH: f32 = 640.;
/// Room left beside a tooltip for its padding and border.
const TOOLTIP_MARGIN: f32 = 32.;

/// A tooltip that shows `text`, wrapped, and records it as element `id`
/// while it is drawn, so tests see it only when a user would.
pub(super) fn probed_tooltip(
    text: String,
    id: impl Into<String>,
    frame: &SharedFrame,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let id = id.into();
    let frame = Rc::clone(frame);
    move |window, cx| {
        let (text, id, frame) = (text.clone(), id.clone(), frame.clone());
        Tooltip::element(move |window, _| {
            // GPUI moves a tooltip back into the window but does not narrow
            // it, so a wide one would be cut off in a narrow window.
            let fits = window.viewport_size().width - px(TOOLTIP_MARGIN);
            div()
                .relative()
                .max_w(px(TOOLTIP_WIDTH).min(fits))
                .whitespace_normal()
                .child(text.clone())
                .child(Probe::new(id.clone(), Role::Text, text.clone()).element(&frame))
        })
        .build(window, cx)
    }
}

/// `text` with each absolute path of two or more parts shortened to its
/// last part, such as `/home/me/app/src/main.rs:5:9` to `main.rs:5:9`, so
/// directories do not crowd out what a status line says. Callers show the
/// whole text on hover.
pub(super) fn compact_paths(text: &str) -> std::borrow::Cow<'_, str> {
    let mut shown = String::new();
    let mut changed = false;
    for word in text.split_inclusive(char::is_whitespace) {
        let body = word.trim_end_matches(char::is_whitespace);
        let rest = body.trim_start_matches(['(', '[', '`', '\'', '"']);
        let lead = &body[..body.len() - rest.len()];
        let parts = rest
            .strip_prefix('/')
            .map(|path| path.trim_end_matches('/'));
        match parts.and_then(|path| path.rsplit_once('/')) {
            Some((_, last)) if !last.is_empty() => {
                shown.push_str(lead);
                shown.push_str(last);
                shown.push_str(&word[body.len()..]);
                changed = true;
            }
            _ => shown.push_str(word),
        }
    }
    if changed { shown.into() } else { text.into() }
}

/// An icon whose shape tells an error from a warning, so the two differ
/// without color. Its probe `id` is labelled with the severity. Notes have
/// no mark.
pub(super) fn severity_mark(severity: Severity, id: String, frame: &SharedFrame) -> Option<Div> {
    let icon = match severity {
        Severity::Error => IconName::CircleX,
        Severity::Warning => IconName::TriangleAlert,
        Severity::Note => return None,
    };
    Some(
        div()
            .relative()
            .flex_none()
            .text_color(theme::tone(severity.tone()))
            .child(Icon::new(icon).size(px(14.)))
            .child(Probe::new(id, Role::Text, severity.label()).element(frame)),
    )
}

impl Focusable for Workbench {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workbench {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let watched = Watched::start("Drawing the window");
        use_theme(cx);
        self.report_focused_text(window, cx);
        self.follow_message(cx);
        self.refresh_menu(window, cx);
        self.end_left_search(window, cx);
        {
            let mut frame = self.frame.borrow_mut();
            frame.frame += 1;
            frame.nodes.clear();
            frame.trace_seq = self.platform.shell().trace().last_seq();
            frame.marker = None;
            frame.expected.clear();
        }

        let shown = self.shown_docks();
        if shown != self.seen_docks {
            // A command or a restart changed which docks are shown or their
            // sizes: panels measured for the old ones must start again.
            self.seen_docks = shown;
            self.dock_epoch += 1;
        }
        let docks = self.render_docks(window, cx);
        let dock_height = self.dock_height;
        let workbench = cx.weak_entity();
        let dock_area = div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(docks)
            .child(
                Probe::new("dock.area", Role::Dock, "Dock and document area").element(&self.frame),
            )
            .on_prepaint(move |bounds, window, cx| {
                let height = bounds.size.height;
                if dock_height != Some(height) {
                    // The toolbar can wrap. Rebuild the panel ranges after layout
                    // without treating the reflow as a user resize.
                    let workbench = workbench.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = workbench.update(cx, |this, cx| {
                            if this.dock_height != Some(height) {
                                this.dock_height = Some(height);
                                this.dock_epoch += 1;
                                cx.notify();
                            }
                        });
                    });
                }
            });

        div()
            .id("workbench")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::on_run_command))
            .on_action(cx.listener(Self::on_show_context_menu))
            .on_action(cx.listener(Self::on_open_menu))
            .on_action(cx.listener(|this, _: &SelectLeft, window, cx| {
                this.step_menu(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectRight, window, cx| {
                this.step_menu(true, window, cx);
            }))
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                this.follow_modifiers(event.modifiers, cx);
            }))
            // Record every pointer press the window receives, before any
            // element handles it and regardless of what is under the pointer,
            // so the trace shows which input led to which command. (Key input
            // is recorded by the keystroke interceptor installed in `new`.)
            .child(
                canvas(|_, _, _| {}, {
                    let this = cx.weak_entity();
                    move |_, _, window, _| {
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture {
                                let _ = this.update(cx, |this, _| {
                                    this.types = false;
                                    this.tree_keeps_keyboard = false;
                                    this.platform.shell_mut().trace_mut().record(
                                        "ui.mouse_down",
                                        format!(
                                            "{:.0},{:.0}",
                                            f32::from(event.position.x),
                                            f32::from(event.position.y)
                                        ),
                                    );
                                });
                            }
                        });
                    }
                })
                .absolute()
                .size_0(),
            )
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(chrome())
            .text_color(text())
            .text_size(px(FONT_SIZE))
            .child(self.render_menu_bar(cx))
            .child(self.render_toolbar(cx))
            .child(dock_area)
            .child(self.render_status_bar(cx))
            .children(self.render_menu())
            .children(self.render_source_choices(window, cx))
            .children(self.render_passing())
            // Painted last, so the work on the frame ends here.
            .child(
                canvas(|_, _, _| {}, move |_, (), _, _| drop(watched))
                    .absolute()
                    .size_0(),
            )
            .when(self.automation_enabled, |element| {
                element.child(crate::semantics::frame_marker(&self.frame))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_paths_are_shortened_to_their_last_part() {
        assert_eq!(
            compact_paths("Skipped /home/me/app/src/main.rs:5:9: it is gone"),
            "Skipped main.rs:5:9: it is gone"
        );
        assert_eq!(
            compact_paths("Cannot save as /home/me/app/main.rs: it is open in another document"),
            "Cannot save as main.rs: it is open in another document"
        );
        assert_eq!(
            compact_paths("Opening project /home/me/checkouts/verify-alpha…"),
            "Opening project verify-alpha…"
        );
        assert_eq!(compact_paths("Renamed (`/a/b/c.rs`)"), "Renamed (`c.rs`)");
        for unchanged in [
            "Building 3/10",
            "src/lib.rs:3:5",
            "/tmp",
            "https://x/y",
            "a / b",
        ] {
            assert_eq!(compact_paths(unchanged), unchanged);
        }
    }
}
