//! Going from tab to tab, closing several at once and opening a closed one again.

use std::collections::VecDeque;

use serde_json::Value;

use crate::{
    ActivationContext, ActivationError, CommandDefinition, CommandError, CommandId, Document,
    DocumentId, DocumentKind, FocusTarget, MenuContext, MenuId, Shell,
    core::{MENU_FILE, MENU_WINDOW},
};

/// Brings the tab on the right of the current one to the front (Window > Next Tab,
/// Ctrl+Page Down). After the last comes the first.
pub const COMMAND_NEXT: &str = "view.next-tab";
/// Brings the tab on the left to the front (Window > Previous Tab, Ctrl+Page Up).
pub const COMMAND_PREVIOUS: &str = "view.previous-tab";
/// Brings the tab to the front that was used before the current one (Window > Last
/// Used Tab, Ctrl+Tab). Repeated while Ctrl is held, it goes on to the one used
/// before that.
pub const COMMAND_LAST_USED: &str = "view.last-used-tab";
/// Goes through the tabs in the order of their use the other way round
/// (Ctrl+Shift+Tab).
pub const COMMAND_LONGEST_UNUSED: &str = "view.longest-unused-tab";
/// Moves the current tab one place to the right (Ctrl+Shift+Page Down).
pub const COMMAND_MOVE_RIGHT: &str = "view.move-tab-right";
/// Moves the current tab one place to the left (Ctrl+Shift+Page Up).
pub const COMMAND_MOVE_LEFT: &str = "view.move-tab-left";
/// Closes the tabs beside the current one (File > Close Others).
pub const COMMAND_CLOSE_OTHERS: &str = "workbench.close-other-documents";
/// Closes every tab of the group (File > Close All).
pub const COMMAND_CLOSE_ALL: &str = "workbench.close-all-documents";
/// Opens the tab again that was closed last (File > Reopen Closed Tab,
/// Ctrl+Alt+Shift+T).
pub const COMMAND_REOPEN: &str = "workbench.reopen-document";

/// How many closed documents are remembered.
const MAX_CLOSED: usize = 100;

/// A document that was closed.
#[derive(Debug)]
struct ClosedDocument {
    kind: DocumentKind,
    resource: String,
    /// Its own state, such as where the caret was.
    state: Option<Value>,
    /// Whether Reopen Closed Tab still has to bring it back.
    missed: bool,
}

/// The documents with a tab that were closed since the start, the last one last.
#[derive(Debug, Default)]
pub(crate) struct ClosedDocuments(VecDeque<ClosedDocument>);

impl ClosedDocuments {
    /// Remembers `document`, whose tab closes.
    pub fn add(&mut self, document: &Document) {
        if !document.provider.reopen_with_session() {
            return;
        }
        let Document { kind, resource, .. } = document;
        (self.0).retain(|closed| closed.kind != *kind || closed.resource != *resource);
        self.0.push_back(ClosedDocument {
            kind: kind.clone(),
            resource: resource.clone(),
            state: document.provider.persisted_state(),
            missed: true,
        });
        if self.0.len() > MAX_CLOSED {
            self.0.pop_front();
        }
    }

    /// Notes that the last one gave way to another document, so that nobody
    /// misses its tab.
    pub fn gave_way(&mut self) {
        if let Some(closed) = self.0.back_mut() {
            closed.missed = false;
        }
    }

    /// The state that a document had when it was closed.
    pub fn state(&self, kind: &DocumentKind, resource: &str) -> Option<&Value> {
        (self.0.iter())
            .find(|closed| closed.kind == *kind && closed.resource == resource)
            .and_then(|closed| closed.state.as_ref())
    }
}

impl Shell {
    fn has_tab(&self, kind: &DocumentKind, resource: &str) -> bool {
        (self.find_document(kind, resource))
            .is_some_and(|index| !self.has_no_tab(self.documents()[index].id))
    }

    /// Opens the tab again that was closed last. Returns whether there is one.
    fn reopen_closed_tab(&mut self) -> bool {
        while let Some(closed) = (self.closed.0.iter_mut().rev()).find(|closed| closed.missed) {
            closed.missed = false;
            let (kind, resource) = (closed.kind.clone(), closed.resource.clone());
            if !self.has_tab(&kind, &resource) {
                self.open_document(kind, resource);
                return true;
            }
        }
        false
    }

    /// Closes the tabs of the focused group except `kept` and those that have
    /// unsaved edits or are busy.
    fn close_tabs(&mut self, kept: Option<DocumentId>) {
        let group = self.editor_groups().focused();
        let (id, front) = (group.id(), group.active());
        // The one in front goes last, so that the others stay behind it.
        let (last, mut tabs): (Vec<_>, Vec<_>) = (group.tabs().iter().copied())
            .filter(|tab| Some(*tab) != kept)
            .partition(|tab| Some(*tab) == front);
        tabs.extend(last);
        let all = tabs.len();
        let closed = (tabs.into_iter())
            .filter(|tab| self.can_close_tab(id, *tab) && self.close_tab(id, *tab))
            .count();
        let documents = if closed == 1 { "document" } else { "documents" };
        let kept = match all - closed {
            0 => String::new(),
            1 => "; 1 is unsaved or busy and stays open".to_owned(),
            kept => format!("; {kept} are unsaved or busy and stay open"),
        };
        self.set_status(format!("Closed {closed} {documents}{kept}"));
    }
}

/// Registers the commands of this module with their menu items and shortcuts.
pub(crate) fn contribute(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    contribute_steps(cx)?;
    contribute_closing(cx)?;
    for (command, words) in [
        (COMMAND_NEXT, &["right", "document"] as &[_]),
        (COMMAND_PREVIOUS, &["left", "document"] as &[_]),
        (COMMAND_LAST_USED, &["recent", "switch", "document"] as &[_]),
        (COMMAND_CLOSE_OTHERS, &["tabs"] as &[_]),
        (COMMAND_CLOSE_ALL, &["tabs"] as &[_]),
        (COMMAND_REOPEN, &["undo close", "document"] as &[_]),
    ] {
        cx.command_keywords(&CommandId::literal(command), words)?;
    }
    Ok(())
}

/// Registers the commands that go to another tab or move the current one.
fn contribute_steps(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    type Step = fn(&mut Shell);
    let steps: [(&'static str, &str, &str, Step); 6] = [
        (COMMAND_LAST_USED, "Last Used Tab", "ctrl-tab", |shell| {
            shell.pass_tabs(true);
        }),
        (COMMAND_NEXT, "Next Tab", "ctrl-pagedown", |shell| {
            shell.show_tab_beside(true);
        }),
        (COMMAND_PREVIOUS, "Previous Tab", "ctrl-pageup", |shell| {
            shell.show_tab_beside(false);
        }),
        (
            COMMAND_LONGEST_UNUSED,
            "Longest Unused Tab",
            "ctrl-shift-tab",
            |shell| shell.pass_tabs(false),
        ),
        (
            COMMAND_MOVE_RIGHT,
            "Move Tab Right",
            "ctrl-shift-pagedown",
            |shell| shell.shift_tab(true),
        ),
        (
            COMMAND_MOVE_LEFT,
            "Move Tab Left",
            "ctrl-shift-pageup",
            |shell| shell.shift_tab(false),
        ),
    ];
    for (place, (id, title, chord, step)) in steps.into_iter().enumerate() {
        let command = CommandId::literal(id);
        cx.register_command(
            CommandDefinition::new(command.clone(), title, move |cx| {
                step(cx.shell);
                cx.shell.request_focus(FocusTarget::DocumentEditor);
                Ok(())
            })
            .available_when(|shell, _, _| several_tabs(shell))
            .hide_when_unavailable(),
        )?;
        // The others are found by their shortcuts and in the command palette.
        if place < 3 {
            let item = id.trim_start_matches("view.");
            let (menu, order) = (MenuId::literal(MENU_WINDOW), 300 + place as i32);
            cx.menu_item(menu, item, title, command.clone(), None, order)?;
        }
        cx.key_binding(chord, command, None)?;
    }
    Ok(())
}

/// Registers the commands that close several tabs and open a closed one again.
fn contribute_closing(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let others = CommandDefinition::new(
        CommandId::literal(COMMAND_CLOSE_OTHERS),
        "Close Others",
        |cx| {
            let kept = cx.shell.editor_groups().focused().active();
            cx.shell.close_tabs(kept);
            Ok(())
        },
    )
    .available_when(|shell, _, _| several_tabs(shell));
    let all = CommandDefinition::new(CommandId::literal(COMMAND_CLOSE_ALL), "Close All", |cx| {
        cx.shell.close_tabs(None);
        Ok(())
    })
    .available_when(|shell, _, _| match shell.front_document() {
        Some(_) => Ok(()),
        None => Err("No document to close".to_owned()),
    });
    let reopen = CommandDefinition::new(
        CommandId::literal(COMMAND_REOPEN),
        "Reopen Closed Tab",
        |cx| {
            if !cx.shell.reopen_closed_tab() {
                return Err(CommandError::failed("No tab was closed"));
            }
            cx.shell.request_focus(FocusTarget::DocumentEditor);
            Ok(())
        },
    )
    .available_when(|shell, _, _| {
        let closed = shell
            .closed
            .0
            .iter()
            .any(|closed| closed.missed && !shell.has_tab(&closed.kind, &closed.resource));
        (closed.then_some(())).ok_or_else(|| "No tab was closed".to_owned())
    });
    // After Close, which the File menu and the menu of a tab have as well.
    for (order, item, title, id, definition) in [
        (
            1,
            "close-others",
            "Close Others",
            COMMAND_CLOSE_OTHERS,
            others,
        ),
        (2, "close-all", "Close All", COMMAND_CLOSE_ALL, all),
        (3, "reopen-tab", "Reopen Closed Tab", COMMAND_REOPEN, reopen),
    ] {
        let command = CommandId::literal(id);
        cx.register_command(definition)?;
        let file = MenuId::literal(MENU_FILE);
        cx.menu_item(file, item, title, command.clone(), None, 200 + order)?;
        cx.context_menu_item(MenuContext::Tab, item, title, command, None, 200 + order)?;
    }
    let reopen = CommandId::literal(COMMAND_REOPEN);
    cx.key_binding("ctrl-alt-shift-t", reopen, None)
}

fn several_tabs(shell: &Shell) -> Result<(), String> {
    let several = shell.editor_groups().focused().tabs().len() > 1;
    (several.then_some(())).ok_or_else(|| "There is no other tab".to_owned())
}
