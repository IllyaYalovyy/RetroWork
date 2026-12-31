//! Draws the names and changes offered at the caret, with what is known about
//! the highlighted one beside them. The editor keeps the keyboard.

use super::{palette::marked, *};
use gpui::{
    Bounds, ScrollStrategy, Size, anchored,
    component::{ActiveTheme as _, list::ListItem, scroll::ScrollableElement as _},
    deferred, size,
};
use retrowork_platform::{SourceChoice, SourceChoiceEvent, SourceChoices};

const ROW: f32 = 22.;
/// Rows that are visible at once.
const ROWS: usize = 12;
const LIST_WIDTH: f32 = 480.;
const ABOUT_WIDTH: f32 = 400.;
/// The text beside the list is as tall as a full list.
const ABOUT_HEIGHT: f32 = ROWS as f32 * ROW + 2. * EDGE;
/// The border and the padding around the rows.
const EDGE: f32 = 4.;
/// Distance from the edges of the window, and between the two boxes.
const MARGIN: f32 = 6.;
/// The text beside the list is left out where less room than this is left.
const LEAST_WIDTH: f32 = 180.;

/// Where the list goes, and the text beside it if there is room for it.
#[derive(Debug, PartialEq)]
struct Places {
    list: Bounds<Pixels>,
    about: Option<Bounds<Pixels>>,
}

impl Places {
    /// Places for a list of `rows` below `name`, or above it if there is more
    /// room, in a window of the size `window`.
    fn around(name: Bounds<Pixels>, window: Size<Pixels>, rows: usize) -> Self {
        let height = px(rows.clamp(1, ROWS) as f32 * ROW + 2. * EDGE);
        let tallest = height.max(px(ABOUT_HEIGHT));
        let room_below = window.height - name.bottom();
        let above = room_below < tallest && name.top() > room_below;
        let top = |height: Pixels| {
            if above {
                (name.top() - height).max(px(0.))
            } else {
                name.bottom()
            }
        };
        let margin = px(MARGIN);
        let width = px(LIST_WIDTH).min(window.width - margin * 2.);
        let left = (name.left().min(window.width - width - margin)).max(margin);
        let list = Bounds::new(gpui::point(left, top(height)), size(width, height));
        let room_right = window.width - list.right() - margin * 2.;
        let room_left = left - margin * 2.;
        let on_right = room_right >= px(ABOUT_WIDTH) || room_right >= room_left;
        let width = px(ABOUT_WIDTH).min(if on_right { room_right } else { room_left });
        let left = if on_right {
            list.right() + margin
        } else {
            left - margin - width
        };
        let about = Bounds::new(
            gpui::point(left, top(px(ABOUT_HEIGHT))),
            size(width, px(ABOUT_HEIGHT)),
        );
        Self {
            list,
            about: (width >= px(LEAST_WIDTH)).then_some(about),
        }
    }
}

/// A box that floats at `place` above the workbench.
fn floating(
    place: Bounds<Pixels>,
    content: impl IntoIterator<Item = AnyElement>,
) -> gpui::Anchored {
    anchored().position(place.origin).child(
        div()
            .relative()
            .occlude()
            .w(place.size.width)
            .h(place.size.height)
            .p(px(EDGE - 1.))
            .border_1()
            .border_color(border())
            .rounded_md()
            .shadow_md()
            .bg(chrome())
            .children(content),
    )
}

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
        let page = ROWS as isize - 1;
        let event = match key.key.as_str() {
            "escape" => Some(SourceChoiceEvent::Dismiss),
            "up" if !shown.rows.is_empty() => Some(SourceChoiceEvent::Move(-1)),
            "down" if !shown.rows.is_empty() => Some(SourceChoiceEvent::Move(1)),
            "pageup" if !shown.rows.is_empty() => Some(SourceChoiceEvent::Move(-page)),
            "pagedown" if !shown.rows.is_empty() => Some(SourceChoiceEvent::Move(page)),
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

    pub(super) fn render_source_choices(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let shown = self.platform.shell().source_choices()?;
        let presentation = shown.presentation;
        let count = shown.rows.len();
        let name = (self.source_editors.get(&shown.document)).and_then(|editor| {
            let state = editor.input.read(cx);
            (shown.start.into_iter().chain([state.cursor()]))
                .find_map(|offset| state.range_to_bounds(&(offset..offset)))
        });
        let mut places = (name.filter(|_| count > 0 || !shown.empty_hint.is_empty()))
            .map(|name| Places::around(name, window.viewport_size(), count));
        if let Some(places) = &mut places
            && (count == 0 || shown.description.is_empty())
        {
            places.about = None;
        }
        let boxes: Vec<_> = (places.iter())
            .flat_map(|places| [Some(places.list), places.about])
            .flatten()
            .collect();
        let close = cx.listener(move |this, press: &MouseDownEvent, window, cx| {
            if !boxes.iter().any(|place| place.contains(&press.position))
                && let Some(shown) = this.platform.shell().source_choices()
                && shown.presentation == presentation
            {
                let target = ViewTarget::View(shown.owner.clone());
                this.view_event(&target, SourceChoiceEvent::Dismiss.into(), window, cx);
            }
        });
        let layer = div().absolute().size_0().on_mouse_down_out(close);
        let Some(places) = places else {
            return Some(layer.into_any_element());
        };
        let probe = Probe::new("source.choices", Role::Menu, shown.title);
        let description = Rc::clone(&shown.description);
        let owner = ViewTarget::View(shown.owner.clone());
        let rows = if count == 0 {
            self.hint("source.choices", &shown.empty_hint)
        } else {
            self.choice_list(cx)
        };
        let list = floating(
            places.list,
            [rows, probe.element(&self.frame).into_any_element()],
        );
        let about = places.about.map(|place| {
            let text = self.markdown_body("source.choices".into(), owner, &description, cx);
            floating(place, [text])
        });
        Some(
            deferred(layer.child(list).children(about))
                .with_priority(gpui::base::POPUP_PRIORITY)
                .into_any_element(),
        )
    }

    /// The rows, scrolled to the highlighted one when it changes.
    fn choice_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let shown = (self.platform.shell().source_choices()).expect("choices are shown");
        let highlighted = (shown.presentation, shown.selected);
        let count = shown.rows.len();
        let previous = self.source_choices_scroll.take();
        let handle = (previous.as_ref())
            .filter(|((presentation, _), _)| *presentation == highlighted.0)
            .map(|(_, handle)| handle.clone())
            .unwrap_or_default();
        if previous.is_none_or(|(before, _)| before != highlighted)
            && let Some(row) = highlighted.1
        {
            handle.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        self.source_choices_scroll = Some((highlighted, handle.clone()));
        div()
            .relative()
            .size_full()
            .child(
                uniform_list(
                    "source-choices",
                    count,
                    cx.processor(|this: &mut Self, range: Range<usize>, _, cx| {
                        this.choice_rows(range, cx)
                    }),
                )
                .track_scroll(&handle)
                .size_full(),
            )
            .vertical_scrollbar(&handle)
            .into_any_element()
    }

    fn choice_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(shown) = self.platform.shell().source_choices() else {
            return Vec::new();
        };
        (range.filter_map(|row| Some((row, shown.rows.get(row)?))))
            .map(|(row, choice)| self.choice_row(shown, row, choice, cx))
            .collect()
    }

    fn choice_row(
        &self,
        shown: &SourceChoices,
        row: usize,
        choice: &SourceChoice,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("source.choices.row.{row}");
        let presentation = shown.presentation;
        let active = shown.selected == Some(row);
        let target = ViewTarget::View(shown.owner.clone());
        let icon = choice.kind.map(|kind| {
            let color = crate::views::name_color(kind, cx);
            crate::views::row_icon(retrowork_platform::RowKind::Name(kind))
                .flex_none()
                .text_color(color.unwrap_or(text_muted().into()))
        });
        // Names read as in the editor, other choices as in a menu.
        let font = (choice.kind.is_some()).then(|| cx.theme().mono_font_family.clone());
        let aside = |text: &str| {
            div()
                .min_w_0()
                .truncate()
                .text_color(text_muted())
                .child(text.to_owned())
        };
        let detail = (!choice.detail.is_empty()).then(|| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .justify_end()
                .child(aside(&choice.detail))
        });
        let probe = Probe::new(id.clone(), Role::MenuItem, choice.label.clone())
            .value(choice.detail.clone())
            .disabled_reason(choice.unavailable.then(|| choice.detail.clone()))
            .selected(active);
        ListItem::new(id.clone())
            .w_full()
            .h(px(ROW))
            .py_0()
            .px_1()
            .text_size(px(FONT_SIZE))
            .accessibility_label(choice.label.clone())
            .selected(active)
            .child(
                div()
                    .relative()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .children(icon)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_3()
                            .when_some(font, |line, font| line.font_family(font))
                            .child(
                                div()
                                    .flex_none()
                                    .max_w(gpui::relative(0.7))
                                    .flex()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .flex_none()
                                            .max_w_full()
                                            .truncate()
                                            .when(choice.deprecated, |name| name.line_through())
                                            .when(choice.deprecated || choice.unavailable, |name| {
                                                name.text_color(text_muted())
                                            })
                                            .child(marked(&choice.label, &choice.letters)),
                                    )
                                    .when(!choice.note.is_empty(), |name| {
                                        name.child(aside(&choice.note))
                                    }),
                            )
                            .children(detail),
                    )
                    .child(probe.element(&self.frame)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.activated(&id);
                let accept = SourceChoiceEvent::Accept { presentation, row };
                this.view_event(&target, accept.into(), window, cx);
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(left: f32, top: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(gpui::point(px(left), px(top)), size(px(width), px(height)))
    }

    #[test]
    fn the_list_and_its_text_stay_in_the_window_and_beside_the_name() {
        let window = size(px(1200.), px(800.));
        let around = |left, top| Places::around(place(left, top, 0., 20.), window, 2);

        let below = around(200., 100.);
        assert_eq!(below.list, place(200., 120., LIST_WIDTH, 52.));
        assert_eq!(
            below.about,
            Some(place(686., 120., ABOUT_WIDTH, ABOUT_HEIGHT))
        );

        // Near the lower right corner both go above the name, and the text to
        // the left of the list.
        let above = around(1000., 700.);
        assert_eq!(above.list, place(714., 648., LIST_WIDTH, 52.));
        assert_eq!(
            above.about,
            Some(place(308., 700. - ABOUT_HEIGHT, ABOUT_WIDTH, ABOUT_HEIGHT))
        );

        let narrow = Places::around(place(60., 10., 0., 20.), size(px(520.), px(400.)), 40);
        assert_eq!(narrow.list, place(34., 30., LIST_WIDTH, ABOUT_HEIGHT));
        assert_eq!(narrow.about, None);
    }
}
