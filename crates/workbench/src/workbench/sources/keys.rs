//! Keys and a mouse button that mean more in code than in running text.
//!
//! To the editor component `self.lines.iter()` is one word, Home always goes to
//! the very start of a line, Cut and Copy need a selection, a bracket replaces
//! what is selected, and Enter ends a line with `\n` in every file. Most of these
//! keys are actions of the component, which are answered here before they reach it.
//! So their bindings stay the component's.
//!
//! The listeners do not use the workbench, because its commands send the same
//! actions while it is in use.

use super::*;
use gpui::{
    Action, ClipboardItem, Modifiers, Point,
    component::input::{
        Copy, Cut, DeleteToNextWordEnd, DeleteToPreviousWordStart, Enter, Indent, IndentInline,
        InputHitArea, MoveHome, MoveToNextWord, MoveToPreviousWord, Outdent, OutdentInline, Paste,
        SelectToNextWordEnd, SelectToPreviousWordStart, SelectToStartOfLine, Undo,
    },
    point,
};
use lines::{copy_lines, dispatch, paste_lines, shift_lines};
use retrowork_platform::{LineBreak, SourceLanguage, next_comment_line, steps};
use std::{borrow::Cow, cell::Cell};

/// What stays free beside a caret that comes into view.
const CARET_MARGIN: f32 = 16.;

/// Where a step takes the caret in a text.
type Step = fn(&Rope, usize) -> usize;

/// Answers the keys that go by words, Home, and Cut and Copy without a
/// selection in `area`, which holds `input`.
pub(in crate::workbench) fn reading_keys(area: Div, input: &Entity<EditorState>) -> Div {
    let area = on_step::<MoveToPreviousWord>(area, input, steps::word_before, false);
    let area = on_step::<MoveToNextWord>(area, input, steps::word_after, false);
    let area = on_step::<SelectToPreviousWordStart>(area, input, steps::word_before, true);
    let area = on_step::<SelectToNextWordEnd>(area, input, steps::word_after, true);
    let area = on_home::<MoveHome>(area, input, false);
    let area = on_home::<SelectToStartOfLine>(area, input, true);
    let area = answer(area, input, |_: &Copy, input, window, cx| {
        copy_lines(input, false, window, cx)
    });
    answer(area, input, |_: &Cut, input, window, cx| {
        copy_lines(input, true, window, cx)
    })
}

/// Answers the keys that change `input`, which `area` holds, by its words and
/// lines, and a click with the middle button.
pub(super) fn writing_keys(area: Div, input: &Entity<EditorState>) -> Div {
    let area = on_delete::<DeleteToPreviousWordStart>(area, input, steps::deleted_before);
    let area = on_delete::<DeleteToNextWordEnd>(area, input, steps::deleted_after);
    let area = answer(area, input, |_: &IndentInline, input, window, cx| {
        shift_whole_lines(&Indent, input, window, cx)
    });
    let area = answer(area, input, |_: &OutdentInline, input, window, cx| {
        shift_whole_lines(&Outdent, input, window, cx)
    });
    let area = answer(area, input, |_: &Paste, input, window, cx| {
        paste_lines(input, window, cx)
    });
    let input = input.clone();
    area.on_mouse_down(
        MouseButton::Middle,
        move |event: &MouseDownEvent, window, cx| {
            if let Some(text) = cx.read_from_primary().and_then(|item| item.text()) {
                input.update(cx, |editor, cx| {
                    insert_at(editor, event.position, text, window, cx)
                });
            }
        },
    )
}

/// Answers the keys that depend on the `language` of `input`, which `area` holds:
/// Enter in a comment when `goes_on` with comments, and typing what opens one of
/// its pairs over a selection.
pub(super) fn language_keys(
    area: Div,
    input: &Entity<EditorState>,
    language: Rc<SourceLanguage>,
    goes_on: bool,
) -> Div {
    let comment =
        (language.line_comment).filter(|_| goes_on && language.line_comment_end.is_empty());
    let area = answer(area, input, move |enter: &Enter, input, window, cx| {
        !enter.secondary
            && comment.is_some_and(|comment| {
                input.update(cx, |editor, cx| {
                    continue_comment(editor, comment, window, cx)
                })
            })
    });
    let input = input.clone();
    area.capture_key_down(move |event: &KeyDownEvent, window, cx| {
        // A shortcut has a letter, too, but types none.
        let is_typed = event.keystroke.modifiers.is_subset_of(&Modifiers::shift());
        let typed = event.keystroke.key_char.as_deref().filter(|_| is_typed);
        let pair = (language.closing_pairs.iter()).find(|pair| Some(pair.open) == typed);
        if let Some(pair) = pair
            && input.update(cx, |editor, cx| {
                surround(editor, pair.open, pair.close, window, cx)
            })
        {
            cx.stop_propagation();
        }
    })
}

/// Answers Enter and Paste in `area`, which holds `input`, where the component would
/// add other line breaks than the text has.
pub(super) fn line_break_keys(area: Div, input: &Entity<EditorState>) -> Div {
    let area = adding_lines::<Enter>(area, input, |_| false);
    adding_lines::<Paste>(area, input, |cx| {
        let pasted = cx.read_from_clipboard().and_then(|item| item.text());
        pasted.is_some_and(|text| text.contains('\r'))
    })
}

/// Lets the component answer the action `A` in `area`, which holds `input`, and then
/// ends the lines that this added like the others in the text. The component adds
/// `\n` or, if this `adds_others`, any line break.
fn adding_lines<A: Action>(
    area: Div,
    input: &Entity<EditorState>,
    adds_others: fn(&App) -> bool,
) -> Div {
    // What the component is asked to do comes here first, too.
    let is_asked = Cell::new(false);
    answer(area, input, move |action: &A, input, window, cx| {
        let line_break = LineBreak::of_rope(input.read(cx).text());
        if is_asked.get() || line_break == LineBreak::Unix && !adds_others(cx) {
            return false;
        }
        let editor = input.read(cx);
        let (old, selected) = (editor.text().clone(), editor.selections());
        is_asked.set(true);
        dispatch(action, input, window, cx);
        is_asked.set(false);
        end_added_lines(input, &old, &selected, line_break, window, cx);
        true
    })
}

/// Gives the line breaks that the last edit of `input` added the form of
/// `line_break`, as a part of that edit. It replaced what was `selected` in `old`.
fn end_added_lines(
    input: &Entity<EditorState>,
    old: &Rope,
    selected: &[(Range<usize>, bool)],
    line_break: LineBreak,
    window: &mut Window,
    cx: &mut App,
) {
    let editor = input.read(cx);
    let text = editor.text().clone();
    let start = (selected.iter().map(|(range, _)| range.start).min()).unwrap_or_default();
    let end = (selected.iter().map(|(range, _)| range.end).max()).unwrap_or_default();
    let added = text.slice(start..(text.len() + end).saturating_sub(old.len()).max(start));
    let added = added.to_string();
    let Cow::Owned(ended) = line_break.apply(&added) else {
        return;
    };
    if text == *old {
        return;
    }
    let moved = |offset: usize| match added.get(..offset.saturating_sub(start)) {
        Some(before) if offset >= start => start + line_break.apply(before).len(),
        _ => offset,
    };
    let carets = editor.selections().into_iter();
    let carets = carets
        .map(|(range, reversed)| (moved(range.start)..moved(range.end), reversed))
        .collect();
    // Undo takes back the edit as a whole only if it is a single one.
    dispatch(&Undo, input, window, cx);
    input.update(cx, |editor, cx| {
        exchange(editor, start..end, ended, window, cx);
        editor.set_selections(carets, cx);
    });
}

impl Workbench {
    /// Offers what the user has just selected with the mouse to a click with the
    /// middle button, here and in other programs. `in_documents` says whether
    /// the left button went down there.
    pub(super) fn offer_selection(&mut self, in_documents: bool, cx: &mut Context<Self>) {
        let text = (self.text_in_use()).filter(|_| in_documents || self.focused_text.is_some());
        let Some(text) = text else {
            return;
        };
        let (id, text) = (text.entity_id(), text.read(cx));
        let selected = Some((id, text.selected_range())).filter(|(_, range)| !range.is_empty());
        if self.offered != selected {
            if selected.is_some() {
                let text = text.selected_text().to_string();
                cx.write_to_primary(ClipboardItem::new_string(text));
            }
            self.offered = selected;
        }
    }
}

/// Lets `run` answer the action `A` of the component in `area`, which holds
/// `input`. It returns whether it did; otherwise the component gets the action.
fn answer<A: Action>(
    area: Div,
    input: &Entity<EditorState>,
    run: impl Fn(&A, &Entity<EditorState>, &mut Window, &mut App) -> bool + 'static,
) -> Div {
    let input = input.clone();
    area.capture_action(move |action: &A, window, cx| {
        if run(action, &input, window, cx) {
            cx.stop_propagation();
        }
    })
}

/// Lets the action `A` take every caret of `input` a `step` on. The text on the
/// way is selected when `selects`.
fn on_step<A: Action>(area: Div, input: &Entity<EditorState>, step: Step, selects: bool) -> Div {
    answer(area, input, move |_: &A, input, _, cx| {
        input.update(cx, |editor, cx| take(editor, step, selects, cx));
        true
    })
}

/// The same for the start of the line. The component itself knows where the
/// further rows of a wrapped line start.
fn on_home<A: Action>(area: Div, input: &Entity<EditorState>, selects: bool) -> Div {
    answer(area, input, move |_: &A, input, _, cx| {
        input.update(cx, |editor, cx| {
            let line = editor.cursor_position().line as usize;
            let first_row = editor.display_map().buffer_line_to_display_row(line);
            let is_first = caret_row(editor) == first_row;
            if is_first {
                take(editor, steps::line_start, selects, cx);
            }
            is_first
        })
    })
}

/// Lets the action `A` delete from every caret of `input` to where `end` says.
fn on_delete<A: Action>(area: Div, input: &Entity<EditorState>, end: Step) -> Div {
    answer(area, input, move |_: &A, input, window, cx| {
        input.update(cx, |editor, cx| delete_word(editor, end, window, cx))
    })
}

fn take(editor: &mut EditorState, step: Step, selects: bool, cx: &mut Context<EditorState>) {
    let text = editor.text();
    let taken = (editor.selections().into_iter())
        .map(|(selected, reversed)| {
            let (anchor, caret) = if reversed {
                (selected.end, selected.start)
            } else {
                (selected.start, selected.end)
            };
            let caret = step(text, caret);
            let anchor = if selects { anchor } else { caret };
            (anchor.min(caret)..anchor.max(caret), caret < anchor)
        })
        .collect();
    let page = editor.scroll_offset();
    editor.set_selections(taken, cx);
    if selects {
        // The component would show where the selection began.
        show_caret(editor, page, cx);
    }
    cx.notify();
}

/// The row on the screen with the caret of `editor`.
fn caret_row(editor: &EditorState) -> usize {
    (editor.display_map()).offset_to_display_row(editor.cursor(), false)
}

/// Scrolls `editor` from `page` just as far as needed to see its caret.
fn show_caret(editor: &mut EditorState, page: Point<Pixels>, cx: &mut Context<EditorState>) {
    let (Some(height), Some(text_left)) = (editor.line_height(), editor.text_origin_offset())
    else {
        return;
    };
    let view = editor.input_bounds();
    let top = height * caret_row(editor) as f32;
    let y = page.y.max(-top).min(view.size.height - height - top);
    let caret = editor.cursor();
    let x = (editor.range_to_bounds(&(caret..caret))).map_or(page.x, |caret| {
        let left = view.left() + text_left + px(CARET_MARGIN);
        let right = view.right() - px(CARET_MARGIN);
        page.x + (left - caret.left()).max(px(0.)) + (right - caret.left()).min(px(0.))
    });
    editor.set_scroll_offset(point(x.min(px(0.)), y.min(px(0.))), cx);
}

/// Deletes the word at the caret of `editor`. Of several carets each word is only
/// selected here, and the component deletes them together.
fn delete_word(
    editor: &mut EditorState,
    end: Step,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> bool {
    if !editor.is_editable() {
        return false;
    }
    let text = editor.text();
    let carets = editor.selections();
    let word = |selected: &Range<usize>| {
        if !selected.is_empty() {
            return selected.clone();
        }
        let end = end(text, selected.start);
        end.min(selected.start)..end.max(selected.start)
    };
    let words: Vec<_> = carets.iter().map(|(selected, _)| word(selected)).collect();
    if let ([(caret, _)], [word]) = (&carets[..], &words[..])
        && caret.is_empty()
    {
        exchange(editor, word.clone(), String::new(), window, cx);
        return true;
    }
    editor.set_selections(words.into_iter().map(|word| (word, false)).collect(), cx);
    false
}

/// Lets `action` change the lines that are selected in `input`, if the
/// selection ends at the start of the line after them.
fn shift_whole_lines(
    action: &dyn Action,
    input: &Entity<EditorState>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let editor = input.read(cx);
    let selected = editor.selected_range();
    let ends_lines = editor.text().offset_to_point(selected.end).column == 0;
    if selected.is_empty() || !ends_lines || editor.selections().len() > 1 {
        return false;
    }
    shift_lines(action, input, window, cx);
    true
}

/// Starts the next line of the comment at the caret of `editor`, which `comment`
/// begins.
fn continue_comment(
    editor: &mut EditorState,
    comment: &str,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> bool {
    let selected = editor.selected_range();
    if !editor.is_editable() || !selected.is_empty() || editor.selections().len() > 1 {
        return false;
    }
    let Some((replaced, line)) = next_comment_line(editor.text(), selected.start, comment) else {
        return false;
    };
    exchange(editor, replaced, line, window, cx);
    true
}

/// Puts what is selected in `editor` between `open` and `close`. It stays
/// selected.
fn surround(
    editor: &mut EditorState,
    open: &str,
    close: &str,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> bool {
    let selected = editor.selected_range();
    if !editor.is_editable() || selected.is_empty() || editor.selections().len() > 1 {
        return false;
    }
    let reversed = editor.is_selection_reversed();
    let inner = editor.selected_text().to_string();
    let start = selected.start + open.len();
    let kept = start..start + inner.len();
    exchange(
        editor,
        selected,
        format!("{open}{inner}{close}"),
        window,
        cx,
    );
    editor.set_selected_range_with_direction(kept, reversed, cx);
    true
}

/// Inserts `text` where the user pointed `at` in `editor`, which gets the
/// keyboard.
fn insert_at(
    editor: &mut EditorState,
    at: Point<Pixels>,
    text: String,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) {
    let hit = editor.hit_test(at).map(|hit| hit.area);
    if let Some(InputHitArea::Text { offset, .. }) = hit
        && editor.is_editable()
    {
        editor.focus(window, cx);
        let text = LineBreak::of_rope(editor.text()).apply(&text).into_owned();
        exchange(editor, offset..offset, text, window, cx);
    }
}
