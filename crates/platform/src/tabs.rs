//! Going from tab to tab, keeping some, closing several at once and opening a
//! closed one again.

use std::{collections::VecDeque, ffi::OsStr, path::Path};

use serde_json::{Value, json};

use crate::{
    ActivationContext, ActivationError, Choice, CommandContext, CommandDefinition, CommandError,
    CommandId, Document, DocumentId, DocumentKind, EditorGroup, FocusTarget, MenuContext, MenuId,
    Shell,
    core::{MENU_FILE, MENU_WINDOW},
    document_file,
    document_session::ExternalChange,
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
/// Brings the tab of the document named by `kind` and `resource` arguments to
/// the front (Window > Go to Tab).
pub const COMMAND_GO_TO: &str = "view.go-to-tab";
/// Pins the current tab or lets it go (Window > Pin Tab). Pinned tabs are the
/// first ones, and the commands that close several leave them open.
pub const COMMAND_PIN: &str = "view.pin-tab";
/// Moves the current tab one place to the right (Ctrl+Shift+Page Down).
pub const COMMAND_MOVE_RIGHT: &str = "view.move-tab-right";
/// Moves the current tab one place to the left (Ctrl+Shift+Page Up).
pub const COMMAND_MOVE_LEFT: &str = "view.move-tab-left";
/// Closes the tabs beside the current one that are not pinned (File > Close
/// Others).
pub const COMMAND_CLOSE_OTHERS: &str = "workbench.close-other-documents";
/// Closes every tab of the group that is not pinned (File > Close All).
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

    /// Forgets a document, as if it had never been open.
    pub fn forget(&mut self, kind: &DocumentKind, resource: &str) {
        (self.0).retain(|closed| closed.kind != *kind || closed.resource != resource);
    }

    /// Opens the files at `source` from `destination` from now on.
    pub fn moved(&mut self, source: &Path, destination: &Path) {
        for closed in &mut self.0 {
            let path = document_file::moved_path(closed.resource.as_ref(), source, destination);
            if let Some(path) = path.as_deref().and_then(Path::to_str) {
                path.clone_into(&mut closed.resource);
            }
        }
    }

    /// The state that a document had when it was closed.
    pub fn state(&self, kind: &DocumentKind, resource: &str) -> Option<&Value> {
        (self.0.iter())
            .find(|closed| closed.kind == *kind && closed.resource == resource)
            .and_then(|closed| closed.state.as_ref())
    }
}

/// How the tab of a document is named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabName {
    /// The document of the tab.
    pub document: DocumentId,
    /// The title of the document, with a mark while it has unsaved edits.
    pub title: String,
    /// What stands behind the title: the folders that tell its file apart from
    /// another one of this title, and that the file is gone.
    pub detail: Option<String>,
}

/// For each tab, given its title and file, the fewest last folders of its file
/// that no other tab of the same title shares, such as `app/src`. `None` for
/// a tab whose title is unique or that has no file.
fn distinguishing_folders(tabs: &[(&str, Option<&Path>)]) -> Vec<Option<String>> {
    fn folders(path: Option<&Path>) -> Vec<&OsStr> {
        (path.and_then(Path::parent))
            .map(|folder| folder.iter().rev().collect())
            .unwrap_or_default()
    }
    tabs.iter()
        .enumerate()
        .map(|(index, &(title, path))| {
            let own = folders(Some(path?));
            let others: Vec<_> = (tabs.iter().enumerate())
                .filter(|&(other, &(name, _))| other != index && name == title)
                .map(|(_, &(_, path))| folders(path))
                .collect();
            if others.is_empty() {
                return None;
            }
            let depth = (1..=own.len()).find(|&depth| {
                others
                    .iter()
                    .all(|other| other.get(..depth) != Some(&own[..depth]))
            })?;
            let shown: Vec<_> = own[..depth]
                .iter()
                .rev()
                .map(|part| part.to_string_lossy())
                .collect();
            Some(shown.join("/"))
        })
        .collect()
}

impl Shell {
    /// How the tabs of `group` are named, in their order.
    pub fn tab_names(&self, group: &EditorGroup) -> Vec<TabName> {
        let documents: Vec<_> = (group.tabs().iter())
            .filter_map(|id| self.document(*id))
            .collect();
        let folders = distinguishing_folders(
            &(documents.iter())
                .map(|document| (document.title.as_str(), document.backing_file()))
                .collect::<Vec<_>>(),
        );
        (documents.into_iter().zip(folders))
            .map(|(document, folder)| {
                let is_gone = (document.provider.session())
                    .is_some_and(|it| it.status().external == Some(ExternalChange::Removed));
                let gone = is_gone.then(|| "deleted".to_owned());
                let detail: Vec<_> = folder.into_iter().chain(gone).collect();
                TabName {
                    document: document.id,
                    title: if document.provider.can_close().is_err() {
                        format!("{} *", document.title)
                    } else {
                        document.title.clone()
                    },
                    detail: (!detail.is_empty()).then(|| detail.join(" · ")),
                }
            })
            .collect()
    }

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

    /// The tabs of the focused group that are closed together: all but `kept`
    /// and the pinned ones.
    fn loose_tabs(&self, kept: Option<DocumentId>) -> Vec<DocumentId> {
        let group = self.editor_groups().focused();
        (group.tabs()[group.pinned_tabs().len()..].iter().copied())
            .filter(|tab| Some(*tab) != kept)
            .collect()
    }

    /// Closes the tabs of the focused group except `kept`, the pinned ones and
    /// those that have unsaved edits or are busy.
    fn close_tabs(&mut self, kept: Option<DocumentId>) {
        let group = self.editor_groups().focused();
        let (id, front) = (group.id(), group.active());
        // The one in front goes last, so that the others stay behind it.
        let (last, mut tabs): (Vec<_>, Vec<_>) =
            (self.loose_tabs(kept).into_iter()).partition(|tab| Some(*tab) == front);
        tabs.extend(last);
        let all = tabs.len();
        let closed = (tabs.into_iter())
            .filter(|tab| self.can_close_tab(id, *tab) && self.close_tab(id, *tab))
            .count();
        let kept = match all - closed {
            0 => String::new(),
            1 => "; 1 is unsaved or busy and stays open".to_owned(),
            kept => format!("; {kept} are unsaved or busy and stay open"),
        };
        self.set_status(format!(
            "Closed {}{kept}",
            crate::counted(closed, "document")
        ));
    }
}

/// Registers the commands of this module with their menu items and shortcuts.
pub(crate) fn contribute(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    contribute_steps(cx)?;
    contribute_choice(cx)?;
    contribute_closing(cx)?;
    for (command, words) in [
        (COMMAND_GO_TO, &["switch", "list", "document"] as &[_]),
        (COMMAND_PIN, &["keep", "unpin", "document"] as &[_]),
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

/// The tabs of the focused group, for the user to choose one.
fn tab_choices(shell: &Shell) -> Vec<Choice> {
    let group = shell.editor_groups().focused();
    (shell.tab_names(group).into_iter())
        .filter_map(|tab| {
            let Document { kind, resource, .. } = shell.document(tab.document)?;
            Some(Choice {
                id: format!("{kind}:{resource}"),
                label: match tab.detail {
                    Some(detail) => format!("{} ({detail})", tab.title),
                    None => tab.title,
                },
                args: json!({ "kind": kind, "resource": resource }),
                selected: group.active() == Some(tab.document),
                unavailable: None,
            })
        })
        .collect()
}

/// Goes to the document that the arguments name.
fn go_to_tab(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    let text = |name| cx.args.and_then(|args| args.get(name)?.as_str());
    let (Some(kind), Some(resource)) = (text("kind"), text("resource")) else {
        return Err(CommandError::failed("Choose a tab"));
    };
    let kind = DocumentKind::new(kind).map_err(|error| CommandError::failed(error.to_string()))?;
    let resource = resource.to_owned();
    cx.shell.open_document(kind, resource);
    cx.shell.request_focus(FocusTarget::DocumentEditor);
    Ok(())
}

/// Registers the commands that go to a tab of the user's choice and pin one.
fn contribute_choice(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let go_to = CommandDefinition::new(CommandId::literal(COMMAND_GO_TO), "Go to Tab", go_to_tab)
        .requires_arguments()
        .choices(|shell, _| tab_choices(shell))
        .available_when(|shell, _, _| several_tabs(shell))
        .hide_when_unavailable();
    let pin = CommandDefinition::new(CommandId::literal(COMMAND_PIN), "Pin Tab", |cx| {
        let group = cx.shell.editor_groups().focused();
        if let (id, Some(front)) = (group.id(), group.active()) {
            let pinned = group.is_pinned(front);
            cx.shell.pin_tab(id, front, !pinned);
        }
        Ok(())
    })
    .available_when(|shell, _, _| match shell.front_document() {
        Some(_) => Ok(()),
        None => Err("No document is open".to_owned()),
    })
    .checked_when(|shell| {
        let group = shell.editor_groups().focused();
        group.active().is_some_and(|front| group.is_pinned(front))
    });
    cx.register_command(go_to)?;
    cx.register_command(pin)?;
    let window = MenuId::literal(MENU_WINDOW);
    for (order, item, title, command) in [
        (303, "go-to-tab", "Go to Tab", COMMAND_GO_TO),
        (304, "pin-tab", "Pin Tab", COMMAND_PIN),
    ] {
        let command = CommandId::literal(command);
        cx.menu_item(window.clone(), item, title, command, None, order)?;
    }
    let pin = CommandId::literal(COMMAND_PIN);
    cx.context_menu_item(MenuContext::Tab, "pin-tab", "Pin Tab", pin, None, 300)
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
    .available_when(|shell, _, _| {
        several_tabs(shell)?;
        loose_tabs(shell, shell.editor_groups().focused().active())
    });
    let all = CommandDefinition::new(CommandId::literal(COMMAND_CLOSE_ALL), "Close All", |cx| {
        cx.shell.close_tabs(None);
        Ok(())
    })
    .available_when(|shell, _, _| match shell.front_document() {
        Some(_) => loose_tabs(shell, None),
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

fn loose_tabs(shell: &Shell, kept: Option<DocumentId>) -> Result<(), String> {
    let some = !shell.loose_tabs(kept).is_empty();
    (some.then_some(())).ok_or_else(|| "The tabs are pinned".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_file_that_moved_opens_from_its_new_path() {
        let closed = |resource: &str| ClosedDocument {
            kind: DocumentKind::literal("test.file"),
            resource: resource.to_owned(),
            state: None,
            missed: true,
        };
        let mut documents = ClosedDocuments([closed("/a/b/c.rs"), closed("/a/bc.rs")].into());
        documents.moved("/a/b".as_ref(), "/z".as_ref());
        let paths: Vec<_> = (documents.0.iter())
            .map(|closed| closed.resource.as_str())
            .collect();
        assert_eq!(paths, ["/z/c.rs", "/a/bc.rs"]);
    }

    #[test]
    fn tabs_of_the_same_name_show_the_folders_that_differ() {
        let alpha = Path::new("/work/alpha/src/main.rs");
        let beta = Path::new("/work/beta/src/main.rs");
        let tool = Path::new("/work/alpha/src/bin/main.rs");
        let tabs = [
            ("main.rs", Some(alpha)),
            ("lib.rs", Some(Path::new("/work/alpha/src/lib.rs"))),
            ("main.rs", Some(beta)),
            ("main.rs", Some(tool)),
            ("Settings", None),
        ];
        assert_eq!(
            distinguishing_folders(&tabs),
            [
                Some("alpha/src".to_owned()),
                None,
                Some("beta/src".to_owned()),
                Some("bin".to_owned()),
                None,
            ]
        );
    }
}
