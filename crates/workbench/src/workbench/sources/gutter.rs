//! Paints source marks with the editor and places pointer targets over its strip.

use super::*;
use gpui::{
    AvailableSpace, Bounds, CursorStyle, Hsla, WeakEntity,
    component::input::{GutterDecoration, GutterDecorationCollection},
    point, size,
};
use retrowork_platform::{GutterClick, MenuContext, PlacedGutterMark, Tone};

use crate::workbench::context_menu::MenuOrigin;

const WIDTH: Pixels = px(10.);
const ACTION_WIDTH: Pixels = px(20.);

/// The workbench shares a mark strip and places menu buttons beside it.
pub(super) struct SourceGutter {
    decorations: GutterDecorationCollection,
    marks: Rc<[PlacedGutterMark]>,
    revision: u64,
    colors: Option<[Hsla; 5]>,
    menus: Rc<[String]>,
    width: Pixels,
}

impl SourceGutter {
    pub(super) fn new(input: &Entity<EditorState>, cx: &mut App) -> Self {
        Self {
            decorations: input.update(cx, |state, cx| {
                state.set_gutter_decorations_width(WIDTH, cx);
                state.create_gutter_decorations_collection(Vec::new(), cx)
            }),
            marks: Rc::from([]),
            revision: 0,
            colors: None,
            menus: Rc::from([]),
            width: WIDTH,
        }
    }

    pub(super) fn show(
        &mut self,
        marks: Rc<[PlacedGutterMark]>,
        revision: u64,
        menus: Vec<String>,
        input: &Entity<EditorState>,
        cx: &mut App,
    ) {
        let colors = [
            cx.theme().primary,
            crate::theme::tone(Tone::Muted).into(),
            crate::theme::tone(Tone::Warning).into(),
            crate::theme::tone(Tone::Error).into(),
            crate::theme::tone(Tone::Info).into(),
        ];
        if Rc::ptr_eq(&self.marks, &marks)
            && self.revision == revision
            && self.colors == Some(colors)
            && self.menus.as_ref() == menus
        {
            return;
        }
        // An edit removes menu buttons until their plugin has read the new text.
        // Their room stays, so the marks and the text do not move meanwhile.
        if marks.iter().any(|mark| menus.contains(&mark.mark.kind)) {
            self.width = WIDTH + ACTION_WIDTH;
        }
        input.update(cx, |state, cx| {
            state.set_gutter_decorations_width(self.width, cx)
        });
        let text = input.read(cx).text();
        let mut decorations = Vec::new();
        for row in marks.chunk_by(|a, b| a.mark.line == b.mark.line) {
            let line = row[0].mark.line;
            if line > text.lines_len() {
                continue;
            }
            let Some(emphasis) = row
                .iter()
                .filter(|mark| !menus.contains(&mark.mark.kind))
                .map(|placed| match placed.tone {
                    Tone::Normal => 0,
                    Tone::Muted => 1,
                    Tone::Warning => 2,
                    Tone::Error => 3,
                    Tone::Info | Tone::Success => 4,
                })
                .max()
            else {
                continue;
            };
            let start = text.line_start_offset(line - 1);
            let end = if line < text.lines_len() {
                text.line_start_offset(line)
            } else {
                text.len()
            };
            decorations.push(
                GutterDecoration::new(start..end)
                    .with_color(colors[emphasis])
                    .with_folded_color(gpui::transparent_black()),
            );
        }
        self.decorations.set(decorations, cx);
        self.marks = marks;
        self.revision = revision;
        self.colors = Some(colors);
        self.menus = menus.into();
    }

    pub(super) fn remove(self, cx: &mut App) {
        self.decorations.dispose(cx);
    }

    pub(super) fn controls(
        &self,
        view: DocumentView,
        input: &Entity<EditorState>,
        frame: &SharedFrame,
        workbench: WeakEntity<Workbench>,
        clickable: bool,
    ) -> AnyElement {
        let input = input.clone();
        let frame = frame.clone();
        let marks = self.marks.clone();
        let revision = self.revision;
        let menus = self.menus.clone();
        let width = self.width;
        let DocumentView {
            document, prefix, ..
        } = view;
        // The editor publishes its geometry in prepaint, before this sibling.
        canvas(
            move |_, window, cx| {
                let state = input.read(cx);
                let (Some(text), Some(height)) = (state.text_bounds(), state.line_height()) else {
                    return (Vec::new(), Vec::new());
                };
                let editor = state.input_bounds();
                let viewport = editor.intersect(&window.content_mask().bounds);
                let map = state.display_map();
                let first = ((viewport.top() - text.top()) / height).floor() as usize;
                let end = (((viewport.bottom() - text.top()) / height).ceil() as usize)
                    .min(map.display_row_count());
                let mut controls = Vec::new();
                let mut covers = Vec::new();
                for row in first..end {
                    let map = input.read(cx).display_map();
                    let line = map.display_row_to_buffer_line(row) + 1;
                    let starts_line =
                        row == 0 || map.display_row_to_buffer_line(row - 1) + 1 != line;
                    let first = marks.partition_point(|item| item.mark.line < line);
                    let row_marks =
                        &marks[first..marks.partition_point(|item| item.mark.line <= line)];
                    let action = row_marks
                        .iter()
                        .find(|mark| starts_line && menus.contains(&mark.mark.kind));
                    let mark_width = if action.is_some() { WIDTH } else { width };
                    let bounds = Bounds::new(
                        point(editor.left(), text.top() + height * row as f32),
                        size(mark_width, height),
                    )
                    .intersect(&viewport);
                    if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
                        continue;
                    }
                    let descriptions = row_marks
                        .iter()
                        .filter(|mark| !menus.contains(&mark.mark.kind))
                        .map(|item| {
                            format!(
                                "{} · {} · {}",
                                item.owner, item.mark.kind, item.mark.description
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !clickable && descriptions.is_empty() && action.is_none() {
                        continue;
                    }
                    let beside = Bounds::new(
                        point(editor.left() + WIDTH, bounds.top()),
                        size(width - WIDTH, bounds.size.height),
                    )
                    .intersect(&viewport);
                    if !descriptions.is_empty() && beside.size.width > px(0.) {
                        covers.push(beside);
                    }
                    let id = format!("{prefix}.gutter.{line}");
                    Probe::new(
                        &id,
                        if clickable { Role::Button } else { Role::Text },
                        format!("Gutter line {line}"),
                    )
                    .value(descriptions.clone())
                    .selected(!descriptions.is_empty())
                    .record(&frame, bounds, viewport);
                    let owner = workbench.clone();
                    let click = GutterClick {
                        document,
                        line,
                        revision,
                    };
                    let mut element = div()
                        // A press on an older frame cannot complete on a different source.
                        .id(SharedString::from(format!("{id}:{document:?}:{revision}")))
                        .size_full()
                        .when(!descriptions.is_empty(), |div| {
                            div.tooltip(move |window, cx| {
                                Tooltip::new(descriptions.clone()).build(window, cx)
                            })
                        })
                        .when(clickable, |div| {
                            div.block_mouse_except_scroll()
                                .cursor(CursorStyle::PointingHand)
                                .on_click(move |_, window, cx| {
                                    let _ = owner.update(cx, |this, cx| {
                                        this.platform.gutter_click(click);
                                        this.after_change(window, cx);
                                    });
                                })
                        })
                        .into_any_element();
                    element.prepaint_as_root(
                        bounds.origin,
                        bounds.size.map(AvailableSpace::Definite),
                        window,
                        cx,
                    );
                    controls.push(element);
                    if let Some(action) = action
                        && beside.size.width > px(0.)
                    {
                        let id = format!("{prefix}.gutter-action.{line}");
                        Probe::new(&id, Role::Button, action.mark.description.clone())
                            .record(&frame, beside, viewport);
                        let mut button =
                            action_button(action, click, id, beside, workbench.clone(), cx);
                        button.prepaint_as_root(
                            beside.origin,
                            beside.size.map(AvailableSpace::Definite),
                            window,
                            cx,
                        );
                        controls.push(button);
                    }
                }
                (covers, controls)
            },
            |_, (covers, mut rows), window, cx| {
                // The editor paints a mark as wide as the whole strip. Covering the
                // button column keeps its width when a button comes or goes.
                for cover in covers {
                    window.paint_quad(gpui::fill(cover, cx.theme().background));
                }
                for row in &mut rows {
                    row.paint(window, cx);
                }
            },
        )
        .absolute()
        .size_full()
        .into_any_element()
    }
}

/// Adds a menu button beside the mark strip, keeping primary gutter clicks independent.
fn action_button(
    action: &PlacedGutterMark,
    click: GutterClick,
    id: String,
    bounds: Bounds<Pixels>,
    workbench: WeakEntity<Workbench>,
    cx: &App,
) -> AnyElement {
    let label = action.mark.description.clone();
    let menu = MenuContext::Gutter(action.mark.kind.clone());
    div()
        .id(SharedString::from(format!(
            "{id}:{:?}:{}",
            click.document, click.revision
        )))
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .text_color(cx.theme().primary)
        .bg(cx.theme().background)
        .child("▶")
        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
        .block_mouse_except_scroll()
        .cursor(CursorStyle::PointingHand)
        .on_click(move |_, window, cx| {
            let _ = workbench.update(cx, |this, cx| {
                this.activated(&id);
                this.open_context_menu(
                    menu.clone(),
                    gpui::point(bounds.left(), bounds.bottom()),
                    Some(MenuOrigin::Gutter(click)),
                    window,
                    cx,
                );
            });
        })
        .into_any_element()
}
