//! Renders a source choice list without taking focus from the editor.

use super::*;
use gpui::{anchored, component::list::ListItem, deferred};
use retrowork_platform::SourceChoiceEvent;

const VISIBLE_ROWS: usize = 8;

impl Workbench {
    /// Lets the owning plugin update or close its list after an editor change.
    pub(super) fn refresh_source_choices(&mut self) {
        let shell = self.platform.shell();
        let Some(shown) = shell.source_choices() else {
            return;
        };
        let current = shell.active_document().is_some_and(|document| {
            document
                .provider
                .analysis_session()
                .is_some_and(|session| shown.matches_session(document.id, &session))
        });
        if !current {
            let target = ViewTarget::View(shown.owner.clone());
            let _ = self
                .platform
                .view_event(&target, SourceChoiceEvent::Refresh.into());
        }
    }

    pub(super) fn source_choice_key(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = &key.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform || modifiers.shift {
            return;
        }
        let Some(shown) = self.platform.shell().source_choices() else {
            return;
        };
        if key.key != "escape"
            && !self
                .source_editors
                .get(&shown.document)
                .is_some_and(|editor| editor.input.read(cx).focus_handle(cx).is_focused(window))
        {
            return;
        }
        let event = match key.key.as_str() {
            "escape" => Some(SourceChoiceEvent::Dismiss),
            "up" if !shown.rows.is_empty() => Some(SourceChoiceEvent::Move(false)),
            "down" if !shown.rows.is_empty() => Some(SourceChoiceEvent::Move(true)),
            "enter" | "tab" if shown.selected.is_some() => {
                shown.selected.map(|row| SourceChoiceEvent::Accept {
                    presentation: shown.presentation,
                    row,
                })
            }
            "enter" | "tab" if shown.applying => None,
            _ => return,
        };
        let target = ViewTarget::View(shown.owner.clone());
        if let Some(event) = event {
            self.view_event(&target, event.into(), window, cx);
        }
        // Keep the buffer stable while the selected item is resolving.
        cx.stop_propagation();
    }

    pub(super) fn render_source_choices(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shown = self.platform.shell().source_choices()?;
        let presentation = shown.presentation;
        let close = cx.listener(move |this, _: &MouseDownEvent, window, cx| {
            if let Some(shown) = this.platform.shell().source_choices()
                && shown.presentation == presentation
            {
                let target = ViewTarget::View(shown.owner.clone());
                this.view_event(&target, SourceChoiceEvent::Dismiss.into(), window, cx);
            }
        });
        let bounds = self.source_editors.get(&shown.document).and_then(|editor| {
            let state = editor.input.read(cx);
            let caret = state.cursor();
            state.range_to_bounds(&(caret..caret))
        });
        let Some(bounds) = bounds.filter(|_| !shown.rows.is_empty()) else {
            return Some(
                div()
                    .absolute()
                    .size_0()
                    .on_mouse_down_out(close)
                    .into_any_element(),
            );
        };

        let first = shown.selected.unwrap_or(0).saturating_sub(VISIBLE_ROWS - 1);
        let popup = div()
            .relative()
            .occlude()
            .w(px(346.))
            .p(px(3.))
            .border_1()
            .border_color(border())
            .rounded_md()
            .shadow_md()
            .bg(chrome())
            .on_mouse_down_out(close)
            .child(Probe::new("source.choices", Role::Menu, "Completion").element(&self.frame))
            .children(
                shown
                    .rows
                    .iter()
                    .enumerate()
                    .skip(first)
                    .take(VISIBLE_ROWS)
                    .map(|(row, label)| {
                        let id = format!("source.choices.row.{row}");
                        let label = label.clone();
                        let active = shown.selected == Some(row);
                        let frame = self.frame.clone();
                        let this = cx.weak_entity();
                        let target = ViewTarget::View(shown.owner.clone());
                        ListItem::new(id.clone())
                            .accessibility_label(label.clone())
                            .selected(active)
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .truncate()
                                    .child(label.clone())
                                    .child(
                                        Probe::new(id.clone(), Role::MenuItem, label)
                                            .selected(active)
                                            .element(&frame),
                                    ),
                            )
                            .on_click(move |_, window, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.activated(&id);
                                    this.view_event(
                                        &target,
                                        SourceChoiceEvent::Accept { presentation, row }.into(),
                                        window,
                                        cx,
                                    );
                                });
                            })
                    }),
            );
        Some(
            deferred(
                anchored()
                    .attach(bounds, gpui::Anchor::BottomLeft)
                    .snap_to_window_with_margin(px(8.))
                    .child(popup),
            )
            .with_priority(gpui::base::POPUP_PRIORITY)
            .into_any_element(),
        )
    }
}
