//! Editing commands on the active source's editor: Undo, Redo, Select All, the
//! clipboard commands Cut, Copy and Paste, Indent and Outdent, and the commands
//! on whole lines. Copy and Select All also work on the text of a view, and so do
//! Find Next and Find Previous. Folding code, adding carets and growing the
//! selection are here too.
//!
//! The editor component undoes, selects, indents and uses the clipboard itself,
//! so those commands ask it through its own actions. It changes the line of a
//! selection's end even when the selection ends at the start of that line, so for
//! Indent and Outdent the selection is shortened by its last line break and
//! lengthened again afterwards. The commands on whole lines are computed by
//! [`LineEdit`](retrowork_platform::LineEdit) from the text and the selection
//! and applied as one replacement, so one undo reverts each of them. They keep
//! the selection's direction. Either way the editor takes the keyboard first,
//! so a command chosen from a menu leaves it ready for typing.

use super::*;
use gpui::{
    Action,
    component::input::{
        Copy, Cut, EditorState, FoldRange, Indent, Outdent, Paste, Position, Redo, RopeExt as _,
        SelectAll, Undo,
    },
};
use retrowork_platform::{FoldCommand, LineCommand, LineEdit, NewCaret, places_like, word_at};

/// Most carets that one command makes. Each edit goes to every one of them.
const MAX_CARETS: usize = 1000;

impl Workbench {
    /// Carries out `command` in the text of the view that has the keyboard, or
    /// else in the active source's editor, if there is one.
    pub(super) fn run_line_command(
        &mut self,
        command: LineCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = (self.focused_text.as_ref()).and_then(|prefix| self.texts.get(prefix));
        let source = || {
            let document = self.platform.shell().active_document()?;
            Some(self.source_editors.get(&document.id)?.input.clone())
        };
        let Some(editor) = text.map(|text| text.input.clone()).or_else(source) else {
            return;
        };
        let in_review = (self.source_editors.values())
            .any(|source| source.input == editor && source.place.review.is_some());
        // The search field keeps the keyboard while the user goes on from there.
        let is_search = matches!(command, LineCommand::FindNext | LineCommand::FindPrevious);
        if !is_search {
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
        match command {
            LineCommand::FindNext => self.find_again(true, window, cx),
            LineCommand::FindPrevious => self.find_again(false, window, cx),
            LineCommand::Indent => shift_lines(&Indent, &editor, window, cx),
            LineCommand::Outdent => shift_lines(&Outdent, &editor, window, cx),
            // With nothing selected the component would put an empty text on
            // the clipboard and lose what it held.
            LineCommand::Cut | LineCommand::Copy if editor.read(cx).selected_range().is_empty() => {
                (self.platform.shell_mut()).set_status("Nothing is selected");
            }
            LineCommand::Cut => dispatch(&Cut, &editor, window, cx),
            LineCommand::Copy => dispatch(&Copy, &editor, window, cx),
            LineCommand::Paste => dispatch(&Paste, &editor, window, cx),
            LineCommand::Undo => dispatch(&Undo, &editor, window, cx),
            LineCommand::Redo => dispatch(&Redo, &editor, window, cx),
            LineCommand::SelectAll => dispatch(&SelectAll, &editor, window, cx),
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
                let folded = if in_review {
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

/// Folds blocks of `editor`, or opens them. A caret that would be in a line that
/// is hidden goes to the line that stays.
fn fold(
    command: FoldCommand,
    editor: &mut EditorState,
    cx: &mut Context<EditorState>,
) -> Result<(), &'static str> {
    let line = editor.cursor_position().line as usize;
    let folded = editor.display_map().folded_ranges().to_vec();
    let is_around = |block: &&FoldRange| (block.start_line..=block.end_line).contains(&line);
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
    let hidden_in = (editor.display_map().folded_ranges().iter())
        .find(|block| block.start_line < line && line < block.end_line)
        .map(|block| block.start_line);
    let position = match hidden_in {
        Some(first) => Position::new(first as u32, u32::MAX),
        None => editor.cursor_position(),
    };
    let caret = editor.text().position_to_offset(&position);
    editor.set_selected_range(caret..caret, cx);
    sources::scroll_to_caret(editor, 0, cx);
    Ok(())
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
fn dispatch(
    action: &dyn Action,
    editor: &Entity<EditorState>,
    window: &mut Window,
    cx: &mut Context<Workbench>,
) {
    let focus = editor.read(cx).focus_handle(cx);
    focus.dispatch_action(action, window, cx);
}

/// Runs the editor component's `action`, which changes the selected lines, on
/// `editor`, without it reaching the line a selection only ends before.
fn shift_lines(
    action: &dyn Action,
    editor: &Entity<EditorState>,
    window: &mut Window,
    cx: &mut Context<Workbench>,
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
    cx: &mut Context<Workbench>,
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
