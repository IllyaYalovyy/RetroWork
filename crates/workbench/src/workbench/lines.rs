//! Editing commands on the active source's editor: Undo, Redo, Select All, the
//! clipboard commands Cut, Copy and Paste, Indent and Outdent, and the commands
//! on whole lines. Copy and Select All also work on the text of a view, and so do
//! Find Next and Find Previous. Folding code, adding carets and growing the
//! selection are here too.
//!
//! The editor component undoes, selects, indents and uses the clipboard itself,
//! so those commands ask it through its own actions, some of which
//! [`sources`](super::sources) answers in its place. It changes the line of a
//! selection's end even when the selection ends at the start of that line, so for
//! Indent and Outdent the selection is shortened by its last line break and
//! lengthened again afterwards. The commands on whole lines are computed by
//! [`LineEdit`](retrowork_platform::LineEdit) from the text and the selection
//! and applied as one replacement, so one undo reverts each of them. They keep
//! the selection's direction. Either way the editor takes the keyboard first,
//! so a command chosen from a menu leaves it ready for typing.

use super::*;
use gpui::{
    Action, ClipboardItem,
    component::input::{
        Copy, Cut, Delete, EditorState, FoldRange, Indent, Outdent, Paste, Position, Redo,
        RopeExt as _, SelectAll, Undo,
    },
};
use retrowork_platform::{
    FoldCommand, LineBreak, LineCommand, LineEdit, NewCaret, places_like, word_at,
};

/// Most carets that one command makes. Each edit goes to every one of them.
const MAX_CARETS: usize = 1000;

/// Marks what is on the clipboard as lines that were copied without a selection.
/// They are pasted above the line of the caret.
const WHOLE_LINES: &str = "whole lines";

impl Workbench {
    /// The text of the view that has the keyboard, or else the active source.
    pub(super) fn text_in_use(&self) -> Option<Entity<EditorState>> {
        if let Some(prefix) = &self.focused_text
            && let Some(text) = self.texts.get(prefix)
        {
            return Some(text.input.clone());
        }
        let document = self.platform.shell().active_document()?;
        Some(self.source_editors.get(&document.id)?.input.clone())
    }

    /// Carries out `command` in the text of the view that has the keyboard, or
    /// else in the active source's editor, if there is one.
    pub(super) fn run_line_command(
        &mut self,
        command: LineCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.text_in_use() else {
            return;
        };
        let review = (self.source_editors.values())
            .find(|source| source.input == editor)
            .and_then(|source| Some((source.place.group, source.place.review?)));
        // The keyboard stays, for example in the search field, while the user
        // only looks at the text.
        let only_looks = matches!(
            command,
            LineCommand::FindNext | LineCommand::FindPrevious | LineCommand::Scroll(_)
        );
        if !only_looks {
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
        match command {
            LineCommand::FindNext => self.find_again(true, window, cx),
            LineCommand::FindPrevious => self.find_again(false, window, cx),
            LineCommand::Indent => shift_lines(&Indent, &editor, window, cx),
            LineCommand::Outdent => shift_lines(&Outdent, &editor, window, cx),
            LineCommand::Cut => dispatch(&Cut, &editor, window, cx),
            LineCommand::Copy => dispatch(&Copy, &editor, window, cx),
            LineCommand::Paste => dispatch(&Paste, &editor, window, cx),
            LineCommand::Undo => dispatch(&Undo, &editor, window, cx),
            LineCommand::Redo => dispatch(&Redo, &editor, window, cx),
            LineCommand::SelectAll => dispatch(&SelectAll, &editor, window, cx),
            LineCommand::Scroll(lines) => {
                match review.and_then(|review| self.reviews.get(&review)) {
                    Some(review) => review.scroll_by(lines),
                    None => editor.update(cx, |editor, cx| scroll_by(lines, editor, cx)),
                }
                cx.notify();
            }
            LineCommand::ExpandSelection => {
                let growth = &mut self.growth;
                let grown = editor.update(cx, |editor, cx| growth.grow(editor, cx));
                self.tell_refusal(grown);
            }
            LineCommand::ShrinkSelection => {
                let growth = &mut self.growth;
                let shrunk = editor.update(cx, |editor, cx| growth.shrink(editor, cx));
                self.tell_refusal(shrunk);
            }
            LineCommand::Fold(command) => {
                let folded = if review.is_some() {
                    Err("A review hides unchanged lines itself")
                } else {
                    editor.update(cx, |editor, cx| fold(command, editor, cx))
                };
                self.tell_refusal(folded);
            }
            // The library does not export these two actions.
            LineCommand::AddCaret(place @ (NewCaret::Above | NewCaret::Below)) => {
                let name = if place == NewCaret::Above {
                    "input::AddCursorAbove"
                } else {
                    "input::AddCursorBelow"
                };
                if let Ok(action) = cx.build_action(name, None) {
                    dispatch(action.as_ref(), &editor, window, cx);
                }
            }
            LineCommand::AddCaret(NewCaret::NextMatch) => {
                let added = editor.update(cx, select_next_match);
                self.tell_refusal(added);
            }
            LineCommand::AddCaret(NewCaret::AllMatches) => {
                let added = editor.update(cx, select_all_matches);
                self.tell_refusal(added);
            }
            LineCommand::Edit(edit) => {
                let edited = edit_lines(edit, &editor, window, cx);
                self.tell_refusal(edited);
            }
        }
    }

    /// Says in the status bar why a command did nothing.
    fn tell_refusal(&mut self, result: Result<(), &'static str>) {
        if let Err(reason) = result {
            self.platform.shell_mut().set_status(reason);
        }
    }
}

/// Scrolls `editor` down by `lines`, or up by so many less than none.
fn scroll_by(lines: i32, editor: &mut EditorState, cx: &mut Context<EditorState>) {
    if let Some(height) = editor.line_height() {
        editor.scroll_by_y_f64(-f64::from(lines) * f64::from(f32::from(height)), cx);
    }
}

/// Copies the lines of the carets of `input` when nothing is selected, and
/// deletes them when it `cuts`. Returns whether nothing was selected. The
/// component would then put an empty text on the clipboard.
pub(super) fn copy_lines(
    input: &Entity<EditorState>,
    cuts: bool,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let editor = input.read(cx);
    let carets = editor.selections();
    if carets.iter().any(|(selected, _)| !selected.is_empty()) {
        return false;
    }
    if cuts && !editor.is_editable() {
        return true;
    }
    let text = editor.text();
    let mut lines: Vec<_> = (carets.iter())
        .map(|(caret, _)| text.offset_to_point(caret.start).row)
        .collect();
    lines.sort_unstable();
    lines.dedup();
    let lines: Vec<_> = (lines.into_iter())
        .map(|line| text.line_start_offset(line)..text.line_start_offset(line + 1))
        .collect();
    let mut copied = String::new();
    for line in &lines {
        copied.extend(text.slice(line.clone()).chunks());
    }
    if !copied.ends_with('\n') {
        copied.push('\n');
    }
    let copied = ClipboardItem::new_string_with_metadata(copied, WHOLE_LINES.into());
    cx.write_to_clipboard(copied);
    if cuts && lines.len() == 1 {
        let _ = edit_lines(LineEdit::Delete, input, window, cx);
    } else if cuts {
        input.update(cx, |editor, cx| {
            editor.set_selections(lines.into_iter().map(|line| (line, false)).collect(), cx)
        });
        dispatch(&Delete, input, window, cx);
    }
    true
}

/// Puts lines that were copied without a selection above the line of the caret of
/// `input`. Returns whether the clipboard holds some and nothing is selected.
pub(super) fn paste_lines(input: &Entity<EditorState>, window: &mut Window, cx: &mut App) -> bool {
    let lines = (cx.read_from_clipboard())
        .filter(|item| item.metadata().is_some_and(|kind| kind == WHOLE_LINES))
        .and_then(|item| item.text());
    let Some(lines) = lines else {
        return false;
    };
    input.update(cx, |editor, cx| {
        let carets = editor.selections();
        let [(caret, _)] = &carets[..] else {
            return false;
        };
        if !caret.is_empty() || !editor.is_editable() {
            return false;
        }
        let line = editor.text().offset_to_point(caret.start).row;
        let start = editor.text().line_start_offset(line);
        let lines = LineBreak::of_rope(editor.text()).apply(&lines).into_owned();
        let caret = caret.start + lines.len();
        sources::exchange(editor, start..start, lines, window, cx);
        editor.set_selected_range(caret..caret, cx);
        true
    })
}

/// Folds blocks of `editor`, or opens them. A caret that would be in a line that
/// is hidden goes to the line that stays.
fn fold(
    command: FoldCommand,
    editor: &mut EditorState,
    cx: &mut Context<EditorState>,
) -> Result<(), &'static str> {
    let line = editor.cursor_position().line as usize;
    let folded = editor.display_map().folded_ranges().to_vec();
    let text = editor.text().clone();
    let is_around = |block: &&FoldRange| sources::is_around(block, line, &text);
    match command {
        FoldCommand::Fold => {
            // The candidates are in the order of their first lines, so the last
            // one around the caret is the innermost.
            let hides = |block: &&FoldRange| block.start_line + 1 < block.end_line;
            let block = (editor.fold_candidates().iter().rev())
                .filter(is_around)
                .find(|block| hides(block) && !folded.contains(block))
                .ok_or("There is no block to fold here")?;
            editor.set_folded(block.start_line, true, cx);
        }
        FoldCommand::Unfold => {
            let block = (folded.iter().find(is_around)).ok_or("Nothing is folded here")?;
            editor.set_folded(block.start_line, false, cx);
        }
        FoldCommand::FoldAll => editor.fold_all(cx),
        FoldCommand::UnfoldAll => editor.unfold_all(cx),
    }
    if !leave_hidden_line(editor, cx) {
        let caret = editor.cursor();
        editor.set_selected_range(caret..caret, cx);
    }
    sources::scroll_to_caret(editor, 0, cx);
    Ok(())
}

/// Folds the block that starts at `line`, or opens it.
pub(super) fn toggle_fold(editor: &mut EditorState, line: usize, cx: &mut Context<EditorState>) {
    let is_folded = editor.display_map().is_folded_at(line);
    editor.set_folded(line, !is_folded, cx);
    leave_hidden_line(editor, cx);
}

/// Moves a caret in a line that is hidden to the line that stays. Returns whether
/// it was in one.
fn leave_hidden_line(editor: &mut EditorState, cx: &mut Context<EditorState>) -> bool {
    let line = editor.cursor_position().line as usize;
    let hidden_in = (editor.display_map().folded_ranges().iter())
        .find(|block| block.start_line < line && line < block.end_line)
        .map(|block| block.start_line);
    let Some(first) = hidden_in else {
        return false;
    };
    let position = Position::new(first as u32, u32::MAX);
    let caret = editor.text().position_to_offset(&position);
    editor.set_selected_range(caret..caret, cx);
    true
}

/// Adds the next place of `editor` with the text that is selected last. With
/// nothing selected, selects the words at the carets.
fn select_next_match(
    editor: &mut EditorState,
    cx: &mut Context<EditorState>,
) -> Result<(), &'static str> {
    let text = editor.text().to_string();
    let selected = editor.selected_range();
    let known = editor.selections();
    if selected.is_empty() {
        let words: Vec<_> = (known.into_iter())
            .filter_map(|(caret, _)| Some((word_at(&text, caret.end)?, false)))
            .collect();
        if words.is_empty() {
            return Err("There is no word at the caret");
        }
        editor.set_selections(words, cx);
        cx.notify();
        return Ok(());
    }
    let places = places_like(&text, &selected);
    let (before, after) =
        places.split_at(places.partition_point(|place| place.start < selected.end));
    let next = (after.iter().chain(before))
        .find(|place| known.iter().all(|(range, _)| range != *place))
        .ok_or("Every place with this text is selected")?;
    editor.add_selection(next.clone(), cx);
    Ok(())
}

/// Selects every place of `editor` with the text that is selected, or with the
/// word at the caret. The page stays where it is.
fn select_all_matches(
    editor: &mut EditorState,
    cx: &mut Context<EditorState>,
) -> Result<(), &'static str> {
    let text = editor.text().to_string();
    let selected = match editor.selected_range() {
        caret if caret.is_empty() => {
            word_at(&text, caret.start).ok_or("There is no word at the caret")?
        }
        selected => selected,
    };
    let others = places_like(&text, &selected).into_iter();
    let others = others.filter(|place| *place != selected).take(MAX_CARETS);
    let all = std::iter::once(selected.clone()).chain(others);
    let page = editor.scroll_offset();
    editor.set_selections(all.map(|place| (place, false)).collect(), cx);
    editor.set_scroll_offset(page, cx);
    cx.notify();
    Ok(())
}

/// Runs the editor component's `action` on `editor`.
pub(super) fn dispatch(
    action: &dyn Action,
    editor: &Entity<EditorState>,
    window: &mut Window,
    cx: &mut App,
) {
    let focus = editor.read(cx).focus_handle(cx);
    focus.dispatch_action(action, window, cx);
}

/// Runs the editor component's `action`, which changes the selected lines, on
/// `editor`, without it reaching the line a selection only ends before.
pub(super) fn shift_lines(
    action: &dyn Action,
    editor: &Entity<EditorState>,
    window: &mut Window,
    cx: &mut App,
) {
    let (selection, reversed, line_break) = {
        let state = editor.read(cx);
        let selection = state.selected_range();
        let mut before = state.text().bytes_at(selection.end);
        let line_break = match (before.prev(), before.prev()) {
            _ if selection.is_empty() => 0,
            (Some(b'\n'), Some(b'\r')) => 2,
            (Some(b'\n'), _) => 1,
            _ => 0,
        };
        (selection, state.is_selection_reversed(), line_break)
    };
    let focus = editor.read(cx).focus_handle(cx);
    if line_break == 0 {
        focus.dispatch_action(action, window, cx);
        return;
    }
    let kept = selection.start..selection.end - line_break;
    editor.update(cx, |editor, cx| {
        editor.set_selected_range_with_direction(kept, reversed, cx)
    });
    focus.dispatch_action(action, window, cx);
    editor.update(cx, |editor, cx| {
        let shifted = editor.selected_range();
        let restored = shifted.start..shifted.end + line_break;
        editor.set_selected_range_with_direction(restored, reversed, cx)
    });
}

/// Changes the lines `editor` has selected as `edit` says.
fn edit_lines(
    edit: LineEdit,
    editor: &Entity<EditorState>,
    window: &mut Window,
    cx: &mut App,
) -> Result<(), &'static str> {
    let (text, selection, reversed) = {
        let state = editor.read(cx);
        (
            state.text().to_string(),
            state.selected_range(),
            state.is_selection_reversed(),
        )
    };
    let change = edit.apply(&text, selection)?;
    editor.update(cx, |editor, cx| {
        sources::exchange(editor, change.range, change.replacement, window, cx);
        editor.set_selected_range_with_direction(change.selection, reversed, cx);
    });
    Ok(())
}
