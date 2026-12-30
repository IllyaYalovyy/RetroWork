//! The old lines of a review in one column. The editor of the working text
//! leaves blank rows for them, and they are painted there.

use std::sync::Arc;

use gpui::{
    Bounds, ContentMask, Hsla, SharedString, TextAlign, TextRun, canvas,
    component::{Rope, highlighter::SyntaxHighlighter, input::EditorState},
    fill, point, size,
};
use retrowork_platform::SourceStyle;

use super::{dressing::Look, *};

/// An old text, ready to be painted line by line in the colours of its language.
pub(super) struct OldSource {
    pub(super) text: Arc<str>,
    starts: Vec<usize>,
    highlighter: Option<SyntaxHighlighter>,
}

impl OldSource {
    pub(super) fn new(text: &Arc<str>, language: Option<&str>) -> Self {
        let highlighter = language.map(|language| {
            let mut highlighter = SyntaxHighlighter::new(language);
            highlighter.update(None, &Rope::from(&**text), None);
            highlighter
        });
        let starts = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(at, _)| at + 1))
            .chain([text.len() + 1])
            .collect();
        Self {
            text: text.clone(),
            starts,
            highlighter,
        }
    }

    /// The bytes of a zero-based line, without its line break.
    fn line(&self, line: usize) -> Range<usize> {
        let end = self.starts[line + 1] - 1;
        let carriage_return = self.text[self.starts[line]..end].ends_with('\r');
        self.starts[line]..end - usize::from(carriage_return)
    }

    /// The text of a line with its tabs as `tab` spaces, and how to draw it.
    fn drawn(&self, line: usize, tab: usize, run: &TextRun, cx: &App) -> (String, Vec<TextRun>) {
        let bytes = self.line(line);
        let styles = match &self.highlighter {
            Some(highlighter) => highlighter.styles(&bytes, &*cx.theme().highlight_theme),
            None => Vec::new(),
        };
        let mut drawn = String::new();
        let mut runs = Vec::new();
        let mut add = |range: Range<usize>, color: Option<Hsla>| {
            let before = drawn.len();
            drawn.push_str(&self.text[range].replace('\t', &" ".repeat(tab)));
            runs.push(TextRun {
                len: drawn.len() - before,
                color: color.unwrap_or(run.color),
                ..run.clone()
            });
        };
        let mut at = bytes.start;
        for (range, style) in styles {
            let range = range.start.max(at)..range.end.min(bytes.end);
            if range.is_empty() {
                continue;
            }
            add(at..range.start, None);
            add(range.clone(), style.color);
            at = range.end;
        }
        add(at..bytes.end, None);
        (drawn, runs)
    }
}

/// Room that an editor leaves between its line numbers and its text, for the
/// fold arrows.
const NUMBER_MARGIN: Pixels = gpui::px(24.);

/// Where the editor draws the first column of its text, which is left of its
/// view when it is scrolled sideways. `None` before its first layout.
fn first_column(state: &EditorState) -> Option<Pixels> {
    // The bounds of the text include the scrolling, those of the view do not.
    let origin = state.text_origin_offset()?;
    Some(state.input_bounds().left() + origin + state.scroll_offset().x)
}

/// Paints lines of `source` over the editor `input`: each of `rows` is a
/// zero-based line and the distance of its row from the top of the editor.
/// `look` tells which bytes and lines are marked, and how. The lines have their
/// numbers if they `are_numbered`.
pub(super) fn old_lines(
    source: Rc<OldSource>,
    rows: Vec<(usize, f64)>,
    look: Look,
    are_numbered: bool,
    row_height: Pixels,
    style: &SourceStyle,
    input: Entity<EditorState>,
) -> impl IntoElement {
    let style = style.clone();
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            let state = input.read(cx);
            let (Some(left), Some(origin)) = (first_column(state), state.text_origin_offset())
            else {
                return;
            };
            let view = state.input_bounds();
            let numbers_end = view.left() + state.line_number_width() - NUMBER_MARGIN;
            let font_size = text_size(style.font_size);
            let family = if style.font_family.is_empty() {
                cx.theme().mono_font_family.clone()
            } else {
                SharedString::from(style.font_family.clone())
            };
            let run = TextRun {
                len: 0,
                font: gpui::font(family),
                color: cx.theme().foreground,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let gutter_end = view.left() + origin;
            for (line, down) in rows {
                let top = bounds.top() + gpui::px(down as f32);
                let mut colored = look.lines.iter();
                if let Some((_, color)) = colored.find(|(lines, _)| lines.contains(&line)) {
                    let row = size(bounds.size.width, row_height);
                    let row = Bounds::new(point(bounds.left(), top), row);
                    window.paint_quad(fill(row, *color));
                }
                if are_numbered {
                    let number = SharedString::from((line + 1).to_string());
                    let run = TextRun {
                        len: number.len(),
                        color: cx.theme().muted_foreground.opacity(0.8),
                        ..run.clone()
                    };
                    let number = (window.text_system()).shape_line(number, font_size, &[run], None);
                    let at = point(numbers_end - number.width, top);
                    let _ = number.paint(at, row_height, TextAlign::Left, None, window, cx);
                }
                let (drawn, runs) = source.drawn(line, style.indentation.width, &run, cx);
                let drawn = (window.text_system()).shape_line(drawn.into(), font_size, &runs, None);
                let clip = Bounds::from_corners(
                    point(gutter_end, bounds.top()),
                    point(view.right(), bounds.bottom()),
                );
                window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                    let bytes = source.line(line);
                    for (word, color) in &look.words {
                        let word = word.start.max(bytes.start)..word.end.min(bytes.end);
                        if word.start < word.end {
                            let from = drawn.x_for_index(word.start - bytes.start);
                            let to = drawn.x_for_index(word.end - bytes.start);
                            window.paint_quad(fill(
                                Bounds::new(point(left + from, top), size(to - from, row_height)),
                                *color,
                            ));
                        }
                    }
                    let _ = drawn.paint(
                        point(left, top),
                        row_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                });
            }
        },
    )
    .absolute()
    .inset_0()
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, component::input::Editor};

    use super::*;

    struct Page(Entity<EditorState>);

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(Editor::new(&self.0))
        }
    }

    /// The old lines stand in the columns of the text around them however far
    /// that is scrolled.
    #[gpui::test]
    fn old_lines_start_where_the_editor_starts_its_lines(cx: &mut TestAppContext) {
        cx.update(crate::init);
        let (page, cx) = cx.add_window_view(|window, cx| {
            let input = cx.new(|cx| EditorState::new(window, cx).line_number(true));
            input.update(cx, |state, cx| {
                state.set_soft_wrap(false, window, cx);
                state.set_value("long ".repeat(500), window, cx);
            });
            Page(input)
        });
        let input = page.read_with(cx, |page, _| page.0.clone());
        for sideways in [0., -10., -600.] {
            input.update(cx, |state, cx| {
                state.set_scroll_offset(point(gpui::px(sideways), gpui::px(0.)), cx);
            });
            cx.run_until_parked();
            input.read_with(cx, |state, _| {
                assert_eq!(state.scroll_offset().x, gpui::px(sideways));
                let drawn = state.range_to_bounds(&(0..1)).map(|bounds| bounds.left());
                assert_eq!(first_column(state), drawn);
            });
        }
    }
}
