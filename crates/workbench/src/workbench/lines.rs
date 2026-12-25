//! Editing commands on the active source's editor: Undo, Redo, Select All, the
//! clipboard commands Cut, Copy and Paste, and on lines Indent, Outdent, Toggle
//! Comment, Duplicate Line, Move Line Up and Down, and Delete Line. Copy and
//! Select All also work on the text of a view.
//!
//! The editor component does all but the last five itself, so those commands
//! ask it through its own actions. It changes the line of a selection's end
//! even when the selection ends at the start of that line, so for Indent and
//! Outdent the selection is shortened by its last line break and lengthened
//! again afterwards. The others are computed by
//! [`LineEdit`](retrowork_platform::LineEdit) from the text and the selection
//! and applied as one replacement, so one undo reverts each of them. They keep
//! the selection's direction. Either way the editor takes the keyboard first,
//! so a command chosen from a menu leaves it ready for typing.

use super::*;
use gpui::{
    Action,
    component::input::{Copy, Cut, EditorState, Indent, Outdent, Paste, Redo, SelectAll, Undo},
};
use retrowork_platform::{LineCommand, LineEdit};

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
        editor.update(cx, |editor, cx| editor.focus(window, cx));
        match command {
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
            LineCommand::Edit(edit) => {
                if let Err(reason) = edit_lines(edit, &editor, window, cx) {
                    self.platform.shell_mut().set_status(reason);
                }
            }
        }
    }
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
