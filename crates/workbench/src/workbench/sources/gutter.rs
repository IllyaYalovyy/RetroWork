//! Paints source marks with the editor and places pointer targets over its strip.

use super::*;
use gpui::{
    AvailableSpace, Bounds, CursorStyle, Hsla, WeakEntity,
    component::input::{GutterDecoration, GutterDecorationCollection},
    point, size,
};
use retrowork_platform::{GutterClick, PlacedGutterMark, Tone};

const WIDTH: Pixels = px(10.);

/// The workbench draws one shared indicator per marked source line.
pub(super) struct SourceGutter {
    decorations: GutterDecorationCollection,
    marks: Rc<[PlacedGutterMark]>,
    revision: u64,
    colors: Option<[Hsla; 5]>,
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
        }
    }

    pub(super) fn show(
        &mut self,
        marks: Rc<[PlacedGutterMark]>,
        revision: u64,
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
        {
            return;
        }
        let text = input.read(cx).text();
        let mut decorations = Vec::new();
        for row in marks.chunk_by(|a, b| a.mark.line == b.mark.line) {
            let line = row[0].mark.line;
            if line > text.lines_len() {
                continue;
            }
            let emphasis = row
                .iter()
                .map(|placed| match placed.tone {
                    Tone::Normal => 0,
                    Tone::Muted => 1,
                    Tone::Warning => 2,
                    Tone::Error => 3,
                    Tone::Info => 4,
                })
                .max()
                .unwrap_or(0);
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
    }

    pub(super) fn remove(self, cx: &mut App) {
        self.decorations.dispose(cx);
    }

    pub(super) fn controls(
        &self,
        document: DocumentId,
        input: &Entity<EditorState>,
        frame: &SharedFrame,
        workbench: WeakEntity<Workbench>,
        clickable: bool,
    ) -> AnyElement {
        let input = input.clone();
        let frame = frame.clone();
        let marks = self.marks.clone();
        let revision = self.revision;
        // The editor publishes its geometry in prepaint, before this sibling.
        canvas(
            move |_, window, cx| {
                let state = input.read(cx);
                let (Some(text), Some(height)) = (state.text_bounds(), state.line_height()) else {
                    return Vec::new();
                };
                let editor = state.input_bounds();
                let viewport = editor.intersect(&window.content_mask().bounds);
                let map = state.display_map();
                let first = ((viewport.top() - text.top()) / height).floor() as usize;
                let end = (((viewport.bottom() - text.top()) / height).ceil() as usize)
                    .min(map.display_row_count());
                (first..end)
                    .filter_map(|row| {
                        let line = input.read(cx).display_map().display_row_to_buffer_line(row) + 1;
                        let bounds = Bounds::new(
                            point(editor.left(), text.top() + height * row as f32),
                            size(WIDTH, height),
                        )
                        .intersect(&viewport);
                        if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
                            return None;
                        }
                        let first = marks.partition_point(|item| item.mark.line < line);
                        let descriptions = marks[first..]
                            .iter()
                            .take_while(|item| item.mark.line == line)
                            .map(|item| {
                                format!(
                                    "{} · {} · {}",
                                    item.owner, item.mark.kind, item.mark.description
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        if !clickable && descriptions.is_empty() {
                            return None;
                        }
                        let id = format!("doc.gutter.{line}");
                        Probe::new(
                            &id,
                            if clickable { Role::Button } else { Role::Text },
                            format!("Gutter line {line}"),
                        )
                        .value(descriptions.clone())
                        .selected(!descriptions.is_empty())
                        .record(&frame, bounds, viewport);
                        let workbench = workbench.clone();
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
                                        let _ = workbench.update(cx, |this, cx| {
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
                        Some(element)
                    })
                    .collect()
            },
            |_, mut rows, window, cx| {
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
