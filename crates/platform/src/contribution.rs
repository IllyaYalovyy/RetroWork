//! Contribution types: what modules add to the workbench.

use std::{
    collections::BTreeMap,
    fmt,
    path::{Path, PathBuf},
    rc::Rc,
};

use serde_json::Value;

use crate::{
    activation::ExtensionPointHandler,
    command::{CommandContext, CommandError, CommandSpec, RegisteredCommand},
    id::{CommandId, DocumentKind, MenuId, ModuleId, ViewId},
    model::{Severity, Tone, ViewProvider},
    palette::SEPARATOR,
    profiles::ProfileSpec,
    shell::Shell,
};

/// Where a menu opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuPlace {
    /// In the menu bar.
    Bar,
    /// Nowhere in the menu bar: from status labels, or in place of a document.
    Label,
    /// Beside a row of the menu with this id.
    Menu(MenuId),
}

/// A menu. Items are added separately, by any module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuSpec {
    /// Unique across menus; part of the automation id `menu.<id>`.
    pub id: MenuId,
    /// The label that opens it.
    pub title: String,
    /// Position among the menus of the bar, or among the items of the menu that
    /// it opens from, lowest first.
    pub order: i32,
    /// Where it opens.
    pub place: MenuPlace,
    /// The module that registered it.
    pub owner: ModuleId,
}

/// An item of a menu.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuItem {
    /// The menu this item belongs to.
    pub menu: MenuId,
    /// Unique within its menu; part of the automation id `menu.<menu>.<id>`.
    pub id: String,
    /// Label shown in the menu.
    pub title: String,
    /// Command that runs when the item is chosen.
    pub command: CommandId,
    /// Arguments passed to the command; `None` runs it without any.
    pub args: Option<Value>,
    /// Position within the menu, lowest first. A line separates the items of
    /// one hundred from those of the next.
    pub order: i32,
    /// The key of the text editor that does the same, shown beside an item
    /// whose command has no shortcut of its own.
    pub key: Option<KeyChord>,
    /// The module that registered it.
    pub owner: ModuleId,
}

/// Where a context menu opens: what the user right-clicked, or what had the
/// keyboard when the menu key was pressed.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MenuContext {
    /// The text of a source document. The front end first moves the cursor
    /// to the clicked place, unless the click is inside the selection.
    Editor,
    /// The action beside a gutter mark with this kind. Commands receive a
    /// serialized gutter click as their arguments.
    Gutter(String),
    /// A node of the docked tree view with this id. The front end selects
    /// the node before the menu opens.
    TreeNode(ViewId),
    /// A row of the docked table view with this id. The front end selects
    /// the row before the menu opens.
    ListRow(ViewId),
    /// The tab of an open document. The front end brings the tab to the front
    /// of its editor group and gives that group the focus before the menu
    /// opens, so the commands act on the tab's document.
    Tab,
    /// The tab of a docked view. The front end brings the view to the front of
    /// its dock before the menu opens, so the commands act on that view.
    Panel,
    /// The toolbar.
    Toolbar,
    /// The lines of text in a view, such as the output of a program.
    Text,
    /// What a module draws itself in the docked view with this id.
    Content(ViewId),
}

impl MenuContext {
    /// The name used in automation ids: `editor`, `gutter.<kind>`,
    /// `tree.<view>`, `list.<view>`, `view.<view>`, `tab`, `panel`, `toolbar` or
    /// `text`.
    pub fn name(&self) -> String {
        match self {
            MenuContext::Editor => "editor".into(),
            MenuContext::Tab => "tab".into(),
            MenuContext::Panel => "panel".into(),
            MenuContext::Toolbar => "toolbar".into(),
            MenuContext::Text => "text".into(),
            MenuContext::Gutter(kind) => format!("gutter.{kind}"),
            MenuContext::TreeNode(view) => format!("tree.{view}"),
            MenuContext::ListRow(view) => format!("list.{view}"),
            MenuContext::Content(view) => format!("view.{view}"),
        }
    }

    /// The docked view the context belongs to, if any.
    pub fn view(&self) -> Option<&ViewId> {
        match self {
            MenuContext::Editor
            | MenuContext::Gutter(_)
            | MenuContext::Tab
            | MenuContext::Panel
            | MenuContext::Toolbar
            | MenuContext::Text => None,
            MenuContext::TreeNode(view)
            | MenuContext::ListRow(view)
            | MenuContext::Content(view) => Some(view),
        }
    }
}

/// An item of the context menu of one [`MenuContext`]. It runs an existing
/// command, which also decides through its availability rule whether the
/// item is enabled.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextMenuItem {
    /// The place whose context menu contains this item.
    pub context: MenuContext,
    /// Unique within its context; part of the automation id
    /// `context.<context name>.<id>`.
    pub id: String,
    /// Label shown in the context menu.
    pub title: String,
    /// Command that runs when the item is chosen.
    pub command: CommandId,
    /// Arguments passed to the command; `None` runs it without any.
    pub args: Option<Value>,
    /// Position within the context menu, lowest first. A line separates the
    /// items of one hundred from those of the next.
    pub order: i32,
    /// The key that runs the item while the tree with this menu has the
    /// keyboard, or that the text editor handles itself.
    pub key: Option<KeyChord>,
    /// The module that registered it.
    pub owner: ModuleId,
}

/// A button on the toolbar.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolbarItem {
    /// Unique within the toolbar; part of the automation id `toolbar.<id>`.
    pub id: String,
    /// Tooltip text and the label of an item without an icon.
    pub title: String,
    /// The file name, without extension, of an icon in the front end's icon
    /// catalog, such as `play`. An item without one shows its title.
    pub icon: Option<String>,
    /// Command that runs when the button is pressed.
    pub command: CommandId,
    /// Arguments passed to the command; `None` runs it without any.
    pub args: Option<Value>,
    /// Position on the toolbar, lowest first.
    pub order: i32,
    /// The id of the [`ToolbarGroup`] it belongs to. A button without one is
    /// always shown, before the groups.
    pub group: Option<String>,
    /// The module that registered it.
    pub owner: ModuleId,
}

/// Toolbar buttons that are shown and hidden together. The profile in use
/// decides which groups are shown; see [`crate::Platform::toolbar`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolbarGroup {
    /// Unique within the toolbar.
    pub id: String,
    /// What the user reads.
    pub title: String,
    /// Position among the groups, lowest first.
    pub order: i32,
    /// Whether a profile that does not name the group shows it.
    pub shown: bool,
    /// Whether the user made it.
    pub own: bool,
}

/// A button beside the tabs of a dock, shown while its view is in front. Its
/// tooltip is the title of its command.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewAction {
    /// The view it belongs to.
    pub view: ViewId,
    /// The file name, without extension, of an icon in the front end's icon
    /// catalog, such as `refresh-cw`.
    pub icon: String,
    /// Command that runs when the button is pressed.
    pub command: CommandId,
    /// Arguments passed to the command; `None` runs it without any.
    pub args: Option<Value>,
    /// Position among the buttons of the view, lowest first.
    pub order: i32,
    /// The module that registered it.
    pub owner: ModuleId,
}

impl ViewAction {
    /// The automation id of the button.
    pub fn control(&self) -> String {
        format!("view.{}.action.{}", self.view, self.command)
    }
}

/// A keyboard shortcut that runs a command.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyBinding {
    /// The keys that trigger the command.
    pub chord: KeyChord,
    /// Command that runs when the chord is pressed.
    pub command: CommandId,
    /// Arguments passed to the command; `None` runs it without any.
    pub args: Option<Value>,
    /// The module that registered it.
    pub owner: ModuleId,
}

/// Where a docked view is placed in the workbench.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum ViewLocation {
    /// The left dock: its only pane, or the one above [`Self::LeftLower`].
    Left,
    /// The lower pane of the left dock, which can be hidden on its own.
    LeftLower,
    /// The bottom dock, shared by output-like views as tabs.
    Bottom,
    /// The right dock, for views that are read beside the text.
    Right,
    /// Not docked: [`crate::Shell::show_view`] opens the view in a modal
    /// dialog, which stays until the user closes it.
    Dialog,
}

impl ViewLocation {
    /// Every place a view can be docked at.
    pub const DOCKS: [Self; 4] = [Self::Left, Self::LeftLower, Self::Bottom, Self::Right];

    /// The name used in persisted state and element ids.
    pub fn as_str(self) -> &'static str {
        match self {
            ViewLocation::Left => "left",
            ViewLocation::LeftLower => "left-lower",
            ViewLocation::Bottom => "bottom",
            ViewLocation::Right => "right",
            ViewLocation::Dialog => "dialog",
        }
    }

    /// The docked location named `value`, as written by [`Self::as_str`].
    /// Dialogs are never restored, so `dialog` is not parsed.
    pub fn parse(value: &str) -> Option<Self> {
        Self::DOCKS
            .into_iter()
            .find(|location| location.as_str() == value)
    }
}

/// A registered docked view, without its provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewSpec {
    /// Unique id of the view.
    pub id: ViewId,
    /// Label shown on the view's tab or header.
    pub title: String,
    /// Where the view is docked until the user moves it.
    pub location: ViewLocation,
    /// Whether the view gets its tab only once something shows it. Others
    /// have one from the start.
    pub on_demand: bool,
    /// Position among views at the same location, lowest first.
    pub order: i32,
    /// The module that registered it.
    pub owner: ModuleId,
}

/// A document created by a [`DocumentFactory`].
pub struct OpenedDocument {
    /// Tab title of the document.
    pub title: String,
    /// Supplies the document's content and handles its events.
    pub provider: Rc<dyn ViewProvider>,
}

/// Opens documents of one [`DocumentKind`] from a resource string. The same
/// resource string is what gets persisted, so it must be stable across runs.
pub trait DocumentFactory {
    /// The key that identifies the document `resource` names. Resources with the
    /// same key open one document. The platform applies this before it looks for
    /// an open document, so the key is what `open` receives and what is
    /// persisted. Keys must be stable and idempotent: identifying a key returns
    /// it unchanged. An error means the resource has no representable key; it
    /// is reported and no document opens. The default makes every resource
    /// string its own identity.
    fn identify(&self, resource: &str) -> Result<String, CommandError> {
        Ok(resource.to_owned())
    }

    /// The file path in the original request, before identity resolution, if any.
    fn open_path(&self, _resource: &str) -> Option<PathBuf> {
        None
    }

    /// The normalized backing file of the identified resource, if any.
    /// The platform uses it to protect the file during Save As across document kinds.
    /// This runs before opening the document and may read filesystem metadata.
    /// The result is also passed to [`Self::open_resolved`].
    fn backing_file(&self, _resource: &str) -> Option<PathBuf> {
        None
    }

    /// Opens the document named by `resource`. An error is shown to the
    /// user, and while restoring a session it skips only this document.
    fn open(
        &self,
        resource: &str,
        cx: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError>;

    /// Opens the document `resource` while the last session is restored,
    /// when every saved document opens at once. A factory that limits how
    /// much opening work may wait can let these exceed the limit; they are
    /// bounded by the saved session. The default is [`Self::open`].
    fn open_restored(
        &self,
        resource: &str,
        cx: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        self.open(resource, cx)
    }

    /// Opens or restores a document with the backing path checked by the shell.
    /// Factories whose resource is separate from its file should open this path
    /// directly so a changed alias cannot redirect the read.
    fn open_resolved(
        &self,
        resource: &str,
        _backing_file: Option<&Path>,
        _file_identity: Option<crate::document_file::FileIdentity>,
        restoring: bool,
        cx: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        if restoring {
            self.open_restored(resource, cx)
        } else {
            self.open(resource, cx)
        }
    }

    /// Says why the document `resource` names cannot come back when the last
    /// session is restored, for example because its file no longer exists or
    /// cannot be read. The platform skips such a document and names it in a
    /// message. Runs on the UI thread before the first frame, so it may look
    /// at metadata but must not read contents. The default accepts every
    /// resource.
    fn check_restore(&self, resource: &str) -> Result<(), String> {
        let _ = resource;
        Ok(())
    }
}

/// Keeps a module's part of the session across restarts, such as the
/// projects it has open. The platform stores it in its state file, which is
/// local to this machine, next to the open documents.
pub trait SessionState {
    /// The module's session as it is now. Called after every turn of the
    /// platform and once more at shutdown, so it must be cheap.
    fn save(&self) -> Value;

    /// Receives what [`Self::save`] returned at the end of the last session,
    /// once, after every module is active and the documents are reopened.
    /// When `reopen` is false the session starts empty and the module keeps
    /// only what outlasts a session, such as a list of recently used items.
    /// Must tolerate any value, which may come from another version, and must
    /// not block: slow work goes to a worker thread.
    fn restore(&self, saved: &Value, reopen: bool, cx: &mut CommandContext<'_>);
}

/// Follows the open documents for a module that mirrors them elsewhere, such
/// as a language client that tells a server about the text being edited.
pub trait DocumentObserver {
    /// Called on the UI thread after every command, view event, batch of
    /// background completions and document activation or close, and once the
    /// caret of an editor rests after a move, while the platform runs. It must
    /// return quickly: compare cheap revisions and hand any real work to a
    /// worker.
    fn documents_changed(&self, _shell: &Shell) {}

    /// Receives the same document notification with access to owned annotations.
    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        self.documents_changed(cx.shell);
    }

    /// Receives a successful save after the saved path and baseline are installed.
    fn document_saved(&self, _path: &std::path::Path, _cx: &mut CommandContext<'_>) {}

    /// Receives a changed on-disk baseline after the document adopts it.
    fn document_reloaded(&self, _path: &std::path::Path, _cx: &mut CommandContext<'_>) {}

    /// Receives the old and the new path of a file or folder that has moved, for
    /// everything that is kept by path. A folder stands for all that is in it.
    /// Its open documents may still have their old paths.
    fn files_moved(
        &self,
        _source: &std::path::Path,
        _destination: &std::path::Path,
        _cx: &mut CommandContext<'_>,
    ) {
    }

    /// Receives disk paths once a workspace edit commits its writes.
    fn workspace_files_edited(&self, _paths: &[std::path::PathBuf], _cx: &mut CommandContext<'_>) {}

    /// Receives the paths of files that the application changed or removed without
    /// opening them, each with the text that it had.
    fn files_replaced(
        &self,
        _files: &[(std::path::PathBuf, std::sync::Arc<str>)],
        _cx: &mut CommandContext<'_>,
    ) {
    }

    /// Receives a save result on the UI thread. On success, `aliases` are the
    /// paths the writer verified to name the same backing file.
    fn document_save_finished(
        &self,
        path: &std::path::Path,
        _aliases: &[std::path::PathBuf],
        succeeded: bool,
        cx: &mut CommandContext<'_>,
    ) {
        if succeeded {
            self.document_saved(path, cx);
        }
    }
}

/// A validated key chord in canonical form, e.g. `ctrl-shift-s` or `f5`.
///
/// The text form is the one GPUI's keymap parses, restricted to what is safe
/// as an application-wide shortcut: a chord must not swallow ordinary typing,
/// so a bare character, Enter, Tab, Space, Backspace or Escape is rejected.
/// A key with a sign is written as the sign it types, also with Shift held:
/// `ctrl-/` and `ctrl-?`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyChord(String);

/// Why a text is not an acceptable key chord.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum KeyChordError {
    #[error("key chord is empty")]
    /// The text is empty.
    Empty,
    #[error("unknown modifier `{0}` (allowed: ctrl, alt, shift)")]
    /// A part before the last `+` is not `ctrl`, `alt` or `shift`; carries that part.
    UnknownModifier(String),
    #[error("modifier `{0}` is repeated")]
    /// The same modifier appears twice; carries it.
    RepeatedModifier(String),
    #[error("unknown key `{0}`")]
    /// The final part is not a known key; carries it.
    UnknownKey(String),
    #[error("`{0}` would intercept ordinary typing; add ctrl or alt, or use a function key")]
    /// A bare character or editing key without `ctrl` or `alt`; carries the key.
    WouldInterceptTyping(String),
}

const NAMED_KEYS: &[&str] = &[
    "enter",
    "escape",
    "tab",
    "space",
    "backspace",
    "delete",
    "up",
    "down",
    "left",
    "right",
    "home",
    "end",
    "pageup",
    "pagedown",
];

impl KeyChord {
    /// Validates `text` and returns it in canonical modifier order
    /// (`ctrl`, `alt`, `shift`).
    pub fn parse(text: &str) -> Result<Self, KeyChordError> {
        let chord = Self::outside_text(text)?;
        let (modifiers, key) = chord.parts();
        let is_function_key = key.len() > 1 && !NAMED_KEYS.contains(&key);
        if !is_function_key && !modifiers.contains("ctrl-") && !modifiers.contains("alt-") {
            return Err(KeyChordError::WouldInterceptTyping(text.to_owned()));
        }
        Ok(chord)
    }

    /// Like [`Self::parse`] for a place without text, such as a tree, where a
    /// plain key such as `delete` may have a meaning.
    pub fn outside_text(text: &str) -> Result<Self, KeyChordError> {
        if text.is_empty() {
            return Err(KeyChordError::Empty);
        }
        // The minus key is written as it is: `ctrl--`.
        let (modifiers, key) = match text.strip_suffix("--") {
            Some(modifiers) => (Some(modifiers), "-"),
            None => match text.rsplit_once('-').filter(|_| text != "-") {
                Some((modifiers, key)) => (Some(modifiers), key),
                None => (None, text),
            },
        };
        let (mut ctrl, mut alt, mut shift) = (false, false, false);
        for modifier in modifiers.into_iter().flat_map(|text| text.split('-')) {
            let flag = match modifier {
                "ctrl" => &mut ctrl,
                "alt" => &mut alt,
                "shift" => &mut shift,
                other => return Err(KeyChordError::UnknownModifier(other.to_owned())),
            };
            if std::mem::replace(flag, true) {
                return Err(KeyChordError::RepeatedModifier(modifier.to_owned()));
            }
        }
        let is_function_key = matches!(
            key.as_bytes(),
            [b'f', b'1'..=b'9'] | [b'f', b'1', b'0'..=b'2']
        );
        let is_character = key.len() == 1
            && key
                .chars()
                .all(|c| c.is_ascii_graphic() && !c.is_ascii_uppercase());
        if !(is_function_key || is_character || NAMED_KEYS.contains(&key)) {
            return Err(KeyChordError::UnknownKey(key.to_owned()));
        }
        let mut canonical = String::new();
        for (enabled, name) in [(ctrl, "ctrl-"), (alt, "alt-"), (shift, "shift-")] {
            if enabled {
                canonical.push_str(name);
            }
        }
        canonical.push_str(key);
        Ok(Self(canonical))
    }

    /// The canonical text, e.g. `ctrl-shift-s`.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The modifiers, each followed by `-`, and the key.
    fn parts(&self) -> (&str, &str) {
        let before_last = &self.0[..self.0.len() - 1];
        let key = before_last.rfind('-').map_or(0, |end| end + 1);
        self.0.split_at(key)
    }

    /// Text for menus, e.g. `Ctrl+Shift+S`.
    pub fn display(&self) -> String {
        let (modifiers, key) = self.parts();
        let key = match key {
            "pageup" => "page Up",
            "pagedown" => "page Down",
            key => key,
        };
        (modifiers.split_terminator('-').chain([key]))
            .map(|part| part[..1].to_ascii_uppercase() + &part[1..])
            .collect::<Vec<_>>()
            .join("+")
    }
}

impl fmt::Display for KeyChord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A visible status label and its optional hover detail.
///
/// Keep what is shown short enough to stay whole in a narrow window. Paths,
/// scopes, progress messages and what a click does belong in `detail`.
pub struct StatusLabel {
    /// What the label says in words.
    pub text: String,
    /// What the status bar shows in place of `text`, which then starts the
    /// hover detail. Empty to show `text` itself.
    pub parts: Vec<StatusPart>,
    /// Longer text shown on hover, if any.
    pub detail: Option<String>,
    /// Work the label names that is still going on, if any.
    pub progress: Option<StatusProgress>,
    /// Marks the label as reporting an error or a warning. The status bar
    /// draws a different icon for each, so they differ without color.
    pub severity: Option<Severity>,
}

/// A piece of a status label: an icon, some text, or both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusPart {
    /// The file name, without extension, of an icon in the front end's icon
    /// catalog, such as `git-branch`.
    pub icon: Option<&'static str>,
    /// Text after the icon; empty for none.
    pub text: String,
    /// Colour of the icon. [`Tone::Muted`] mutes the text too.
    pub tone: Tone,
}

impl StatusPart {
    /// `icon` followed by `text`, which can be empty.
    pub fn icon(icon: &'static str, text: impl Into<String>, tone: Tone) -> Self {
        Self {
            icon: Some(icon),
            text: text.into(),
            tone,
        }
    }

    /// Text without an icon.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            icon: None,
            text: text.into(),
            tone: Tone::Normal,
        }
    }
}

/// How far the work a status label names has come.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StatusProgress {
    /// The length of the work is not known. Drawn as a spinner.
    Unknown,
    /// The completed share, from 0.0 to 1.0. Drawn as a bar.
    Known(f32),
}

impl StatusLabel {
    /// A label with no separate detail, progress or severity.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            parts: Vec::new(),
            detail: None,
            progress: None,
            severity: None,
        }
    }

    /// Raises the label's severity to `severity` unless it is already higher.
    pub fn mark(&mut self, severity: Severity) {
        if self.severity.is_none_or(|current| severity < current) {
            self.severity = Some(severity);
        }
    }
}

/// The control opened by clicking a status label.
#[derive(Clone)]
pub enum StatusAction {
    /// Opens the menu with this id.
    Menu(MenuId),
    /// Runs the command with this id.
    Command(CommandId),
}

type StatusText = dyn Fn(&Shell) -> Option<StatusLabel>;

pub(crate) struct StatusItem {
    pub id: Option<&'static str>,
    pub order: i32,
    pub label: Rc<StatusText>,
    pub action: Option<StatusAction>,
}

/// Everything active modules have contributed.
#[derive(Default)]
pub struct Contributions {
    pub(crate) commands: BTreeMap<CommandId, RegisteredCommand>,
    pub(crate) menus: Vec<MenuSpec>,
    pub(crate) menu_items: Vec<MenuItem>,
    pub(crate) context_menu_items: Vec<ContextMenuItem>,
    pub(crate) toolbar: Vec<ToolbarItem>,
    pub(crate) toolbar_groups: Vec<ToolbarGroup>,
    pub(crate) profiles: Vec<ProfileSpec>,
    pub(crate) view_actions: Vec<ViewAction>,
    pub(crate) key_bindings: Vec<KeyBinding>,
    pub(crate) views: Vec<(ViewSpec, Rc<dyn ViewProvider>)>,
    pub(crate) document_factories: BTreeMap<DocumentKind, (ModuleId, Rc<dyn DocumentFactory>)>,
    pub(crate) extension_points: BTreeMap<String, (ModuleId, ExtensionPointHandler)>,
    pub(crate) status_items: Vec<StatusItem>,
    pub(crate) document_observers: Vec<(ModuleId, Rc<dyn DocumentObserver>)>,
    pub(crate) gutter_handlers: BTreeMap<ModuleId, crate::gutter::GutterHandler>,
    pub(crate) session_states: BTreeMap<ModuleId, Rc<dyn SessionState>>,
}

impl Contributions {
    /// The command registered as `id`, if any.
    pub fn command(&self, id: &CommandId) -> Option<&CommandSpec> {
        self.commands.get(id).map(|command| &command.spec)
    }

    /// All registered commands, ordered by id.
    pub fn commands(&self) -> impl Iterator<Item = &CommandSpec> {
        self.commands.values().map(|command| &command.spec)
    }

    /// Whether `command` was registered as failing without arguments.
    pub fn requires_arguments(&self, command: &CommandId) -> bool {
        self.commands
            .get(command)
            .is_some_and(|command| command.requires_arguments)
    }

    /// Words that find `command` in the command palette besides its name.
    pub fn keywords(&self, command: &CommandId) -> &'static [&'static str] {
        (self.commands.get(command)).map_or(&[], |command| command.keywords)
    }

    /// Menus in display order.
    pub fn menus(&self) -> Vec<&MenuSpec> {
        let mut menus: Vec<&MenuSpec> = self.menus.iter().collect();
        menus.sort_by(|a, b| (a.order, &a.id).cmp(&(b.order, &b.id)));
        menus
    }

    /// The menus that open from a row of `menu`.
    pub fn submenus(&self, menu: &MenuId) -> impl Iterator<Item = &MenuSpec> {
        (self.menus.iter()).filter(move |spec| spec.place == MenuPlace::Menu(menu.clone()))
    }

    /// The titles of the menus that lead to the items of `menu`, such as
    /// `Git › Review`.
    pub fn menu_path(&self, menu: &MenuSpec) -> String {
        let parent = match &menu.place {
            MenuPlace::Menu(id) => self.menus.iter().find(|spec| &spec.id == id),
            MenuPlace::Bar | MenuPlace::Label => None,
        };
        match parent {
            Some(parent) => format!("{}{SEPARATOR}{}", self.menu_path(parent), menu.title),
            None => menu.title.clone(),
        }
    }

    /// Items of `menu` in display order.
    pub fn menu_items(&self, menu: &MenuId) -> Vec<&MenuItem> {
        let mut items: Vec<&MenuItem> = self
            .menu_items
            .iter()
            .filter(|item| &item.menu == menu)
            .collect();
        items.sort_by(|a, b| (a.order, &a.id).cmp(&(b.order, &b.id)));
        items
    }

    /// Items of the context menu of `context` in display order.
    pub fn context_menu_items(&self, context: &MenuContext) -> Vec<&ContextMenuItem> {
        let mut items: Vec<&ContextMenuItem> = (self.context_menu_items.iter())
            .filter(|item| &item.context == context)
            .collect();
        items.sort_by(|a, b| (a.order, &a.id).cmp(&(b.order, &b.id)));
        items
    }

    /// Every context that has at least one item, ordered.
    pub fn menu_contexts(&self) -> Vec<&MenuContext> {
        let mut contexts: Vec<&MenuContext> = (self.context_menu_items.iter())
            .map(|item| &item.context)
            .collect();
        contexts.sort();
        contexts.dedup();
        contexts
    }

    /// Toolbar items in display order.
    pub fn toolbar(&self) -> Vec<&ToolbarItem> {
        let mut items: Vec<&ToolbarItem> = self.toolbar.iter().collect();
        items.sort_by(|a, b| (a.order, &a.id).cmp(&(b.order, &b.id)));
        items
    }

    /// The buttons of every view, in registration order.
    pub fn all_view_actions(&self) -> impl Iterator<Item = &ViewAction> {
        self.view_actions.iter()
    }

    /// The buttons of `view` in display order.
    pub fn view_actions(&self, view: &ViewId) -> Vec<&ViewAction> {
        let mut actions: Vec<&ViewAction> = (self.view_actions.iter())
            .filter(|action| &action.view == view)
            .collect();
        actions.sort_by_key(|action| (action.order, &action.command));
        actions
    }

    /// All key bindings, in registration order.
    pub fn key_bindings(&self) -> &[KeyBinding] {
        &self.key_bindings
    }

    /// The chord bound to `command` with exactly `args`, for menu hints.
    pub fn chord_for(&self, command: &CommandId, args: Option<&Value>) -> Option<&KeyChord> {
        self.key_bindings
            .iter()
            .find(|binding| &binding.command == command && binding.args.as_ref() == args)
            .map(|binding| &binding.chord)
    }

    /// The other bindings of the chord that `command` with `args` is bound
    /// to, in registration order.
    pub fn shared_bindings(&self, command: &CommandId, args: Option<&Value>) -> Vec<&KeyBinding> {
        let Some(chord) = self.chord_for(command, args) else {
            return Vec::new();
        };
        (self.key_bindings.iter())
            .filter(|binding| {
                &binding.chord == chord
                    && !(&binding.command == command && binding.args.as_ref() == args)
            })
            .collect()
    }

    /// Views registered at `location`, in display order. Where a docked one is
    /// now is in [`crate::Shell::dock_of`].
    pub fn views(&self, location: ViewLocation) -> Vec<&ViewSpec> {
        let mut views: Vec<&ViewSpec> = self
            .views
            .iter()
            .map(|(spec, _)| spec)
            .filter(|spec| spec.location == location)
            .collect();
        views.sort_by(|a, b| (a.order, &a.id).cmp(&(b.order, &b.id)));
        views
    }

    /// The docked view registered as `id`, if any.
    pub fn view(&self, id: &ViewId) -> Option<&ViewSpec> {
        self.views
            .iter()
            .map(|(spec, _)| spec)
            .find(|spec| &spec.id == id)
    }

    /// Text supplied by active modules for the status bar, in display order.
    pub fn status_items<'a>(&'a self, shell: &'a Shell) -> impl Iterator<Item = String> + 'a {
        self.status_entries(shell).map(|(_, label, _)| label.text)
    }

    /// Visible status labels and their optional controls, in display order.
    pub fn status_entries<'a>(
        &'a self,
        shell: &'a Shell,
    ) -> impl Iterator<Item = (Option<&'static str>, StatusLabel, Option<&'a StatusAction>)> + 'a
    {
        self.status_items
            .iter()
            .filter_map(move |item| Some((item.id, (item.label)(shell)?, item.action.as_ref())))
    }

    /// Moves everything from `staged` into `self`. The caller has already
    /// checked for conflicts.
    pub(crate) fn merge(&mut self, staged: Contributions) {
        self.commands.extend(staged.commands);
        self.menus.extend(staged.menus);
        self.menu_items.extend(staged.menu_items);
        self.context_menu_items.extend(staged.context_menu_items);
        self.toolbar.extend(staged.toolbar);
        self.toolbar_groups.extend(staged.toolbar_groups);
        self.profiles.extend(staged.profiles);
        self.view_actions.extend(staged.view_actions);
        self.key_bindings.extend(staged.key_bindings);
        self.views.extend(staged.views);
        self.document_factories.extend(staged.document_factories);
        self.extension_points.extend(staged.extension_points);
        self.status_items.extend(staged.status_items);
        self.status_items.sort_by_key(|item| item.order);
        self.document_observers.extend(staged.document_observers);
        self.gutter_handlers.extend(staged.gutter_handlers);
        self.session_states.extend(staged.session_states);
    }

    pub(crate) fn view_provider(&self, id: &ViewId) -> Option<&Rc<dyn ViewProvider>> {
        self.views
            .iter()
            .find(|(spec, _)| &spec.id == id)
            .map(|(_, provider)| provider)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_are_canonicalised() {
        assert_eq!(
            KeyChord::parse("shift-ctrl-s").unwrap().as_str(),
            "ctrl-shift-s"
        );
        assert_eq!(
            KeyChord::parse("alt-ctrl-f4").unwrap().as_str(),
            "ctrl-alt-f4"
        );
        assert_eq!(KeyChord::parse("f5").unwrap().as_str(), "f5");
        assert_eq!(
            KeyChord::parse("ctrl-pagedown").unwrap().display(),
            "Ctrl+Page Down"
        );
        assert_eq!(
            KeyChord::parse("ctrl-shift-s").unwrap().display(),
            "Ctrl+Shift+S"
        );
    }

    #[test]
    fn keys_with_a_sign_are_written_as_the_sign() {
        for (text, display) in [
            ("ctrl-/", "Ctrl+/"),
            ("alt-ctrl-?", "Ctrl+Alt+?"),
            ("ctrl--", "Ctrl+-"),
            ("shift-ctrl--", "Ctrl+Shift+-"),
        ] {
            assert_eq!(KeyChord::parse(text).unwrap().display(), display);
        }
        for chord in ["/", "-", "shift--"] {
            assert_eq!(
                KeyChord::parse(chord),
                Err(KeyChordError::WouldInterceptTyping(chord.to_owned()))
            );
        }
    }

    #[test]
    fn chords_that_would_swallow_typing_are_rejected() {
        for chord in ["a", "shift-a", "enter", "escape", "shift-tab", "space", "7"] {
            assert_eq!(
                KeyChord::parse(chord),
                Err(KeyChordError::WouldInterceptTyping(chord.to_owned())),
                "{chord}"
            );
        }
    }

    #[test]
    fn malformed_chords_are_rejected_with_a_reason() {
        assert_eq!(KeyChord::parse(""), Err(KeyChordError::Empty));
        assert_eq!(
            KeyChord::parse("cmd-s"),
            Err(KeyChordError::UnknownModifier("cmd".into()))
        );
        assert_eq!(
            KeyChord::parse("ctrl-ctrl-s"),
            Err(KeyChordError::RepeatedModifier("ctrl".into()))
        );
        assert_eq!(
            KeyChord::parse("ctrl-S"),
            Err(KeyChordError::UnknownKey("S".into()))
        );
        assert_eq!(
            KeyChord::parse("ctrl-f13"),
            Err(KeyChordError::UnknownKey("f13".into()))
        );
        assert_eq!(
            KeyChord::parse("ctrl-"),
            Err(KeyChordError::UnknownKey(String::new()))
        );
    }
}
