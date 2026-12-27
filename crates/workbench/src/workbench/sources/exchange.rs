//! Puts other text in an editor as one undoable step, and leaves what is on the
//! screen in its place.
//!
//! The editor undoes each exchange on its own. A new text therefore goes in as
//! one piece, from the first line that differs to the last one.

use super::{
    mirror::{caret_in_view, scroll_to_caret},
    *,
};
use lsp_types::TextEdit;
use retrowork_platform::changes::{LineChange, line_changes};

/// Puts `text` in the place of the bytes `range`, whatever is selected. An undo
/// also brings back that selection.
pub(in crate::workbench) fn exchange(
    input: &mut EditorState,
    range: Range<usize>,
    text: String,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) {
    let position = |offset| input.text().offset_to_position(offset);
    let range = lsp_types::Range::new(position(range.start), position(range.end));
    input.apply_lsp_edits(&vec![TextEdit::new(range, text)], window, cx);
}

/// Makes `text` that of `input`. The caret and the screen stay where they are
/// in the text.
pub(in crate::workbench) fn exchange_all(
    input: &mut EditorState,
    text: &Rope,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) {
    let changes = differing_lines(input, text);
    let screen = Screen::of(input);
    exchange_lines(input, text, &changes, None, window, cx);
    screen.restore(input, &changes, cx);
}

/// The lines of `input` that are others in `text`.
pub(super) fn differing_lines(input: &EditorState, text: &Rope) -> Vec<LineChange> {
    line_changes(&input.text().to_string(), &text.to_string())
}

/// Makes `text` that of `input`, from which it differs by `changes`. The caret
/// goes to `cursor`, or else stays where it is in the text.
pub(super) fn exchange_lines(
    input: &mut EditorState,
    text: &Rope,
    changes: &[LineChange],
    cursor: Option<Position>,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) {
    let cursor = cursor.unwrap_or_else(|| {
        let caret = input.cursor_position();
        Position::new(
            line_after(changes, caret.line as usize) as u32,
            caret.character,
        )
    });
    if let (Some(first), Some(last)) = (changes.first(), changes.last()) {
        let bytes = |text: &Rope, lines: Range<usize>| {
            text.line_start_offset(lines.start)..text.line_start_offset(lines.end)
        };
        let old = bytes(input.text(), first.old.start..last.old.end);
        let new = bytes(text, first.new.start..last.new.end);
        exchange(input, old, text.slice(new).to_string(), window, cx);
    }
    place_caret(input, cursor, false, window, cx);
}

/// Where `line` is once `changes` are made. A line that changes itself is as
/// far below the first one of its change as before, if that has so many.
fn line_after(changes: &[LineChange], line: usize) -> usize {
    let next = changes.partition_point(|change| change.old.end <= line);
    match changes.get(next) {
        Some(change) if change.old.start <= line => {
            let last = change.new.end.saturating_sub(1).max(change.new.start);
            (change.new.start + line - change.old.start).min(last)
        }
        _ => (next.checked_sub(1)).map_or(line, |before| {
            line - changes[before].old.end + changes[before].new.end
        }),
    }
}

/// What stays in its place on the screen while the text around it changes: the
/// line with the caret, or the first line in view when the caret is not.
pub(super) struct Screen {
    line: usize,
    row: usize,
    shows_caret: bool,
}

impl Screen {
    pub(super) fn of(input: &EditorState) -> Self {
        let shows_caret = caret_in_view(input, input.scroll_y_f64());
        let line = match input.visible_row_range() {
            Some(rows) if !shows_caret => {
                input.display_map().display_row_to_buffer_line(rows.start)
            }
            _ => input.cursor_position().line as usize,
        };
        Self {
            line,
            row: input.display_map().buffer_line_to_display_row(line),
            shows_caret,
        }
    }

    /// Scrolls `input` so that the line stays where it is when its rows get the
    /// height `new`.
    pub(super) fn resize(self, input: &mut EditorState, new: f64, cx: &mut Context<EditorState>) {
        let Some(old) = input.line_height() else {
            return;
        };
        let moved = self.row as f64 * (f64::from(f32::from(old)) - new);
        input.set_scroll_y_f64((input.scroll_y_f64() + moved).min(0.), cx);
    }

    /// Scrolls `input` as far as `changes` moved the line. A caret that was in
    /// view stays in view, wherever it went.
    pub(super) fn restore(
        self,
        input: &mut EditorState,
        changes: &[LineChange],
        cx: &mut Context<EditorState>,
    ) {
        let Some(height) = input.line_height() else {
            return;
        };
        let line = line_after(changes, self.line);
        let row = input.display_map().buffer_line_to_display_row(line);
        let moved = self.row as f64 - row as f64;
        let y = (input.scroll_y_f64() + moved * f64::from(f32::from(height))).min(0.);
        input.set_scroll_y_f64(y, cx);
        if self.shows_caret && !caret_in_view(input, y) {
            scroll_to_caret(input, 0, cx);
        }
    }
}

impl SourceEditor {
    /// Shows a text that a tool put in `session`, with the cursor where the
    /// tool asked for it, or else where it is in the text. The editor reports
    /// the edit back; the session recognises its own text and does not count it
    /// again. The editor takes the keyboard only when `take_keyboard`.
    pub(super) fn show_replacement(
        &mut self,
        session: &DocumentSession,
        take_keyboard: bool,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        let count = session.replacements();
        if count == self.replacements {
            return;
        }
        self.replacements = count;
        let cursor = session.replacement_cursor().map(editor_position);
        let blanks = session.replacement_blanks();
        let selected = blanks.first().and_then(|places| places.first()).cloned();
        self.show_text(&session.text(), cursor, selected, window, cx);
        self.blanks.update(cx, |left, cx| left.start(blanks, cx));
        if take_keyboard {
            (self.input).update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// Makes `text` that of the editor. The caret goes to `cursor`, or else stays
    /// where it is in the text, unless `selected` is to be selected.
    pub(super) fn show_text(
        &mut self,
        text: &Rope,
        cursor: Option<Position>,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        self.brackets.cursor = None;
        let state = self.input.read(cx);
        let changes = differing_lines(state, text);
        let colors = self.semantic.after(&changes, state.text(), text, cx);
        // A review scrolls the editors that it shows.
        let screen = (self.place.review.is_none()).then(|| Screen::of(self.input.read(cx)));
        let read_only = self.read_only;
        self.input.update(cx, |input, cx| {
            // The session also takes back an edit it had to refuse.
            input.set_readonly(false, cx);
            exchange_lines(input, text, &changes, cursor, window, cx);
            if let Some(selected) = selected {
                input.set_selected_range(selected, cx);
            }
            input.set_readonly(read_only, cx);
            if let Some(screen) = screen {
                screen.restore(input, &changes, cx);
            }
        });
        self.semantic.place(colors, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_found_again_after_lines_changed_around_it() {
        let after = |old: &str, new: &str| -> Vec<usize> {
            let changes = line_changes(old, new);
            (0..old.lines().count())
                .map(|line| line_after(&changes, line))
                .collect()
        };
        assert_eq!(after("a\nb\nc\n", "a\nb\nc\n"), [0, 1, 2]);
        assert_eq!(after("a\nb\nc\n", "x\na\nb\ny\nz\nc\n"), [1, 2, 5]);
        // The line after a removed one takes its place.
        assert_eq!(after("a\nb\nc\nd\n", "a\nd\n"), [0, 1, 1, 1]);
        // Three lines became two: the last of them is where the third one was.
        assert_eq!(after("a\nb\nc\nd\ne\n", "a\nx\ny\ne\n"), [0, 1, 2, 2, 3]);
        assert_eq!(after("a\nb", "a\nb\nc"), [0, 1]);
    }
}
