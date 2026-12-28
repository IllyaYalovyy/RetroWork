//! Editor: a bundled module that opens files as editable source documents.
//!
//! It contributes
//!
//! - the [`DOCUMENT_SOURCE`] document kind, whose resource is a file path.
//!   Writable files open with an editing session; read-only files are shown
//!   without one. Every alias of a file opens the same document;
//! - **Save**, **Save As…**, **Save All** and **Reload from Disk** in the File
//!   menu, bound to Ctrl+S, Ctrl+Shift+S and Ctrl+Alt+S for the first three.
//!   Save As asks before it replaces an existing file, writes nothing if that
//!   file changes while asking, and refuses symlinks, directories, read-only
//!   files and files open in another document. Save As replaces only the
//!   selected hard-link entry. Ordinary Save refuses to break hard links;
//! - **Find**, **Replace** and **Go to Line** in an Edit menu, bound to Ctrl+F,
//!   Ctrl+H and Ctrl+G. They ask the front end for the bar above the editor,
//!   which searches the text and changes it as the user's own edits. Find and
//!   Go to Line also serve read-only sources; Replace does not;
//! - **Back** and **Forward** in the Go menu, bound to Alt+Left and Alt+Right.
//!   Opening a file or jumping more than ten lines within one, through
//!   [`open_source`], [`open_source_file`] or Go to Line, remembers the cursor
//!   left behind. Each direction keeps the latest 50 places, for the session
//!   only. A closed file is opened again; a place whose file is gone is
//!   skipped with a message; a place past the end of the text or of a line
//!   moves the cursor to that end. Places are kept as line and column, so
//!   they do not follow later edits;
//! - the line commands of the Edit menu: **Toggle Comment**, **Indent**,
//!   **Outdent**, **Duplicate Line**, **Move Line Up**, **Move Line Down** and
//!   **Delete Line**, with the shortcuts of NetBeans. Each acts on the cursor
//!   line or on every selected line, as one edit that one undo reverts, and
//!   only on a source that accepts edits. Toggle Comment also needs a
//!   language that contributes a line-comment token;
//! - **Cut**, **Copy** and **Paste** in the editor's context menu. They ask
//!   the front end to do what Ctrl+X, Ctrl+C and Ctrl+V do. Copy also serves
//!   read-only sources, Cut and Paste do not;
//! - detection of changes made to open files by other programs: clean documents
//!   follow the file, and edited ones keep their text and show the conflict;
//! - restoration of unsaved text that the platform recovered after an
//!   interrupted session;
//! - **Source Text** and **Code Folds** in the View menu and **Add Caret** in the
//!   Edit menu: the size of the letters, soft wrapping, marks for spaces and
//!   indentation, folding, and several carets. **Scroll Line Up** and **Scroll
//!   Line Down** have only shortcuts;
//! - the settings `editor.font-family`, `editor.font-size`,
//!   `editor.tab-width`, `editor.insert-spaces`, `editor.soft-wrap`,
//!   `editor.show-whitespace`, `editor.indent-guides`, `editor.breadcrumbs`
//!   and `editor.continue-comments`. What they say about a source reaches the front
//!   end in its [`SourceStyle`](retrowork_platform::SourceStyle);
//! - clean ends of lines in a file that is saved, with `editor.trim-line-ends` and
//!   `editor.final-line-break`. A `rustfmt.toml` or `.editorconfig` value for the
//!   file takes precedence over these settings and those for the indentation. The
//!   files are read when a document loads and when one of them is saved in the
//!   editor, not when another program changes them.
//!
//! Files are read, watched and written beside them, by works that the documents ask
//! for. The window never waits for one, so a document appears before its text does.
//!
//! Other modules need only [`open_source`] and a dependency on [`MODULE_ID`].
//! One that must load a file before it knows the place calls
//! [`open_source_file`] and then [`reveal_source`].
//! Language adapters register file extensions and editing rules with
//! [`SourceLanguages`].

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod auto_save;
mod commands;
mod document;
mod file_config;
mod formatting;
pub mod found;
mod history;
mod languages;
mod line_ends;
mod settings;
mod text_view;
mod works;

use std::{path::Path, rc::Rc};

use history::Direction;

use retrowork_host::work::Works;
use retrowork_platform::{
    ActivationContext, ActivationError, CommandDefinition, CommandId, DocumentKind, LineBreak,
    LineCommand, LineEdit, MENU_LINE_BREAKS, MenuContext, MenuId, Module, ModuleManifest, Shell,
    TextPoint, ViewEvent, core::MENU_FILE,
};
use semver::Version;

pub use formatting::{FormatReply, FormatResult, SaveFormatter, SaveFormatters};
pub use retrowork_platform::{ClosingPair, SourceLanguage, SourceLanguages};

/// Module id that modules opening source documents depend on.
pub const MODULE_ID: &str = "retrowork.editor";

// The document kind and command ids keep the values they had when editing was
// part of Projects. Saved tabs and recovery drafts store the kind, and menu
// items and key bindings name the commands, so changing them would strand
// that data and those contributions.

/// Document kind of a source file; its resource is the file's path.
pub const DOCUMENT_SOURCE: &str = "projects.source";

/// Creates an empty source at a path chosen in the system picker.
pub const COMMAND_NEW_FILE: &str = "editor.new-file";
/// Opens a source at a path chosen in the system picker.
pub const COMMAND_OPEN_FILE: &str = "editor.open-file";

pub use document::move_source;

/// Saves the active source document, or the one named by a `document` argument.
pub const COMMAND_SAVE: &str = "projects.save";
/// Saves the active source under a new name through the system dialog. A
/// `path` argument skips the dialog.
pub const COMMAND_SAVE_AS: &str = "projects.save-as";
/// Saves every source document with unsaved changes, including background tabs.
pub const COMMAND_SAVE_ALL: &str = "projects.save-all";
/// Rereads the active source from disk after the user agrees to discard edits.
pub const COMMAND_RELOAD: &str = "projects.reload";

/// Shows the find bar of the active source document.
pub const COMMAND_FIND: &str = "editor.find";
/// Goes to the next match of the last search.
pub const COMMAND_FIND_NEXT: &str = "editor.find-next";
/// Goes to the match of the last search before the selection.
pub const COMMAND_FIND_PREVIOUS: &str = "editor.find-previous";
/// Shows the find bar with its replacement field.
pub const COMMAND_REPLACE: &str = "editor.replace";
/// Shows the bar that moves the cursor to a line, or a line and column.
pub const COMMAND_GO_TO_LINE: &str = "editor.go-to-line";

/// Comments the selected lines with the language's line comment, or removes it.
pub const COMMAND_TOGGLE_COMMENT: &str = "editor.toggle-comment";
/// Adds one level of indentation to the selected lines.
pub const COMMAND_INDENT: &str = "editor.indent";
/// Removes one level of indentation from the selected lines.
pub const COMMAND_OUTDENT: &str = "editor.outdent";
/// Copies the selected lines below themselves.
pub const COMMAND_DUPLICATE_LINE: &str = "editor.duplicate-line";
/// Swaps the selected lines with the line above.
pub const COMMAND_MOVE_LINE_UP: &str = "editor.move-line-up";
/// Swaps the selected lines with the line below.
pub const COMMAND_MOVE_LINE_DOWN: &str = "editor.move-line-down";
/// Removes the selected lines.
pub const COMMAND_DELETE_LINE: &str = "editor.delete-line";
/// Puts the selected lines into one.
pub const COMMAND_JOIN_LINES: &str = "editor.join-lines";
/// Puts the selected lines into the order of their texts.
pub const COMMAND_SORT_LINES: &str = "editor.sort-lines";
/// Ends all lines of the active source with `\n`.
pub const COMMAND_USE_LF: &str = "editor.use-lf";
/// Ends all lines of the active source with `\r\n`.
pub const COMMAND_USE_CRLF: &str = "editor.use-crlf";

/// Takes back the last change of the active source.
pub const COMMAND_UNDO: &str = "editor.undo";
/// Makes the change to the active source again that was taken back last.
pub const COMMAND_REDO: &str = "editor.redo";
/// Selects the whole text of the active source, or of the view that has the
/// keyboard.
pub const COMMAND_SELECT_ALL: &str = "editor.select-all";
/// Grows the selection of the active source to the code around it.
pub const COMMAND_EXPAND_SELECTION: &str = "editor.expand-selection";
/// Takes back the last step of growing the selection.
pub const COMMAND_SHRINK_SELECTION: &str = "editor.shrink-selection";
/// Moves the selected text of the active source to the clipboard, or else the
/// line of the caret.
pub const COMMAND_CUT: &str = "editor.cut";
/// Copies the selected text of the active source to the clipboard, or else the
/// line of the caret.
pub const COMMAND_COPY: &str = "editor.copy";
/// Replaces the selection of the active source with the clipboard's text.
pub const COMMAND_PASTE: &str = "editor.paste";

/// The Edit menu, which the Editor module adds.
pub const MENU_EDIT: &str = "edit";
/// The menu of the commands on whole lines, which opens from the Edit menu.
const MENU_LINES: &str = "lines";
/// The Go menu, which the Editor module adds for navigation commands.
pub const MENU_GO: &str = "go";
/// The group of toolbar buttons that find files, text and symbols. Other
/// modules fill it.
pub const BUTTONS_SEARCH: &str = "search";

/// Returns to the place the latest jump left.
pub const COMMAND_BACK: &str = "editor.back";
/// Moves again to the place Back left.
pub const COMMAND_FORWARD: &str = "editor.forward";

/// Largest file opened or saved, in bytes.
pub const MAX_SOURCE_BYTES: u64 = 4 * 1024 * 1024;
/// The largest file that is shown at all. One over [`MAX_SOURCE_BYTES`] can only be
/// read, and is plain text.
pub const MAX_VIEW_BYTES: u64 = 64 * 1024 * 1024;

/// Navigates to `point` of `path`: goes to it in the document in front when
/// that one shows the file, such as a review, and else opens the file in a tab
/// or switches to its tab. Moves the cursor. The place
/// left is added to the navigation history when `path` is another file or
/// `point` is far away. The file is read in the background; the request takes
/// effect after the current command returns.
pub fn open_source(shell: &mut Shell, path: &Path, point: TextPoint) {
    go(shell, path, ViewEvent::Jump(Some(point)));
}

/// Jumps to a resolved location and records the previous source location, even on the same line.
pub fn open_search_match(shell: &mut Shell, path: &Path, point: TextPoint) {
    go(shell, path, native(SearchJump(point)));
}

/// Carries the location of a project search match to the editor.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SearchJump(TextPoint);

/// Shows `point` of `path` for a look: in the document in front when that shows
/// the file, and else in a tab that the next file shown like this takes over. The
/// keyboard stays where it is. The place where the user was before they looked at
/// one or more places like this is added to the navigation history.
pub fn look_at_source(shell: &mut Shell, path: &Path, point: TextPoint) {
    shell.set_status("");
    let path = path.display().to_string();
    shell.look_at_document(source_kind(), path, native(Look(point)));
}

/// Carries the place of a look to the editor.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Look(TextPoint);

/// Navigates to `path` like [`open_source`] when the place in it is not known
/// yet: the cursor stays, and [`reveal_source`] moves it later.
pub fn go_to_source_file(shell: &mut Shell, path: &Path) {
    go(shell, path, ViewEvent::Jump(None));
}

/// Asks a document to take the keyboard, with its cursor where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OpenFile;

/// What a source document gets when the user opens its file: the place left is
/// remembered, and the editor takes the keyboard.
pub fn open_event() -> ViewEvent {
    native(OpenFile)
}

/// Opens `path` in a tab, or switches to its tab, for the user to work in it.
/// The cursor stays where it was when the file was open before.
pub fn open_source_file(shell: &mut Shell, path: &Path) {
    shell.set_status("");
    let resource = path.display().to_string();
    shell.open_document_with_event(source_kind(), resource, open_event());
}

/// Shows `path` for a look: in a tab that the next such file takes over, and
/// without moving the keyboard.
pub fn preview_source_file(shell: &mut Shell, path: &Path) {
    shell.preview_document(source_kind(), path.display().to_string());
}

/// Finishes a navigation begun with [`go_to_source_file`]: moves the cursor of
/// `path` to `point` without adding to the navigation history again.
pub fn reveal_source(shell: &mut Shell, path: &Path, point: TextPoint) {
    go(shell, path, ViewEvent::Reveal(point));
}

fn source_kind() -> DocumentKind {
    DocumentKind::literal(DOCUMENT_SOURCE)
}

fn native<T: Clone + PartialEq + std::fmt::Debug + 'static>(event: T) -> ViewEvent {
    ViewEvent::Native(retrowork_platform::NativeValue::new(event))
}

/// Delivers `event`, a jump, to the source at `path`. What the status bar said
/// about finding the place is over.
fn go(shell: &mut Shell, path: &Path, event: ViewEvent) {
    shell.set_status("");
    shell.go_to_document(source_kind(), path.display().to_string(), event);
}

/// Tells how a source text looks for which no configuration file decides.
pub struct DefaultStyle(settings::RulesOf);

impl DefaultStyle {
    /// The font and the indentation from the settings in effect now.
    pub fn get(&self) -> retrowork_platform::SourceStyle {
        (self.0)(&file_config::FileConfig::default()).style
    }
}

/// The Editor module. It needs no other module.
#[derive(Default)]
pub struct EditorModule;

impl Module for EditorModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Editor", Version::new(0, 1, 0))
    }

    fn works(&self, works: &mut Works) {
        works::add_to(works);
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.provide(Rc::new(SaveFormatters::new(cx.module().clone())))?;
        let languages = Rc::new(SourceLanguages::new(cx.module().clone()));
        for language in languages::common() {
            languages.register(cx, language)?;
        }
        cx.provide(Rc::clone(&languages))?;
        let settings = Rc::new(settings::EditorSettings::register(cx)?);
        let rules_of = Rc::clone(&settings).rules_of();
        cx.provide(Rc::new(DefaultStyle(rules_of.clone())))?;
        let history = Rc::new(history::History::default());
        cx.observe_documents(history.clone());
        cx.observe_documents(Rc::new(auto_save::Saver::new(settings.auto_save.clone())));
        let factory = document::SourceFactory::new(
            rules_of,
            Rc::clone(&history),
            Rc::clone(&languages),
            cx.host(),
        );
        cx.document_factory(DocumentKind::literal(DOCUMENT_SOURCE), Rc::new(factory))?;

        let commands = [
            CommandDefinition::new(
                CommandId::literal(COMMAND_NEW_FILE),
                "New File",
                commands::new_file,
            ),
            CommandDefinition::new(
                CommandId::literal(COMMAND_OPEN_FILE),
                "Open File",
                commands::open_file,
            ),
            CommandDefinition::new(CommandId::literal(COMMAND_SAVE), "Save", commands::save)
                .available_when(|shell, _, args| commands::can_save(shell, args)),
            CommandDefinition::new(
                CommandId::literal(COMMAND_SAVE_AS),
                "Save As",
                commands::save_as,
            )
            .available_when(|shell, _, args| commands::save_target(shell, args).map(|_| ())),
            CommandDefinition::new(
                CommandId::literal(COMMAND_SAVE_ALL),
                "Save All",
                commands::save_all,
            )
            .available_when(|shell, _, _| commands::can_save_all(shell)),
            CommandDefinition::new(
                CommandId::literal(COMMAND_RELOAD),
                "Reload from Disk",
                commands::reload,
            )
            .available_when(|shell, _, args| commands::reload_target(shell, args).map(drop)),
        ];
        for definition in commands {
            cx.register_command(definition)?;
        }
        register_history(cx, history)?;
        found::contribute(cx)?;
        register_search(cx)?;
        // The first shortcut of a command is the one that menus show.
        cx.key_binding("ctrl-/", CommandId::literal(COMMAND_TOGGLE_COMMENT), None)?;
        register_line_commands(cx, &languages)?;
        register_line_breaks(cx)?;
        register_editing(cx)?;
        text_view::contribute(cx, &settings)?;
        for (command, words) in [
            (COMMAND_NEW_FILE, &["create"] as &[_]),
            (COMMAND_RELOAD, &["revert", "refresh"] as &[_]),
            (COMMAND_FIND, &["search"] as &[_]),
            (COMMAND_GO_TO_LINE, &["jump"] as &[_]),
            (COMMAND_TOGGLE_COMMENT, &["uncomment"] as &[_]),
            (COMMAND_DUPLICATE_LINE, &["copy line"] as &[_]),
            (COMMAND_DELETE_LINE, &["remove line"] as &[_]),
            (COMMAND_SORT_LINES, &["order", "alphabet"] as &[_]),
            (COMMAND_USE_LF, &["line endings", "eol", "unix"] as &[_]),
            (
                COMMAND_USE_CRLF,
                &["line endings", "eol", "windows"] as &[_],
            ),
            (
                COMMAND_EXPAND_SELECTION,
                &["extend selection", "select word", "select block"] as &[_],
            ),
            (COMMAND_CUT, &["cut line"] as &[_]),
            (COMMAND_COPY, &["copy line"] as &[_]),
            (COMMAND_BACK, &["previous place"] as &[_]),
            (COMMAND_FORWARD, &["next place"] as &[_]),
        ] {
            cx.command_keywords(&CommandId::literal(command), words)?;
        }
        let items = [
            (COMMAND_NEW_FILE, "new-file", "New File…", Some("ctrl-n"), 0),
            (
                COMMAND_OPEN_FILE,
                "open-file",
                "Open File…",
                Some("ctrl-alt-o"),
                1,
            ),
            (COMMAND_SAVE, "save", "Save", Some("ctrl-s"), 100),
            (
                COMMAND_SAVE_AS,
                "save-as",
                "Save As…",
                Some("ctrl-shift-s"),
                101,
            ),
            (
                COMMAND_SAVE_ALL,
                "save-all",
                "Save All",
                Some("ctrl-alt-s"),
                102,
            ),
            (COMMAND_RELOAD, "reload", "Reload from Disk", None, 103),
        ];
        for (command, item, title, key, order) in items {
            cx.menu_item(
                MenuId::literal(MENU_FILE),
                item,
                title,
                CommandId::literal(command),
                None,
                order,
            )?;
            if let Some(key) = key {
                cx.key_binding(key, CommandId::literal(command), None)?;
            }
        }
        Ok(())
    }
}

/// Adds the Go menu with Back and Forward, ahead of what other modules put
/// there.
fn register_history(
    cx: &mut ActivationContext<'_>,
    history: Rc<history::History>,
) -> Result<(), ActivationError> {
    cx.menu(MenuId::literal(MENU_GO), "Go", 150)?;
    cx.toolbar_group(BUTTONS_SEARCH, "Search", 50, false)?;
    let commands = [
        (COMMAND_BACK, "back", "Back", "alt-left", 0, Direction::Back),
        (
            COMMAND_FORWARD,
            "forward",
            "Forward",
            "alt-right",
            1,
            Direction::Forward,
        ),
    ];
    for (id, item, title, key, order, direction) in commands {
        let command = CommandId::literal(id);
        let (walker, checker) = (Rc::clone(&history), Rc::clone(&history));
        cx.register_command(
            CommandDefinition::new(command.clone(), title, move |cx| {
                walker.go(direction, cx);
                Ok(())
            })
            .available_when(move |_, _, _| checker.available(direction)),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_GO),
            item,
            title,
            command.clone(),
            None,
            order,
        )?;
        cx.key_binding(key, command, None)?;
    }
    Ok(())
}

/// Adds the Edit menu with the commands to find and replace, and Go to Line in the
/// Go menu.
fn register_search(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    cx.menu(MenuId::literal(MENU_EDIT), "Edit", 50)?;
    let go_on = |id, title, command| {
        let resolve = move |shell: &Shell| commands::can_read(shell).map(|()| command);
        CommandDefinition::new(CommandId::literal(id), title, move |cx| {
            commands::run_line_command(cx, resolve)
        })
        .available_when(|shell, _, _| commands::can_read(shell))
    };
    let commands = [
        CommandDefinition::new(CommandId::literal(COMMAND_FIND), "Find", commands::find)
            .available_when(|shell, _, _| commands::can_read(shell)),
        CommandDefinition::new(
            CommandId::literal(COMMAND_REPLACE),
            "Replace",
            commands::replace,
        )
        .available_when(|shell, _, _| commands::can_replace(shell)),
        CommandDefinition::new(
            CommandId::literal(COMMAND_GO_TO_LINE),
            "Go to Line",
            commands::go_to_line,
        )
        .available_when(|shell, _, _| commands::can_go_to_line(shell)),
        go_on(COMMAND_FIND_NEXT, "Find Next", LineCommand::FindNext),
        go_on(
            COMMAND_FIND_PREVIOUS,
            "Find Previous",
            LineCommand::FindPrevious,
        ),
    ];
    for definition in commands {
        cx.register_command(definition)?;
    }
    let items = [
        (MENU_EDIT, COMMAND_FIND, "find", "Find", "ctrl-f", 200),
        (
            MENU_EDIT,
            COMMAND_REPLACE,
            "replace",
            "Replace",
            "ctrl-h",
            201,
        ),
        (
            MENU_EDIT,
            COMMAND_FIND_NEXT,
            "find-next",
            "Find Next",
            "f3",
            202,
        ),
        (
            MENU_EDIT,
            COMMAND_FIND_PREVIOUS,
            "find-previous",
            "Find Previous",
            "shift-f3",
            203,
        ),
        (
            MENU_GO,
            COMMAND_GO_TO_LINE,
            "go-to-line",
            "Go to Line",
            "ctrl-g",
            103,
        ),
    ];
    for (menu, command, item, title, key, order) in items {
        let command = CommandId::literal(command);
        cx.menu_item(
            MenuId::literal(menu),
            item,
            title,
            command.clone(),
            None,
            order,
        )?;
        cx.key_binding(key, command, None)?;
    }
    let find = CommandId::literal(COMMAND_FIND);
    cx.context_menu_item(MenuContext::Text, "find", "Find", find, None, 30)
}

/// Adds the commands that the text editor has keys for itself to the Edit menu,
/// and Cut, Copy and Paste to the editor's context menu as well. Copy and Select
/// All also serve read-only sources and the text of a view; the others need a
/// source that accepts edits.
fn register_editing(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let commands: [(&str, &str, &str, &str, i32, Resolve); 8] = [
        (COMMAND_UNDO, "undo", "Undo", "ctrl-z", 0, |shell| {
            commands::line_edit(shell, LineCommand::Undo)
        }),
        (COMMAND_REDO, "redo", "Redo", "ctrl-y", 1, |shell| {
            commands::line_edit(shell, LineCommand::Redo)
        }),
        (COMMAND_CUT, "cut", "Cut", "ctrl-x", 100, |shell| {
            commands::line_edit(shell, LineCommand::Cut)
        }),
        (COMMAND_COPY, "copy", "Copy", "ctrl-c", 101, |shell| {
            commands::can_read(shell).map(|()| LineCommand::Copy)
        }),
        (COMMAND_PASTE, "paste", "Paste", "ctrl-v", 102, |shell| {
            commands::line_edit(shell, LineCommand::Paste)
        }),
        (
            COMMAND_SELECT_ALL,
            "select-all",
            "Select All",
            "ctrl-a",
            103,
            |shell| commands::can_read(shell).map(|()| LineCommand::SelectAll),
        ),
        (
            COMMAND_EXPAND_SELECTION,
            "expand-selection",
            "Expand Selection",
            "alt->",
            104,
            |shell| commands::in_source(shell).map(|()| LineCommand::ExpandSelection),
        ),
        (
            COMMAND_SHRINK_SELECTION,
            "shrink-selection",
            "Shrink Selection",
            "alt-<",
            105,
            |shell| commands::in_source(shell).map(|()| LineCommand::ShrinkSelection),
        ),
    ];
    let edit = MenuId::literal(MENU_EDIT);
    for (id, item, title, key, order, resolve) in commands {
        let command = CommandId::literal(id);
        cx.register_command(
            CommandDefinition::new(command.clone(), title, move |cx| {
                commands::run_line_command(cx, resolve)
            })
            .available_when(move |shell, _, _| resolve(shell).map(|_| ()))
            .in_context_when_available(),
        )?;
        cx.menu_item(edit.clone(), item, title, command.clone(), None, order)?;
        match id {
            // The text editor has no keys of its own for these.
            COMMAND_EXPAND_SELECTION | COMMAND_SHRINK_SELECTION => {
                cx.key_binding(key, command.clone(), None)?;
            }
            _ => cx.menu_key(&edit, item, key)?,
        }
        let contexts: &[MenuContext] = match id {
            COMMAND_COPY => &[MenuContext::Editor, MenuContext::Text],
            COMMAND_CUT | COMMAND_PASTE => &[MenuContext::Editor],
            _ => &[],
        };
        for context in contexts {
            let place = order - 100;
            cx.context_menu_item(context.clone(), item, title, command.clone(), None, place)?;
            cx.context_menu_key(context, item, key)?;
        }
    }
    Ok(())
}

/// How a line command finds out whether it may run, and what to ask the front
/// end for.
type Resolve = fn(&Shell) -> Result<LineCommand, String>;

/// Adds the commands on whole lines to the Edit menu, all but the first in a menu
/// of their own.
fn register_line_commands(
    cx: &mut ActivationContext<'_>,
    languages: &Rc<SourceLanguages>,
) -> Result<(), ActivationError> {
    type ResolveLine = fn(&Shell, &SourceLanguages) -> Result<LineCommand, String>;
    let commands: [(&str, &str, &str, &str, i32, ResolveLine); 9] = [
        (
            COMMAND_TOGGLE_COMMENT,
            "toggle-comment",
            "Toggle Comment",
            "ctrl-shift-c",
            300,
            commands::toggle_comment,
        ),
        (
            COMMAND_INDENT,
            "indent",
            "Indent",
            "alt-shift-right",
            0,
            |shell, _| commands::line_edit(shell, LineCommand::Indent),
        ),
        (
            COMMAND_OUTDENT,
            "outdent",
            "Outdent",
            "alt-shift-left",
            1,
            |shell, _| commands::line_edit(shell, LineCommand::Outdent),
        ),
        (
            COMMAND_DUPLICATE_LINE,
            "duplicate-line",
            "Duplicate Line",
            "ctrl-shift-down",
            100,
            |shell, _| commands::line_edit(shell, LineCommand::Edit(LineEdit::Duplicate)),
        ),
        (
            COMMAND_MOVE_LINE_UP,
            "move-line-up",
            "Move Line Up",
            "alt-shift-up",
            101,
            |shell, _| commands::line_edit(shell, LineCommand::Edit(LineEdit::MoveUp)),
        ),
        (
            COMMAND_MOVE_LINE_DOWN,
            "move-line-down",
            "Move Line Down",
            "alt-shift-down",
            102,
            |shell, _| commands::line_edit(shell, LineCommand::Edit(LineEdit::MoveDown)),
        ),
        (
            COMMAND_DELETE_LINE,
            "delete-line",
            "Delete Line",
            "ctrl-e",
            103,
            |shell, _| commands::line_edit(shell, LineCommand::Edit(LineEdit::Delete)),
        ),
        (
            COMMAND_JOIN_LINES,
            "join-lines",
            "Join Lines",
            "ctrl-shift-j",
            107,
            commands::join_lines,
        ),
        (
            COMMAND_SORT_LINES,
            "sort-lines",
            "Sort Lines",
            "",
            108,
            |shell, _| commands::line_edit(shell, LineCommand::Edit(LineEdit::Sort)),
        ),
    ];
    let (edit, lines) = (MenuId::literal(MENU_EDIT), MenuId::literal(MENU_LINES));
    cx.submenu(lines.clone(), "Lines", edit.clone(), 301)?;
    for (id, item, title, key, order, resolve) in commands {
        let command = CommandId::literal(id);
        let languages = Rc::clone(languages);
        let available = Rc::clone(&languages);
        cx.register_command(
            CommandDefinition::new(command.clone(), title, move |cx| {
                commands::run_line_command(cx, |shell| resolve(shell, &languages))
            })
            .available_when(move |shell, _, _| resolve(shell, &available).map(|_| ())),
        )?;
        let menu = match id {
            COMMAND_TOGGLE_COMMENT => &edit,
            _ => &lines,
        };
        cx.menu_item(menu.clone(), item, title, command.clone(), None, order)?;
        if !key.is_empty() {
            cx.key_binding(key, command, None)?;
        }
    }
    Ok(())
}

/// Adds the commands that change what ends the lines of the active source, in a menu
/// that the status bar can open, too.
fn register_line_breaks(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let menu = MenuId::literal(MENU_LINE_BREAKS);
    cx.submenu(menu.clone(), "Line Breaks", MenuId::literal(MENU_EDIT), 302)?;
    let commands = [
        (COMMAND_USE_LF, "lf", "LF (Linux, macOS)", LineBreak::Unix),
        (
            COMMAND_USE_CRLF,
            "crlf",
            "CRLF (Windows)",
            LineBreak::Windows,
        ),
    ];
    for (order, (id, item, title, line_break)) in (0..).zip(commands) {
        let command = CommandId::literal(id);
        let edit = LineCommand::Edit(LineEdit::EndWith(line_break));
        cx.register_command(
            CommandDefinition::new(
                command.clone(),
                format!("Use {} Line Breaks", line_break.name()),
                move |cx| commands::run_line_command(cx, |shell| commands::line_edit(shell, edit)),
            )
            .available_when(move |shell, _, _| commands::line_edit(shell, edit).map(drop))
            .checked_when(move |shell| commands::line_break(shell) == Some(line_break)),
        )?;
        cx.menu_item(menu.clone(), item, title, command, None, order)?;
    }
    Ok(())
}
