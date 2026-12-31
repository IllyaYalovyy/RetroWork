//! Workbench state that is independent of how it is drawn: open documents,
//! active views, status text, output and the event trace.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Weak},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    CommandContext, CommandError, Computer, NamedFolders, NativeValue, ViewTarget,
    contribution::{ViewLocation, ViewSpec},
    core::{VIEW_MESSAGES, VIEW_OUTPUT},
    document_file::FileIdentity,
    groups::{EditorGroups, GroupId, SplitAxis},
    id::{CommandId, DocumentId, DocumentKind, ModuleId, ViewId},
    layout::DockLayout,
    line_edit::LineCommand,
    model::{FileCount, SourceChoices, ViewEvent, ViewProvider},
    profiles::{Arrangement, Profiles},
    recovery::FinishedEdit,
    review::ReviewCommand,
    state::{PersistedDocument, SavedTabs, WindowSize},
    tabs::ClosedDocuments,
    text::{TextPoint, Tone},
    text_log::{TextLine, TextLog},
};

pub(crate) const DETACHED_RESOURCE_PREFIX: &str = "retrowork:detached:";

/// Why an answer about unsaved edits does not count.
const CHANGED_MEANWHILE: &str =
    "Document changed while confirmation was open; request the action again";

/// The wording of a question that requires explicit consent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    /// Names the question in control ids and the trace, such as `discard`.
    pub kind: &'static str,
    /// Heading of the dialog.
    pub title: String,
    /// Explanation of what will happen.
    pub detail: String,
    /// The label of the button that agrees.
    pub agree: &'static str,
    /// What Enter does.
    pub enter: Answer,
}

/// What the user can answer to a question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Nothing happens. What Enter does if agreeing loses something for good.
    Cancel,
    /// What the question is about happens.
    Agree,
    /// The document is saved, and closes if that succeeds. A front end offers
    /// this only if it is what Enter does.
    Save,
}

/// One question for the front end to put to the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirmation {
    sequence: u64,
    document: Option<DocumentId>,
    question: Question,
}

impl Confirmation {
    /// The document the question is about, if it is tied to one tab.
    pub fn document(&self) -> Option<DocumentId> {
        self.document
    }

    /// What to ask.
    pub fn question(&self) -> &Question {
        &self.question
    }
}

type ConfirmedAction = Box<dyn FnOnce(&mut CommandContext<'_>) -> Result<(), CommandError>>;

/// What a module does once documents that it asked to close are closed. It gets their
/// tabs.
type ClosedAction = Box<dyn FnOnce(SavedTabs, &mut CommandContext<'_>) -> Result<(), CommandError>>;

/// Work authorized by agreeing; only the platform retains its payload.
enum Consent {
    /// Close documents and lose the edits of these revisions.
    Close {
        closing: Closing,
        unsaved: Vec<(DocumentId, u64)>,
    },
    /// Deliver an event that loses the edits of one revision.
    Discard { event: ViewEvent, revision: u64 },
    /// Deliver an event that a module asked about.
    Event(ViewEvent),
    /// Run the agreed action even when it concerns several tabs.
    Action(Option<ModuleId>, ConfirmedAction),
}

/// Documents that close together, once their edits are saved or given up.
struct Closing {
    /// The documents that end, also where another one shows them as its parts.
    ending: Vec<DocumentId>,
    /// The documents that lose only their tabs and go on as parts of others.
    going_on: Vec<DocumentId>,
    then: AfterClosing,
}

/// What follows once documents are closed.
enum AfterClosing {
    Nothing,
    /// Go on with the end of the window.
    Quit,
    /// Tell the module that asked for it.
    Action(Option<ModuleId>, ClosedAction),
}

/// A document open in the centre area.
pub struct Document {
    /// Identifies the document while it stays open.
    pub id: DocumentId,
    /// The kind of document, which decides how it is opened and restored.
    pub kind: DocumentKind,
    /// The lookup and persistence key. A detached draft uses a key of its own.
    pub resource: String,
    pub(crate) resource_sequence: u64,
    /// Tab title.
    pub title: String,
    /// Supplies the document's content and handles its events.
    pub provider: Rc<dyn ViewProvider>,
    /// The module that registered it.
    pub owner: ModuleId,
    pub(crate) backing_file: Option<PathBuf>,
    pub(crate) opened_paths: BTreeSet<PathBuf>,
}

impl Document {
    const MAX_OPEN_PATHS: usize = 16;

    fn accepts_open_path(&self, path: &Path, key: &str) -> bool {
        self.resource == key
            && self
                .backing_file
                .as_deref()
                .is_some_and(|backing| backing != path)
            && (self.opened_paths.len() < Self::MAX_OPEN_PATHS || self.opened_paths.contains(path))
            && path.is_absolute()
            && path.as_os_str().len() <= 4096
            && !path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
    }

    /// Other paths used to open this file, including paths through symlinks.
    pub fn opened_paths(&self) -> impl Iterator<Item = &Path> {
        self.opened_paths.iter().map(PathBuf::as_path)
    }

    /// The same paths as they are saved.
    pub(crate) fn saved_open_paths(&self) -> Vec<String> {
        (self.opened_paths())
            .filter_map(|path| path.to_str().map(str::to_owned))
            .collect()
    }

    /// The normalized path recorded for this tab, if it has a backing file.
    pub fn backing_file(&self) -> Option<&Path> {
        self.backing_file.as_deref()
    }

    /// The file or folder that the document is about: its file, also one that is gone, or
    /// what it was made of.
    pub fn subject(&self) -> Option<PathBuf> {
        (self.backing_file.clone())
            .or_else(|| self.provider.subject())
            .or_else(|| Some(self.provider.analysis_session()?.path()))
    }
}

/// The title of a document that shows the file at `path`.
fn file_title(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

/// How a document that was asked for comes to the front.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Showing {
    /// In a tab that stays.
    Tab,
    /// As a part of the document in front if that shows the file, or else in
    /// a tab that stays.
    InPlace,
    /// In a tab that the next document opened like this takes over.
    Preview,
    /// As a part of the document in front if that shows the file, or else like
    /// [`Self::Preview`].
    Look,
}

impl Showing {
    /// Whether the user only looks at the document, whose tab gives way to the
    /// next one.
    pub(crate) fn is_look(self) -> bool {
        matches!(self, Self::Preview | Self::Look)
    }

    /// Whether the document can be shown as a part of the one in front.
    pub(crate) fn is_in_place(self) -> bool {
        matches!(self, Self::InPlace | Self::Look)
    }
}

/// Something a handler asks the platform to do once the handler has returned.
/// Deferring keeps handlers from re-entering the platform.
pub(crate) enum ShellRequest {
    DocumentSaveFinished {
        path: PathBuf,
        aliases: Vec<PathBuf>,
        succeeded: bool,
    },
    DocumentsReloaded(BTreeSet<PathBuf>),
    FilesMoved(Vec<(PathBuf, PathBuf)>),
    WorkspaceFilesEdited(Vec<PathBuf>),
    FilesReplaced(Vec<(PathBuf, Arc<str>)>),
    ConfirmedAction(Option<ModuleId>, ConfirmedAction),
    DocumentEvent {
        document: DocumentId,
        event: ViewEvent,
    },
    OpenDocument {
        kind: DocumentKind,
        resource: String,
        event: Option<ViewEvent>,
        is_exact: bool,
        showing: Showing,
    },
    HoldDocument {
        host: DocumentId,
        kind: DocumentKind,
        path: PathBuf,
    },
    ReopenTabs(SavedTabs),
    ShowView(ViewId, Option<NativeValue>),
    RunCommand {
        command: CommandId,
        args: Option<Value>,
    },
}

/// A directory selection requested by a plugin command.
#[derive(Clone, Debug)]
pub struct FolderRequest {
    /// Label of the button that confirms the chosen folder.
    pub confirm: String,
    /// Command that receives the chosen folder.
    pub command: CommandId,
    /// Arguments carried to the command only after the picker confirms a folder.
    /// The selected path supplies the `directory` argument.
    pub args: serde_json::Map<String, Value>,
}

/// A system save dialog whose response belongs to a specific document.
#[derive(Clone, Debug)]
pub struct SavePathRequest {
    /// The document being saved.
    pub document: DocumentId,
    /// Folder the dialog starts in.
    pub directory: std::path::PathBuf,
    /// File name the dialog starts with.
    pub name: String,
    /// Command that receives the chosen path.
    pub command: CommandId,
}

/// A new file picker with an initial directory and name.
#[derive(Clone, Debug)]
pub struct NewPathRequest {
    /// Folder the dialog starts in.
    pub directory: PathBuf,
    /// File name the dialog starts with.
    pub name: String,
    /// Command that receives the new path.
    pub command: CommandId,
}

/// The part of a name that is selected at first in the field of a
/// [`NameRequest`], ready to be typed over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamePart {
    /// All of it.
    All,
    /// What stands before the extension of a file.
    Stem,
    /// The folders before the last slash.
    Folder,
}

impl NamePart {
    /// How many bytes of `name` the part has.
    pub fn length(self, name: &str) -> usize {
        match self {
            Self::All => name.len(),
            Self::Stem => (name.rfind('.').filter(|&dot| dot > 0)).unwrap_or(name.len()),
            Self::Folder => name.rfind('/').unwrap_or(0),
        }
    }
}

/// A question for a name or another short text, asked in a small dialog.
#[derive(Clone, Debug)]
pub struct NameRequest {
    /// Names the dialog in its automation ids, such as `rename-file`.
    pub kind: &'static str,
    /// The title, such as `Rename main.rs`.
    pub title: String,
    /// More about what will happen, shown above the field.
    pub detail: String,
    /// Label of the button that confirms the name.
    pub confirm: &'static str,
    /// The name the field starts with.
    pub name: String,
    /// The part of it that is selected.
    pub selected: NamePart,
    /// Why this name cannot be used, if the user has to change it.
    pub problem: Option<String>,
    /// Whether nobody may see what is typed, as for a password.
    pub is_secret: bool,
    /// Command that hears of it, with the same arguments, when the user gives no answer.
    pub cancel: Option<CommandId>,
    /// Command that receives the answer.
    pub command: CommandId,
    /// Arguments carried to the command, with the answer as its `name`.
    pub args: serde_json::Map<String, Value>,
}

/// A path chooser requested by a plugin.
#[derive(Clone, Debug)]
pub enum PathRequest {
    /// Choose an existing folder.
    Folder(FolderRequest),
    /// Choose an existing file; the command receives it.
    File(CommandId),
    /// Choose the path of a file to create.
    New(NewPathRequest),
    /// Enter the name of a file or folder.
    Name(NameRequest),
    /// Choose where to save a document.
    Save(SavePathRequest),
}

/// Something the front end asks of the desktop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopRequest {
    /// Open a local file or folder in the program the user chose for it.
    Open(PathBuf),
    /// Open a web page, an `http` or `https` address, in the browser. It can be one of the
    /// computer that has the projects, see [`AddressCommand`](crate::AddressCommand).
    Browse(String),
    /// Open a web page whose address is right on the computer of the user.
    BrowseHere(String),
    /// Put text on the clipboard.
    Copy(String),
    /// Bring the window to the front.
    Raise,
}

/// Exclusive ownership of a destination until a background save succeeds or fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceChange {
    sequence: u64,
    document: DocumentId,
    resource: String,
    title: String,
    backing_file: Option<PathBuf>,
    file_identity: Option<FileIdentity>,
}

impl ResourceChange {
    fn matches_file(&self, path: &Path, identity: Option<FileIdentity>) -> bool {
        self.backing_file.as_deref() == Some(path)
            || (identity.is_some() && self.file_identity == identity)
    }
}

/// A place in the workbench that a command can ask to receive keyboard focus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FocusTarget {
    /// The command palette, which the front end opens.
    CommandPalette,
    /// The command palette, to choose a command for the one named here. That one
    /// runs with these arguments, to which the front end adds the `command`, its
    /// `args` and its `title` that were chosen.
    CommandFor(CommandId, Value),
    /// The dialog that changes the shortcut which runs a command with these
    /// arguments, which the front end opens.
    ShortcutOf(CommandId, Option<Value>),
    /// The filter field of the active document.
    DocumentFilter,
    /// The input field of a docked view.
    ViewInput(ViewId),
    /// The tree of a docked view.
    ViewTree(ViewId),
    /// The lines of text of a docked view, or the changes that it shows.
    ViewText(ViewId),
    /// The editor of the active source document, with its cursor unchanged.
    DocumentEditor,
    /// The search field of the find bar: the one of the text that has the
    /// keyboard ([`Shell::is_text_focused`]), or else of the active source document.
    Find,
    /// The search field of the active source document's find and replace bar.
    DocumentReplace,
    /// The line field of the active source document's go-to-line bar.
    DocumentGoToLine,
}

/// One entry of the semantic event trace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEvent {
    /// Position in the trace; grows by one per event.
    pub seq: u64,
    /// Dotted category, e.g. `command.executed` or `ui.mouse_down`.
    pub kind: String,
    /// What happened, in words that tests can match.
    pub detail: String,
}

/// A bounded, ordered record of what happened: raw input the workbench
/// received, commands that ran, documents and views that changed.
///
/// Tests read it to prove that an outcome was caused by input travelling the
/// real route (input event, then command) rather than by a direct call.
pub struct Trace {
    events: VecDeque<TraceEvent>,
    next_seq: u64,
    capacity: usize,
}

impl Trace {
    /// Events kept before the oldest are dropped.
    pub const DEFAULT_CAPACITY: usize = 2000;

    fn new(capacity: usize) -> Self {
        Self {
            events: VecDeque::new(),
            next_seq: 1,
            capacity,
        }
    }

    /// Appends an event, dropping the oldest when the trace is full.
    pub fn record(&mut self, kind: &str, detail: impl Into<String>) {
        if self.events.len() == self.capacity {
            self.events.pop_front();
        }
        self.events.push_back(TraceEvent {
            seq: self.next_seq,
            kind: kind.to_owned(),
            detail: detail.into(),
        });
        self.next_seq += 1;
    }

    /// Events with `seq > after`, oldest first.
    pub fn since(&self, after: u64) -> Vec<TraceEvent> {
        self.events
            .iter()
            .filter(|event| event.seq > after)
            .cloned()
            .collect()
    }

    /// Sequence number of the newest event, or 0 when nothing was recorded.
    pub fn last_seq(&self) -> u64 {
        self.next_seq - 1
    }
}

/// The messages of the application, a source of the Output pane. Shared between the
/// shell (writers) and the view of them (reader).
#[derive(Default)]
pub struct OutputLog {
    lines: RefCell<TextLog>,
    unseen: Cell<usize>,
}

impl OutputLog {
    /// Adds a line, or several when the text has line breaks.
    pub fn append(&self, text: impl Into<String>, tone: Tone) {
        self.extend([TextLine::new(text, tone)]);
    }

    /// Adds lines at the end, which belong together. The application's log of itself
    /// has them too.
    pub fn extend(&self, lines: impl IntoIterator<Item = TextLine>) {
        let mut failed = false;
        let lines = (lines.into_iter()).inspect(|line| match line.tone {
            Tone::Error => {
                failed = true;
                tracing::error!(target: "output", "{}", line.text);
            }
            Tone::Warning => tracing::warn!(target: "output", "{}", line.text),
            _ => tracing::info!(target: "output", "{}", line.text),
        });
        self.lines.borrow_mut().extend(lines);
        self.unseen.set(self.unseen.get() + usize::from(failed));
    }

    /// Removes every line.
    pub fn clear(&self) {
        self.lines.borrow_mut().clear();
        self.mark_seen();
    }

    /// The current lines. Later changes do not affect them.
    pub fn lines(&self) -> TextLog {
        self.lines.borrow().clone()
    }

    /// How many errors came since the user last had the lines on screen.
    pub fn unseen_errors(&self) -> usize {
        self.unseen.get()
    }

    pub(crate) fn mark_seen(&self) {
        self.unseen.set(0);
    }
}

/// The documents that one document shows as parts of itself.
#[derive(Default)]
struct HeldDocuments {
    documents: BTreeSet<DocumentId>,
    /// The one the user works in.
    focused: Option<DocumentId>,
}

/// The status bar text.
struct Status {
    text: String,
    /// If it says that something failed, the view that tells more.
    failure: Option<ViewId>,
    /// How often the text was set.
    revision: u64,
}

/// Workbench state that does not depend on how it is drawn. Handlers change
/// it directly or queue requests that the platform carries out after the
/// handler returns.
pub struct Shell {
    /// A question the front end has not taken yet.
    confirmation: Option<Confirmation>,
    /// The question that awaits an answer, and what agreeing authorizes.
    consent: Option<(Confirmation, Consent)>,
    closing: Option<Closing>,
    next_request_sequence: u64,
    path_request: Option<PathRequest>,
    name_change: Option<NameRequest>,
    desktop_request: Option<DesktopRequest>,
    resource_changes: BTreeMap<DocumentId, ResourceChange>,
    edit_files: Vec<(PathBuf, Option<FileIdentity>)>,
    edit_lease: Weak<()>,
    /// Held while the window has an edit that the disk may still refuse.
    held_saves: Weak<()>,
    /// Dependency checkouts and the open workspaces that analyze them.
    dependency_workspaces: BTreeMap<PathBuf, Vec<PathBuf>>,
    /// Managed source caches, including checkouts outside open projects.
    read_only_source_roots: BTreeSet<PathBuf>,
    /// When workspaces share a dependency, use the workspace of the last jump.
    dependency_contexts: BTreeMap<PathBuf, PathBuf>,
    named_folders: NamedFolders,
    computer: Computer,
    /// Edits whose journals wait until the recovery file has the unsaved texts.
    pub(crate) finished_edits: Vec<FinishedEdit>,
    /// The name of this session's recovery file.
    pub(crate) edit_recovery: Option<String>,
    /// Why there is no recovery file.
    pub(crate) edit_recovery_error: Option<String>,
    /// The documents whose unsaved texts the recovery files have.
    pub(crate) protected: BTreeSet<DocumentId>,
    next_document_id: u64,
    resource_sequence: u64,
    documents: Vec<Document>,
    groups: EditorGroups,
    document_activations: u64,
    /// Documents shown as parts of another one, by the document that shows them.
    held: BTreeMap<DocumentId, HeldDocuments>,
    /// The document in the tab that the next preview takes over.
    preview: Option<DocumentId>,
    pub(crate) closed: ClosedDocuments,
    source_choices: Option<SourceChoices>,
    /// The views modules registered for a dock, in display order.
    dockable_views: Vec<ViewSpec>,
    /// What the Output pane can show, in display order.
    output_sources: Vec<ViewSpec>,
    active_views: BTreeMap<ViewLocation, ViewId>,
    /// The dock that the user worked in last.
    dock_in_use: Option<ViewLocation>,
    view_contexts: BTreeMap<ViewLocation, NativeValue>,
    layout: DockLayout,
    window_size: Option<WindowSize>,
    /// Whether the user works in the window, not in another one.
    pub(crate) window_active: bool,
    pub(crate) profiles: Profiles,
    status: Status,
    output: Rc<OutputLog>,
    trace: Trace,
    quit_requested: bool,
    restart_requested: bool,
    focus_request: Option<FocusTarget>,
    field_request: Option<(ViewTarget, String)>,
    line_command: Option<LineCommand>,
    review_command: Option<ReviewCommand>,
    /// Where the editor of each document has its cursor, as the front end reports.
    cursors: BTreeMap<DocumentId, TextPoint>,
    /// What each module counts in files.
    pub(crate) file_counts: BTreeMap<ModuleId, BTreeMap<PathBuf, FileCount>>,
    text_focused: bool,
    /// The dock with the keyboard, and whether what has it there may take text.
    keyboard: Option<(ViewLocation, bool)>,
    /// The dock whose pane had the keyboard and gave way to a failure, and that pane.
    replaced_pane: Option<(ViewLocation, ViewId)>,
    pub(crate) requests: VecDeque<ShellRequest>,
}

impl Default for Shell {
    fn default() -> Self {
        Self {
            confirmation: None,
            consent: None,
            closing: None,
            next_request_sequence: 0,
            path_request: None,
            name_change: None,
            desktop_request: None,
            resource_changes: BTreeMap::new(),
            edit_files: Vec::new(),
            edit_lease: Weak::new(),
            held_saves: Weak::new(),
            dependency_workspaces: BTreeMap::new(),
            read_only_source_roots: BTreeSet::new(),
            dependency_contexts: BTreeMap::new(),
            named_folders: NamedFolders::default(),
            computer: Computer::default(),
            finished_edits: Vec::new(),
            edit_recovery: None,
            edit_recovery_error: None,
            protected: BTreeSet::new(),
            next_document_id: 0,
            resource_sequence: 0,
            documents: Vec::new(),
            groups: EditorGroups::default(),
            document_activations: 0,
            held: BTreeMap::new(),
            preview: None,
            closed: ClosedDocuments::default(),
            source_choices: None,
            dockable_views: Vec::new(),
            output_sources: Vec::new(),
            active_views: BTreeMap::new(),
            dock_in_use: None,
            view_contexts: BTreeMap::new(),
            layout: DockLayout::default(),
            window_size: None,
            window_active: true,
            profiles: Profiles::default(),
            status: Status {
                text: "Ready".to_owned(),
                failure: None,
                revision: 0,
            },
            output: Rc::default(),
            trace: Trace::new(Trace::DEFAULT_CAPACITY),
            quit_requested: false,
            restart_requested: false,
            focus_request: None,
            field_request: None,
            line_command: None,
            review_command: None,
            cursors: BTreeMap::new(),
            file_counts: BTreeMap::new(),
            text_focused: false,
            keyboard: None,
            replaced_pane: None,
            requests: VecDeque::new(),
        }
    }
}

/// Checks ownership against the current graph, including nested source roots.
fn owns_dependency(sources: &BTreeMap<PathBuf, Vec<PathBuf>>, file: &Path, root: &Path) -> bool {
    file.ancestors().any(|dir| {
        sources
            .get(dir)
            .is_some_and(|owners| owners.iter().any(|owner| owner == root))
    })
}

impl Shell {
    /// Announces that a document has adopted changed contents from disk.
    pub fn document_reloaded(&mut self, path: PathBuf) {
        if let Some(ShellRequest::DocumentsReloaded(paths)) = self.requests.back_mut() {
            paths.insert(path);
        } else {
            self.requests
                .push_back(ShellRequest::DocumentsReloaded(BTreeSet::from([path])));
        }
    }

    /// Announces a successful write to observers after the handler returns.
    pub fn document_saved(&mut self, path: PathBuf) {
        self.document_save_finished(path, true);
    }

    /// Announces a write attempt after the document can collect its result.
    pub fn document_save_finished(&mut self, path: PathBuf, succeeded: bool) {
        self.document_save_finished_with_aliases(path, Vec::new(), succeeded);
    }

    /// Announces a save with aliases the writer verified against the destination.
    pub fn document_save_finished_with_aliases(
        &mut self,
        path: PathBuf,
        aliases: Vec<PathBuf>,
        succeeded: bool,
    ) {
        self.trace.record(
            if succeeded {
                "document.saved"
            } else {
                "document.save-failed"
            },
            path.display().to_string(),
        );
        self.requests.push_back(ShellRequest::DocumentSaveFinished {
            path,
            aliases,
            succeeded,
        });
    }

    /// Requests a directory picker; confirmation invokes the command with a `directory` argument.
    pub fn choose_folder(&mut self, request: FolderRequest) {
        self.path_request = Some(PathRequest::Folder(request));
    }
    /// Requests the system save dialog, returning `document` and `path` to its command.
    pub fn choose_save_path(&mut self, request: SavePathRequest) {
        self.path_request = Some(PathRequest::Save(request));
    }
    /// Requests a file picker, returning a single `path` to its command.
    pub fn choose_file(&mut self, command: CommandId) {
        self.path_request = Some(PathRequest::File(command));
    }

    /// Requests a new file picker, returning a single `path` to its command.
    pub fn choose_new_path(&mut self, request: NewPathRequest) {
        self.path_request = Some(PathRequest::New(request));
    }

    /// Asks for the name of a file or folder.
    pub fn ask_name(&mut self, request: NameRequest) {
        self.path_request = Some(PathRequest::Name(request));
    }

    /// Asks once more for a name, because of the `problem` with the one in `request`.
    pub fn ask_name_again(&mut self, request: NameRequest, problem: String) {
        self.trace_mut().record("name.refused", &problem);
        self.ask_name(NameRequest {
            problem: Some(problem),
            ..request
        });
    }

    /// Changes the question of the same `kind` that is asked now, for example to tell why
    /// nothing can be renamed. A name that the user has changed stays. After the answer
    /// this does nothing.
    pub fn change_name_request(&mut self, request: NameRequest) {
        match &mut self.path_request {
            // The front end has not taken it yet.
            Some(PathRequest::Name(asked)) if asked.kind == request.kind => *asked = request,
            _ => self.name_change = Some(request),
        }
    }

    /// Takes the changed question for the front end.
    pub fn take_name_change(&mut self) -> Option<NameRequest> {
        self.name_change.take()
    }

    /// Takes the pending system picker request for the front end.
    pub fn take_path_request(&mut self) -> Option<PathRequest> {
        self.path_request.take()
    }

    /// Asks the front end for something only the desktop can do.
    pub fn ask_desktop(&mut self, request: DesktopRequest) {
        self.desktop_request = Some(request);
    }

    /// Takes what a command asked of the desktop.
    pub fn take_desktop_request(&mut self) -> Option<DesktopRequest> {
        self.desktop_request.take()
    }

    /// Whether another document uses the path or captured identity, or is saving to it.
    pub fn file_in_use(&self, id: DocumentId, path: &Path, identity: Option<FileIdentity>) -> bool {
        self.file_in_use_except(Some(id), path, identity)
    }

    /// Whether any document or pending file operation owns the resolved path.
    pub fn file_path_in_use(&self, path: &Path) -> bool {
        self.file_in_use_except(None, path, None)
    }

    fn file_in_use_except(
        &self,
        except: Option<DocumentId>,
        path: &Path,
        identity: Option<FileIdentity>,
    ) -> bool {
        self.edit_file_reserved(path, identity)
            || self.documents.iter().any(|other| {
                Some(other.id) != except
                    && (other.backing_file.as_deref() == Some(path)
                        || (identity.is_some() && other.provider.file_identity() == identity)
                        || (other.backing_file.is_none()
                            && other.provider.session().is_some_and(|session| {
                                session.backing_path().as_deref() == Some(path)
                            }))
                        || self
                            .resource_changes
                            .get(&other.id)
                            .is_some_and(|change| change.matches_file(path, identity)))
            })
    }

    /// Replaces the source map when the set of open projects or packages changes.
    pub fn set_dependency_workspaces(&mut self, sources: BTreeMap<PathBuf, Vec<PathBuf>>) {
        self.dependency_workspaces = sources;
        let workspaces = &self.dependency_workspaces;
        self.dependency_contexts
            .retain(|file, root| owns_dependency(workspaces, file, root));
        self.reconcile_open_sources();
    }

    /// Registers read-only source roots independently of workspace analysis ownership.
    pub fn protect_source_roots(&mut self, roots: impl IntoIterator<Item = PathBuf>) {
        self.read_only_source_roots.extend(roots);
        self.reconcile_open_sources();
    }

    /// Tests editability by canonical source path, including for unopened files.
    pub fn is_read_only_source(&self, file: &Path) -> bool {
        self.dependency_workspace(file).is_some() || self.is_cached_source(file)
    }

    /// Canonical cache roots registered at activation or during discovery.
    pub fn read_only_source_roots(&self) -> impl Iterator<Item = &Path> {
        self.read_only_source_roots.iter().map(PathBuf::as_path)
    }

    fn is_cached_source(&self, file: &Path) -> bool {
        self.read_only_source_roots
            .iter()
            .any(|root| file.starts_with(root))
    }

    fn reconcile_open_sources(&self) {
        for document in &self.documents {
            if let Some(file) = document.backing_file()
                && let Some(session) = document.provider.analysis_session()
            {
                session.set_dependency_read_only(self.is_read_only_source(file));
            }
        }
    }

    /// Selects the owning analysis workspace for a dependency reached from a result.
    pub fn use_dependency_workspace(&mut self, file: &Path, root: &Path) {
        if owns_dependency(&self.dependency_workspaces, file, root) {
            // Only retain explicit choices for open tabs and the next requested tab.
            let open = &self.documents;
            self.dependency_contexts
                .retain(|file, _| open.iter().any(|doc| doc.backing_file() == Some(file)));
            self.dependency_contexts
                .insert(file.to_owned(), root.to_owned());
        }
    }

    /// Gets a workspace that owns a canonical dependency source path.
    pub fn dependency_workspace(&self, file: &Path) -> Option<&Path> {
        if let Some(root) = self.dependency_contexts.get(file) {
            return Some(root);
        }
        file.ancestors().find_map(|dir| {
            self.dependency_workspaces
                .get(dir)?
                .first()
                .map(PathBuf::as_path)
        })
    }

    /// What is known of the computer that has the projects.
    pub fn computer(&self) -> &Computer {
        &self.computer
    }

    /// Whether the other programs of the user's desktop can open files of a project, which
    /// is not so when they are on another computer.
    pub fn desktop_has_projects(&self) -> Result<(), String> {
        self.computer.name.as_ref().map_or(Ok(()), |name| {
            Err(format!(
                "Other programs here do not see the files on {name}"
            ))
        })
    }

    /// Takes what was found out about it. The window knows its name from the beginning.
    pub(crate) fn describe_computer(&mut self, computer: Computer) {
        let name = self.computer.name.take();
        self.computer = Computer { name, ..computer };
    }

    pub(crate) fn name_computer(&mut self, name: String) {
        self.computer.name = Some(name);
    }

    /// The open projects and their libraries, as the module with the projects last said.
    pub fn named_folders(&self) -> &NamedFolders {
        &self.named_folders
    }

    /// Replaces what is known about the open projects and their libraries.
    pub fn set_named_folders(&mut self, folders: NamedFolders) {
        self.named_folders = folders;
    }

    /// Tells everything that is kept by path that files or folders have moved,
    /// each from its first to its second path.
    pub fn files_moved(&mut self, moves: Vec<(PathBuf, PathBuf)>) {
        for (source, destination) in &moves {
            self.closed.moved(source, destination);
        }
        self.requests.push_back(ShellRequest::FilesMoved(moves));
    }

    /// Tells what the texts were of files that the application changed or removed
    /// without opening them, so that somebody can keep these texts.
    pub fn files_replaced(&mut self, files: Vec<(PathBuf, Arc<str>)>) {
        if !files.is_empty() {
            self.requests.push_back(ShellRequest::FilesReplaced(files));
        }
    }

    /// Whether a pending Save As or workspace edit holds the file.
    pub fn file_reserved(&self, path: &Path, identity: Option<FileIdentity>) -> bool {
        self.file_reservation_reason(path, identity).is_some()
    }

    /// Whether a pending operation holds the file or folder, or a folder around it.
    pub fn path_reserved(&self, path: &Path) -> bool {
        let is_idle = self.resource_changes.is_empty() && self.edit_lease.strong_count() == 0;
        !is_idle && (path.ancestors()).any(|path| self.file_reserved(path, None))
    }

    /// Explains which pending operation holds the path or file identity.
    pub fn file_reservation_reason(
        &self,
        path: &Path,
        identity: Option<FileIdentity>,
    ) -> Option<&'static str> {
        if self
            .resource_changes
            .values()
            .any(|change| change.matches_file(path, identity))
        {
            Some("Save As is in progress")
        } else if self.edit_file_reserved(path, identity) {
            Some("A workspace edit is in progress")
        } else {
            None
        }
    }

    /// Whether a workspace edit worker owns this path or file identity.
    pub fn edit_file_reserved(&self, path: &Path, identity: Option<FileIdentity>) -> bool {
        self.edit_lease.strong_count() != 0
            && self.edit_files.iter().any(|(reserved, file)| {
                reserved == path || (identity.is_some() && *file == identity)
            })
    }

    /// Keeps closed targets under one worker's ownership until its lease is dropped.
    pub fn reserve_edit(&mut self, files: Vec<(PathBuf, Option<FileIdentity>)>) -> Option<Arc<()>> {
        if self.edit_lease.strong_count() != 0 {
            return None;
        }
        let lease = Arc::new(());
        self.edit_lease = Arc::downgrade(&lease);
        self.edit_files = files;
        Some(lease)
    }

    /// Keeps the state and the unsaved texts from being saved until the result is
    /// dropped, so that a crash leaves the ones that belong to the files.
    pub(crate) fn hold_saves(&mut self) -> Arc<()> {
        let held = Arc::new(());
        self.held_saves = Arc::downgrade(&held);
        held
    }

    pub(crate) fn holds_saves(&self) -> bool {
        self.held_saves.strong_count() != 0
    }

    /// Reserves a normalized resource key. Opening it activates this document while saving.
    /// For a file-backed document the resource must be the normalized destination path.
    pub fn reserve_resource(
        &mut self,
        id: DocumentId,
        resource: String,
        title: String,
        file_identity: Option<FileIdentity>,
    ) -> Result<ResourceChange, String> {
        let document = self.document(id).ok_or("Document is closed")?;
        if self.resource_changes.contains_key(&id) {
            return Err("A destination change is already running".into());
        }
        let backing_file = (document.backing_file.is_some()
            || document.provider.session().is_some())
        .then(|| PathBuf::from(&resource));
        if let Some(path) = &backing_file
            && self.file_in_use(id, path, file_identity)
        {
            return Err("it is open in another document".into());
        }
        if self
            .find_document(&document.kind, &resource)
            .is_some_and(|index| self.documents[index].id != id)
        {
            return Err("Destination is already open".into());
        }
        self.next_request_sequence = self
            .next_request_sequence
            .checked_add(1)
            .expect("request sequence exhausted");
        let change = ResourceChange {
            sequence: self.next_request_sequence,
            document: id,
            resource,
            title,
            backing_file,
            file_identity,
        };
        self.resource_changes.insert(id, change.clone());
        Ok(change)
    }

    /// Commits a successful publication or releases a failed reservation. Stale results do nothing.
    pub fn finish_resource_change(&mut self, change: ResourceChange, succeeded: bool) {
        if self.resource_changes.get(&change.document) != Some(&change) {
            return;
        }
        self.resource_changes.remove(&change.document);
        if succeeded {
            let sequence = self.next_resource_sequence();
            self.set_document_resource(
                change.document,
                change.resource,
                change.title,
                change.backing_file,
                sequence,
            );
        }
    }

    /// The file a document is saving under a new name, until publication finishes.
    pub fn pending_save_path(&self, id: DocumentId) -> Option<&Path> {
        self.resource_changes.get(&id)?.backing_file.as_deref()
    }

    pub(crate) fn workspace_resource_key(id: DocumentId, path: &Path, exists: bool) -> String {
        if exists {
            path.to_string_lossy().into_owned()
        } else {
            format!("{DETACHED_RESOURCE_PREFIX}{}:{}", id.0, path.display())
        }
    }

    /// Reserves the order of a path assignment within this workbench session.
    /// Workspace edits reserve their paths before persisting the projected assignments.
    pub(crate) fn next_resource_sequence(&mut self) -> u64 {
        self.resource_sequence += 1;
        self.resource_sequence
    }

    pub(crate) fn publish_document_resource(
        &mut self,
        id: DocumentId,
        path: &Path,
        exists: bool,
        sequence: u64,
    ) {
        let backing_file = exists.then(|| path.to_owned());
        let resource = Self::workspace_resource_key(id, path, exists);
        self.set_document_resource(id, resource, file_title(path), backing_file, sequence);
    }

    fn set_document_resource(
        &mut self,
        id: DocumentId,
        resource: String,
        title: String,
        backing_file: Option<PathBuf>,
        sequence: u64,
    ) {
        if let Some(index) = self.document_index(id) {
            self.documents[index].resource = resource;
            self.documents[index].resource_sequence = sequence;
            self.documents[index].title = title;
            if self.documents[index].backing_file != backing_file {
                self.documents[index].opened_paths.clear();
            }
            self.documents[index].backing_file = backing_file;
            self.trace.record(
                "document.retargeted",
                self.documents[index].resource.clone(),
            );
            self.set_status(format!("Document: {}", self.documents[index].resource));
        }
    }

    /// Prevents closing while a worker owns the destination, even if the text is unchanged.
    /// Returns the current close blocker for a valid document index, if any.
    pub(crate) fn document_can_close(&self, index: usize) -> Result<(), crate::CloseError> {
        if self
            .resource_changes
            .contains_key(&self.documents[index].id)
        {
            Err(crate::CloseError::Blocked(
                "A destination change is still running".into(),
            ))
        } else {
            self.documents[index].provider.can_close()
        }
    }

    /// Whether the user works in the window of the application. True until the
    /// front end reports that another one took over.
    pub fn is_window_active(&self) -> bool {
        self.window_active
    }

    /// The status bar text.
    pub fn status(&self) -> &str {
        &self.status.text
    }

    /// How often the status bar text was set. A front end that hides a message
    /// after a while tells by it that the same one was set again.
    pub fn status_revision(&self) -> u64 {
        self.status.revision
    }

    /// The view that tells more if the status bar text says that something failed.
    pub fn failure_details(&self) -> Option<&ViewId> {
        self.status.failure.as_ref()
    }

    /// Replaces the status bar text.
    pub fn set_status(&mut self, status: impl Into<String>) {
        self.status = Status {
            text: status.into(),
            failure: None,
            revision: self.status.revision + 1,
        };
    }

    /// Replaces the status bar text with what failed, which a front end shows
    /// more prominently than other messages. The view `details` tells more.
    pub fn set_failure(&mut self, message: impl Into<String>, details: ViewId) {
        self.set_status(message);
        self.status.failure = Some(details);
    }

    /// Tells what failed, in the status bar and as an error in the Output.
    pub fn report_failure(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.output.append(&message, Tone::Error);
        self.set_failure(message, ViewId::literal(VIEW_MESSAGES));
    }

    /// The messages in the Output pane.
    pub fn output(&self) -> &Rc<OutputLog> {
        &self.output
    }

    /// The ordered record of input, commands and state changes, bounded to the
    /// newest [`Trace::DEFAULT_CAPACITY`] events.
    pub fn trace(&self) -> &Trace {
        &self.trace
    }

    /// For front ends that record raw input, and handlers that record their own
    /// events.
    pub fn trace_mut(&mut self) -> &mut Trace {
        &mut self.trace
    }

    /// Open documents, in tab order.
    pub fn documents(&self) -> &[Document] {
        &self.documents
    }

    /// Finds an open document by identity, independent of tab position.
    pub fn document(&self, id: DocumentId) -> Option<&Document> {
        self.document_index(id).map(|index| &self.documents[index])
    }

    pub(crate) fn document_index(&self, id: DocumentId) -> Option<usize> {
        // Tabs are appended in document ID order and may be removed.
        self.documents
            .binary_search_by_key(&id, |document| document.id)
            .ok()
    }

    /// Index in [`Self::documents`] of the active document, the one the user
    /// works in: the front tab of the focused editor group, or the document it
    /// holds that has the focus.
    pub fn active_document_index(&self) -> Option<usize> {
        let front = self.groups.focused().active()?;
        let focused = self.held.get(&front).and_then(|held| held.focused);
        self.document_index(focused.unwrap_or(front))
    }

    /// The active document, if any is open. Commands act on it.
    pub fn active_document(&self) -> Option<&Document> {
        self.active_document_index()
            .map(|index| &self.documents[index])
    }

    /// The front tab of the focused editor group. It differs from
    /// [`Self::active_document`] while the user works in a document it holds.
    pub fn front_document(&self) -> Option<&Document> {
        self.document(self.groups.focused().active()?)
    }

    /// The documents that `host` shows as parts of itself, in the order they
    /// were opened.
    pub fn held_documents(&self, host: DocumentId) -> impl Iterator<Item = &Document> {
        (self.held.get(&host).into_iter())
            .flat_map(|held| &held.documents)
            .filter_map(|id| self.document(*id))
    }

    /// Opens the file at `path` as a part of `host`, once the current handler
    /// returns. It gets no tab of its own and does not come to the front. It
    /// stays open while `host` is; then it closes, or moves to a tab when it
    /// has unsaved edits.
    pub fn hold_document(&mut self, host: DocumentId, kind: DocumentKind, path: PathBuf) {
        self.requests
            .push_back(ShellRequest::HoldDocument { host, kind, path });
    }

    /// Makes `document` a part of `host` while both are open.
    pub(crate) fn hold(&mut self, host: DocumentId, document: DocumentId) {
        if host != document
            && [host, document]
                .iter()
                .all(|id| self.document(*id).is_some())
        {
            self.held
                .entry(host)
                .or_default()
                .documents
                .insert(document);
        }
    }

    /// Whether another document shows `document` as a part of itself.
    fn is_held(&self, document: DocumentId) -> bool {
        (self.held.values()).any(|held| held.documents.contains(&document))
    }

    /// Whether `document` is only shown as a part of another one.
    pub(crate) fn has_no_tab(&self, document: DocumentId) -> bool {
        !(self.groups.groups().iter()).any(|group| group.tabs().contains(&document))
    }

    /// Notes which part of `host` the user works in. The front end calls this
    /// while it draws, and [`Platform::focus_held_document`](crate::Platform)
    /// after it.
    pub fn focus_held_document(&mut self, host: DocumentId, document: Option<DocumentId>) {
        let before = self.active_document_index();
        let Some(held) = self.held.get_mut(&host) else {
            return;
        };
        held.focused = document.filter(|id| held.documents.contains(id));
        if self.active_document_index() != before {
            self.document_activations += 1;
            self.record_activation(before);
        }
    }

    /// Activates `document` as a part of the document in front when that one
    /// shows its file. Returns whether it does.
    pub(crate) fn activate_in_front(&mut self, document: DocumentId) -> bool {
        let file = self.document(document).and_then(Document::backing_file);
        let host = (self.front_document().zip(file))
            .filter(|(host, file)| host.id != document && host.provider.shows_file(file))
            .map(|(host, _)| host.id);
        let Some(host) = host else {
            return false;
        };
        self.hold(host, document);
        self.focus_held_document(host, Some(document));
        self.document_activations += 1;
        true
    }

    /// The editor groups and the tabs each one shows.
    pub fn editor_groups(&self) -> &EditorGroups {
        &self.groups
    }

    /// How often a document was brought to the front. It also grows when the
    /// document already was there, as after a jump within it.
    pub fn document_activations(&self) -> u64 {
        self.document_activations
    }

    /// Activates an open document without resolving its backing path again.
    pub fn activate_open_document(&mut self, id: DocumentId) {
        if let Some(index) = self.document_index(id) {
            self.activate_document(index);
        }
    }

    /// Brings the document at `index` to the front of the focused group,
    /// adding its tab there if the group does not show it. Out-of-range is
    /// ignored.
    pub(crate) fn activate_document(&mut self, index: usize) {
        let Some(document) = self.documents.get(index) else {
            return;
        };
        let before = self.active_document_index();
        self.groups.activate(document.id);
        self.document_activations += 1;
        self.record_activation(before);
    }

    /// Records `document.activated` when the active document is no longer the
    /// one at `before`.
    fn record_activation(&mut self, before: Option<usize>) {
        let now = self.active_document_index();
        if let Some(document) = now.filter(|_| now != before).map(|i| &self.documents[i]) {
            self.trace.record(
                "document.activated",
                format!("{}:{}", document.kind, document.resource),
            );
        }
    }

    /// Gives `group` the focus and brings `id` to its front, as a click on the
    /// tab does. Records `group.focused` when the focus moves.
    pub(crate) fn activate_tab(&mut self, group: GroupId, id: DocumentId) {
        if self.document_index(id).is_none() || self.groups.group(group).is_none() {
            return;
        }
        let before = self.active_document_index();
        self.move_focus(group);
        self.groups.activate(id);
        self.document_activations += 1;
        self.record_activation(before);
    }

    /// Brings another tab of the focused group to the front: the one used before
    /// the current one, or the other way round. Until [`Self::settle_tabs`] the
    /// next step goes on from there.
    pub(crate) fn pass_tabs(&mut self, back: bool) {
        let before = self.active_document_index();
        self.groups.pass_tabs(back);
        self.document_activations += 1;
        self.record_activation(before);
    }

    /// Takes the tab in front for the one used last from now on. The front end
    /// calls this once the user has stopped going through the tabs.
    pub fn settle_tabs(&mut self) {
        self.groups.settle();
    }

    /// Brings the tab on the right of the one in front to the front, or the one
    /// on the left. The first follows the last.
    pub(crate) fn show_tab_beside(&mut self, right: bool) {
        if let Some(tab) = self.groups.tab_beside(right) {
            self.activate_tab(self.groups.focused().id(), tab);
        }
    }

    /// Moves the tab in front one place to the right or to the left. The first
    /// place follows the last.
    pub(crate) fn shift_tab(&mut self, right: bool) {
        let group = self.groups.focused();
        if let (id, Some(front), Some(beside)) =
            (group.id(), group.active(), self.groups.tab_beside(right))
        {
            self.move_tab(id, front, id, Some(beside));
        }
    }

    /// Pins the tab of `id` in `group` or lets it go. The pinned tabs are the
    /// first ones, and stay open when several are closed together.
    pub fn pin_tab(&mut self, group: GroupId, id: DocumentId, pinned: bool) {
        self.keep_document(id);
        self.groups.pin_tab(group, id, pinned);
    }

    /// Whether [`Self::close_tab`] closes the tab without a question.
    pub(crate) fn can_close_tab(&self, group: GroupId, id: DocumentId) -> bool {
        self.groups.shown_elsewhere(group, id)
            || self.is_held(id)
            || (self.document_index(id)).is_some_and(|index| self.document_can_close(index).is_ok())
    }

    /// Moves the tab of `id` from the only group into a new one in the direction
    /// of `axis`, which gets the focus. The only tab stays where it is, and so
    /// does everything while there are two groups.
    pub(crate) fn split_tab(&mut self, axis: SplitAxis, id: DocumentId) {
        let [only] = self.groups.groups() else {
            return;
        };
        let from = only.id();
        if only.tabs().len() > 1 && only.tabs().contains(&id) {
            self.split_document(axis, id);
            self.groups.remove_tab(from, id);
        }
    }

    /// Moves the tab of `id` from the group `from` to the group `to`, into the
    /// place of the tab `at` or after the last one. It comes to the front there
    /// and gets the focus. A group left without tabs closes. Records
    /// `document.tab-moved`.
    pub(crate) fn move_tab(
        &mut self,
        from: GroupId,
        id: DocumentId,
        to: GroupId,
        at: Option<DocumentId>,
    ) {
        let before = self.active_document_index();
        let name = self.group_name(to);
        if self.groups.move_tab(from, id, to, at) {
            self.trace.record("document.tab-moved", name);
            self.document_activations += 1;
            self.record_activation(before);
        }
    }

    /// Gives the keyboard and the commands to `group`. Its front tab becomes
    /// the active document. Records `group.focused` when the focus moves.
    pub(crate) fn focus_group(&mut self, group: GroupId) {
        let before = self.active_document_index();
        if self.move_focus(group) {
            self.document_activations += 1;
            self.record_activation(before);
        }
    }

    fn move_focus(&mut self, group: GroupId) -> bool {
        let moved = self.groups.focus(group);
        if moved {
            self.trace.record("group.focused", self.group_name(group));
        }
        moved
    }

    /// `first` or `second`, by the place of `group` in the document area.
    fn group_name(&self, group: GroupId) -> &'static str {
        match self.groups.groups().first() {
            Some(first) if first.id() == group => "first",
            _ => "second",
        }
    }

    /// Shows `id` in the group other than the focused one, which is created
    /// in the direction of `axis` if there is one group, and gives that group
    /// the focus. Records `group.split`.
    pub(crate) fn split_document(&mut self, axis: SplitAxis, id: DocumentId) {
        if self.document_index(id).is_none() {
            return;
        }
        let before = self.active_document_index();
        self.groups.split_with(axis, id);
        self.trace.record("group.split", axis.as_str());
        self.document_activations += 1;
        self.record_activation(before);
    }

    /// Closes `group`, moving its tabs to the other group. Records
    /// `group.closed`. Returns whether a group closed.
    pub(crate) fn close_group(&mut self, group: GroupId) -> bool {
        let before = self.active_document_index();
        let name = self.group_name(group);
        if !self.groups.close_group(group) {
            return false;
        }
        self.trace.record("group.closed", name);
        self.record_activation(before);
        true
    }

    /// Sets the first group's share of the document area, within the least
    /// share of either group. Records `group.resized` when it changes.
    pub(crate) fn set_split_share(&mut self, share: f32) {
        if self.groups.set_share(share) {
            self.record_split_share();
        }
    }

    /// Makes the focused group larger or smaller by one step. Records
    /// `group.resized` when the share changes. Returns whether it changed.
    pub(crate) fn resize_focused_group(&mut self, grow: bool) -> bool {
        let changed = self.groups.resize_focused(grow);
        if changed {
            self.record_split_share();
        }
        changed
    }

    fn record_split_share(&mut self) {
        if let Some((_, share)) = self.groups.split() {
            self.trace
                .record("group.resized", format!("{:.0}%", share * 100.));
        }
    }

    /// Closes the tab of `id` in `group`. A document that is also shown in the
    /// other group or as a part of another document stays open there without a
    /// question; otherwise this closes the document as
    /// [`Self::close_document`] does. Returns whether the tab closed.
    pub(crate) fn close_tab(&mut self, group: GroupId, id: DocumentId) -> bool {
        if self.groups.shown_elsewhere(group, id) || self.is_held(id) {
            let before = self.active_document_index();
            let name = self.group_name(group);
            self.groups.remove_tab(group, id);
            if self.has_no_tab(id)
                && let Some(index) = self.document_index(id)
            {
                self.closed.add(&self.documents[index]);
            }
            self.trace.record("document.view-closed", name);
            self.record_activation(before);
            return true;
        }
        match self.document_index(id) {
            Some(index) => self.close_document(index),
            None => false,
        }
    }

    /// Closes the document at `index`, activating a neighbour.
    pub(crate) fn close_document(&mut self, index: usize) -> bool {
        if index >= self.documents.len() {
            return false;
        }
        if let Err(reason) = self.document_can_close(index) {
            self.request_close(index, &reason, AfterClosing::Nothing);
            self.set_status(format!("{}: {reason}", self.documents[index].title));
            return false;
        }
        self.remove_document(index);
        true
    }

    /// Closes documents together and then runs `then` with their tabs, which
    /// [`Self::reopen_tabs`] brings back. If some have unsaved edits, the user is asked
    /// once about all of them, with the question that `question` makes for these. Nothing
    /// closes if they cancel or a save fails. A document that is also a part of another
    /// one, such as a review, stays open there. Fails while one of them is busy.
    pub(crate) fn close_together(
        &mut self,
        documents: Vec<DocumentId>,
        question: impl FnOnce(&[&Document]) -> Question,
        owner: Option<ModuleId>,
        then: ClosedAction,
    ) -> Result<(), CommandError> {
        let goes_on = |id: &DocumentId| {
            (self.held.iter())
                .any(|(host, held)| held.documents.contains(id) && !documents.contains(host))
        };
        let (going_on, ending) = documents.iter().partition::<Vec<_>, _>(|id| goes_on(id));
        let mut unsaved = Vec::new();
        for index in self.positions(&ending) {
            match self.document_can_close(index) {
                Ok(()) => {}
                Err(crate::CloseError::Unsaved { revision }) => unsaved.push((index, revision)),
                Err(reason) => {
                    let title = &self.documents[index].title;
                    return Err(CommandError::failed(format!("{title}: {reason}")));
                }
            }
        }
        let closing = Closing {
            ending,
            going_on,
            then: AfterClosing::Action(owner, then),
        };
        if unsaved.is_empty() {
            self.close_now(closing);
            return Ok(());
        }
        self.check_question().map_err(CommandError::failed)?;
        let asked: Vec<_> = (unsaved.iter())
            .map(|(index, _)| &self.documents[*index])
            .collect();
        let question = question(&asked);
        let unsaved = (unsaved.into_iter())
            .map(|(index, revision)| (self.documents[index].id, revision))
            .collect();
        self.ask(None, question, Consent::Close { closing, unsaved });
        Ok(())
    }

    /// The positions of those of `documents` that are open.
    fn positions(&self, documents: &[DocumentId]) -> Vec<usize> {
        (documents.iter())
            .filter_map(|id| self.document_index(*id))
            .collect()
    }

    /// Closes documents whose edits are saved or given up, and goes on with what follows.
    fn close_now(&mut self, closing: Closing) {
        let Closing {
            ending,
            going_on,
            then,
        } = closing;
        let tabs = self.saved_tabs(|id| ending.contains(&id) || going_on.contains(&id));
        // A part goes before the document that shows it, which would give it a tab.
        let (hosts, parts): (Vec<_>, Vec<_>) =
            (ending.into_iter()).partition(|id| self.held.contains_key(id));
        for id in parts.into_iter().chain(hosts) {
            if let Some(index) = self.document_index(id) {
                self.remove_document(index);
            }
        }
        for id in going_on {
            self.groups.remove_document(id);
        }
        match then {
            AfterClosing::Nothing => {}
            AfterClosing::Quit => self.go_on_quitting(),
            AfterClosing::Action(owner, action) => {
                let action = Box::new(move |cx: &mut CommandContext<'_>| action(tabs, cx));
                self.requests
                    .push_back(ShellRequest::ConfirmedAction(owner, action));
            }
        }
    }

    /// The tabs of the documents that `is_wanted` names, as far as they can be opened again.
    pub(crate) fn saved_tabs(&self, is_wanted: impl Fn(DocumentId) -> bool) -> SavedTabs {
        let mut positions = BTreeMap::new();
        let mut documents = Vec::new();
        // One without a tab is opened again by the document that shows it.
        let tabs = self.groups.groups().iter().flat_map(|group| group.tabs());
        for document in tabs.filter_map(|id| self.document(*id)) {
            if !is_wanted(document.id)
                || !document.provider.reopen_with_session()
                || positions.contains_key(&document.id)
            {
                continue;
            }
            positions.insert(document.id, documents.len());
            documents.push(PersistedDocument {
                kind: document.kind.to_string(),
                resource: document.resource.clone(),
                opened_paths: document.saved_open_paths(),
                state: document.provider.persisted_state(),
            });
        }
        (self.groups).save(documents, |id| positions.get(&id).copied(), is_wanted)
    }

    /// Opens tabs again once the current handler returns: beside those that are open, in
    /// their groups and with the same ones in front. A document that cannot be opened any
    /// more is left out and named in Output.
    pub fn reopen_tabs(&mut self, tabs: SavedTabs) {
        self.requests.push_back(ShellRequest::ReopenTabs(tabs));
    }

    /// Gives the documents of saved tabs their tabs. `opened` has the document of each
    /// saved one.
    pub(crate) fn show_saved_tabs(&mut self, saved: &SavedTabs, opened: &[Option<DocumentId>]) {
        let before = self.active_document_index();
        self.groups.reopen(saved, opened);
        self.document_activations += 1;
        self.record_activation(before);
    }

    /// Brings the document at `index` to the front. A tab that is new takes
    /// the place of the last one that was opened like this.
    pub(crate) fn show_preview(&mut self, index: usize) {
        let id = self.documents[index].id;
        let shows = |shell: &Self, id| -> Vec<_> {
            (shell.groups.groups().iter())
                .filter(|group| group.tabs().contains(&id))
                .map(|group| group.id())
                .collect()
        };
        let is_new = shows(self, id).is_empty();
        self.activate_document(index);
        if !is_new {
            return;
        }
        if let Some(old) = self.preview.replace(id)
            // The user arranged a tab that is in both groups.
            && let [group] = shows(self, old)[..]
            && let Some(index) = self.document_index(old)
            && self.document_can_close(index).is_ok()
        {
            self.close_tab(group, old);
            self.closed.gave_way();
        }
    }

    /// Lets the tab of `document` stay when others are looked at.
    pub fn keep_document(&mut self, document: DocumentId) {
        self.preview.take_if(|preview| *preview == document);
    }

    /// Whether the tab of `document` gives way to the next preview.
    pub fn is_preview(&self, document: DocumentId) -> bool {
        self.preview == Some(document)
    }

    /// Keeps the tab of a preview that was edited.
    pub(crate) fn keep_edited_preview(&mut self) {
        if let Some(document) = self.preview.and_then(|id| self.document(id))
            && document.provider.can_close().is_err()
        {
            self.preview = None;
        }
    }

    /// Closes the documents of the file at `path`, or of all files in it if
    /// it was a folder, except those with unsaved edits. For files that were
    /// deleted.
    pub fn close_files(&mut self, path: &Path) {
        let gone: Vec<_> = (self.documents.iter())
            .filter(|document| (document.backing_file()).is_some_and(|file| file.starts_with(path)))
            .map(|document| document.id)
            .collect();
        for id in gone {
            if let Some(index) = self.document_index(id)
                && self.document_can_close(index).is_ok()
            {
                self.remove_document(index);
            }
        }
    }

    /// Removes an approved document and selects its neighbour. The documents
    /// that only it showed close too, except those with unsaved edits, which
    /// get a tab.
    pub(crate) fn remove_document(&mut self, index: usize) {
        let document = self.documents.remove(index);
        if !self.has_no_tab(document.id) {
            self.closed.add(&document);
        }
        self.keep_document(document.id);
        let parts = self.held.remove(&document.id).unwrap_or_default().documents;
        for held in self.held.values_mut() {
            held.documents.remove(&document.id);
            held.focused = held.focused.filter(|id| *id != document.id);
        }
        if let Some(session) = document.provider.session() {
            session.clear_gutter();
        }
        self.cursors.remove(&document.id);
        self.groups.remove_document(document.id);
        self.trace.record(
            "document.closed",
            format!("{}:{}", document.kind, document.resource),
        );
        for part in parts {
            let Some(index) = self.document_index(part) else {
                continue;
            };
            if self.is_held(part) || !self.has_no_tab(part) {
                continue;
            }
            if self.document_can_close(index).is_ok() {
                self.remove_document(index);
            } else if self.groups.focused().active().is_none() {
                self.activate_document(index);
            } else {
                self.groups.add(part);
            }
        }
    }

    /// Delivers `event` to a document once the running handler has returned, as
    /// if it came from the document's view. The module of the document handles
    /// it with its own services, also when another module sends it.
    pub fn send_to_document(&mut self, document: DocumentId, event: ViewEvent) {
        self.requests
            .push_back(ShellRequest::DocumentEvent { document, event });
    }

    /// Delivers a document event after consent to discard its current edits.
    /// Clean documents need no question. Busy or closed documents reject the request.
    pub fn discard_then(&mut self, document: DocumentId, event: ViewEvent) -> Result<(), String> {
        let index = self.document_index(document).ok_or("Document is closed")?;
        match self.document_can_close(index) {
            Ok(()) => self
                .requests
                .push_back(ShellRequest::DocumentEvent { document, event }),
            Err(reason @ crate::CloseError::Unsaved { .. }) => {
                self.request_discard(index, &reason, |revision| Consent::Discard {
                    event,
                    revision,
                });
            }
            Err(reason) => return Err(reason.to_string()),
        }
        Ok(())
    }

    /// Delivers a document event only if the user agrees to `question`.
    /// Rejects a closed document, and a second question while one awaits its
    /// answer. The receiver must check again whatever the question was about.
    pub fn confirm_then(
        &mut self,
        document: DocumentId,
        question: Question,
        event: ViewEvent,
    ) -> Result<(), String> {
        self.document(document).ok_or("Document is closed")?;
        self.check_question()?;
        self.ask(Some(document), question, Consent::Event(event));
        Ok(())
    }

    /// Runs an action only if the user agrees to a question independent of any tab.
    pub(crate) fn confirm_action(
        &mut self,
        owner: Option<ModuleId>,
        question: Question,
        action: impl FnOnce(&mut CommandContext<'_>) -> Result<(), CommandError> + 'static,
    ) -> Result<(), String> {
        self.check_question()?;
        self.ask(None, question, Consent::Action(owner, Box::new(action)));
        Ok(())
    }

    fn check_question(&self) -> Result<(), String> {
        if self.consent.as_ref().is_some_and(|(asked, _)| {
            asked
                .document
                .is_none_or(|document| self.document(document).is_some())
        }) {
            return Err("Answer the open question first".into());
        }
        Ok(())
    }

    /// Asks about the edits of the document at `index` before it closes.
    fn request_close(&mut self, index: usize, reason: &crate::CloseError, then: AfterClosing) {
        let document = self.documents[index].id;
        self.request_discard(index, reason, |revision| Consent::Close {
            closing: Closing {
                ending: vec![document],
                going_on: Vec::new(),
                then,
            },
            unsaved: vec![(document, revision)],
        });
    }

    /// Queues a question only for edits; busy providers cannot authorize discard.
    /// It replaces an unanswered question, because the user has since asked for
    /// something else.
    fn request_discard(
        &mut self,
        index: usize,
        reason: &crate::CloseError,
        consent: impl FnOnce(u64) -> Consent,
    ) {
        if let crate::CloseError::Unsaved { revision } = reason {
            let document = &self.documents[index];
            let consent = consent(*revision);
            let closes = matches!(consent, Consent::Close { .. });
            let question = if closes && document.provider.session().is_some() {
                Question {
                    kind: "discard",
                    title: format!("Save changes to {}?", document.title),
                    detail: "Without saving, your changes are lost.".into(),
                    agree: "Don't Save",
                    enter: Answer::Save,
                }
            } else {
                Question {
                    kind: "discard",
                    title: format!("Discard changes to {}?", document.title),
                    detail: "Your unsaved changes will be lost.".into(),
                    agree: "Discard",
                    enter: Answer::Cancel,
                }
            };
            self.ask(Some(document.id), question, consent);
        }
    }

    /// Queues a newly numbered question and keeps what agreeing would authorize.
    fn ask(&mut self, document: Option<DocumentId>, question: Question, consent: Consent) {
        self.next_request_sequence = self
            .next_request_sequence
            .checked_add(1)
            .expect("question sequence exhausted");
        let confirmation = Confirmation {
            sequence: self.next_request_sequence,
            document,
            question,
        };
        self.confirmation = Some(confirmation.clone());
        self.consent = Some((confirmation, consent));
    }

    /// Takes the pending question for presentation by the front end.
    pub fn take_confirmation(&mut self) -> Option<Confirmation> {
        self.confirmation.take()
    }

    /// Saves the documents that `confirmation` is about, and closes them once that
    /// is done.
    pub(crate) fn save_and_close(&mut self, confirmation: &Confirmation) {
        if self.consent.as_ref().map(|(asked, _)| asked) != Some(confirmation) {
            return;
        }
        let (_, consent) = self.consent.take().expect("matching confirmation");
        let Consent::Close { closing, unsaved } = consent else {
            return;
        };
        self.closing = Some(closing);
        for (document, _) in unsaved {
            let event = crate::document_session::SourceEvent::SaveDocument {
                document,
                through: Vec::new(),
            };
            self.send_to_document(document, event.into());
        }
    }

    /// Closes the documents that waited for their edits to be saved. They stay open
    /// if some were not, or if one was edited again. Returns whether they closed.
    pub(crate) fn finish_closing(&mut self) -> bool {
        let Some(closing) = &self.closing else {
            return false;
        };
        let states: Vec<_> = (self.positions(&closing.ending).into_iter())
            .map(|index| self.document_can_close(index))
            .collect();
        if (states.iter()).any(|state| matches!(state, Err(crate::CloseError::Blocked(_)))) {
            return false;
        }
        let closing = (self.closing.take()).filter(|_| states.iter().all(Result::is_ok));
        let closes = closing.is_some();
        if let Some(closing) = closing {
            self.close_now(closing);
        }
        closes
    }

    /// Applies an explicit response. Newer edits or an in-flight save invalidate
    /// consent to discard.
    pub(crate) fn answer_confirmation(&mut self, confirmation: &Confirmation, agreed: bool) {
        if self.consent.as_ref().map(|(asked, _)| asked) != Some(confirmation) {
            return;
        }
        let (_, consent) = self.consent.take().expect("matching confirmation");
        if !agreed {
            let action = match confirmation.question.enter {
                Answer::Save => "Closing",
                _ => confirmation.question.agree,
            };
            self.set_status(format!("{action} cancelled"));
            return;
        }
        let (event, revision) = match consent {
            Consent::Action(owner, action) => {
                self.requests
                    .push_back(ShellRequest::ConfirmedAction(owner, action));
                return;
            }
            Consent::Close { closing, unsaved } => {
                return self.discard_and_close(closing, &unsaved);
            }
            Consent::Discard { event, revision } => (event, Some(revision)),
            Consent::Event(event) => (event, None),
        };
        let Some(document) = confirmation.document else {
            return;
        };
        let Some(index) = self.document_index(document) else {
            return;
        };
        if let Some(revision) = revision
            && self.document_can_close(index) != Err(crate::CloseError::Unsaved { revision })
        {
            self.set_status(CHANGED_MEANWHILE);
            return;
        }
        let kind = match revision {
            Some(_) => "document.discard-approved",
            None => "document.confirmed",
        };
        (self.trace).record(kind, self.documents[index].resource.clone());
        self.send_to_document(document, event);
    }

    /// Closes documents whose edits the user gives up: those of the revisions in
    /// `unsaved` and no others.
    fn discard_and_close(&mut self, closing: Closing, unsaved: &[(DocumentId, u64)]) {
        let is_agreed = |index: &usize| {
            let id = self.documents[*index].id;
            let agreed = unsaved.iter().find(|(document, _)| *document == id);
            let expected = agreed.map_or(Ok(()), |(_, revision)| {
                Err(crate::CloseError::Unsaved {
                    revision: *revision,
                })
            });
            self.document_can_close(*index) == expected
        };
        if !self.positions(&closing.ending).iter().all(is_agreed) {
            self.set_status(CHANGED_MEANWHILE);
            return;
        }
        for (document, _) in unsaved {
            if let Some(index) = self.document_index(*document) {
                self.trace
                    .record("document.discarded", self.documents[index].resource.clone());
            }
        }
        self.close_now(closing);
    }

    pub(crate) fn find_document(&self, kind: &DocumentKind, resource: &str) -> Option<usize> {
        self.documents.iter().position(|document| {
            &document.kind == kind
                && (document.resource == resource
                    || self
                        .resource_changes
                        .get(&document.id)
                        .is_some_and(|change| change.resource == resource))
        })
    }

    /// Restores candidate aliases without opening them as document resources.
    pub(crate) fn restore_open_paths(&mut self, index: usize, paths: &[String], key: &str) {
        let document = &mut self.documents[index];
        for path in paths
            .iter()
            .take(Document::MAX_OPEN_PATHS)
            .map(PathBuf::from)
        {
            if document.accepts_open_path(&path, key) {
                document.opened_paths.insert(path);
            }
        }
    }

    pub(crate) fn remember_open_path(&mut self, index: usize, path: Option<PathBuf>, key: &str) {
        let Some(path) = path.filter(|path| self.documents[index].accepts_open_path(path, key))
        else {
            return;
        };
        // A live open resolved this path. It no longer belongs to a different tab.
        for (other, document) in self.documents.iter_mut().enumerate() {
            if other != index {
                document.opened_paths.remove(&path);
            }
        }
        self.documents[index].opened_paths.insert(path);
    }

    /// Notes which file a document turned out to show: its path without links, and the
    /// path that led there over a link. A document that is known by the path of its file
    /// is known by this path from now on.
    ///
    /// Returns the document that shows the file already, if there is one. This one has
    /// been closed then, and the other has taken its place.
    pub fn file_found(
        &mut self,
        id: DocumentId,
        path: &Path,
        alias: Option<&Path>,
    ) -> Option<DocumentId> {
        let index = self.document_index(id)?;
        let document = &self.documents[index];
        let is_key = document.backing_file.as_deref() == Some(Path::new(&document.resource));
        let Some(key) = path.to_str().filter(|_| is_key) else {
            self.documents[index].backing_file = Some(path.to_owned());
            return None;
        };
        let alias = alias.map(Path::to_owned);
        if document.resource != key {
            if let Some(other) = self.find_document(&document.kind, key) {
                self.remember_open_path(other, alias, key);
                let other = self.documents[other].id;
                self.give_way(id, other);
                return Some(other);
            }
            let sequence = self.next_resource_sequence();
            let document = &mut self.documents[index];
            key.clone_into(&mut document.resource);
            document.resource_sequence = sequence;
            document.title = file_title(path);
            document.backing_file = Some(path.to_owned());
            document.opened_paths.clear();
            self.trace.record("document.retargeted", key);
        }
        self.remember_open_path(index, alias, key);
        None
    }

    /// Closes a document, and brings another to the front if this one was there.
    fn give_way(&mut self, id: DocumentId, other: DocumentId) {
        let is_in_front = self.groups.focused().active() == Some(id);
        if let Some(index) = self.document_index(id) {
            let (kind, resource) = {
                let document = &self.documents[index];
                (document.kind.clone(), document.resource.clone())
            };
            self.remove_document(index);
            self.closed.forget(&kind, &resource);
        }
        if is_in_front {
            self.activate_open_document(other);
        }
    }

    /// The identity of the next document.
    pub(crate) fn new_document_id(&mut self) -> DocumentId {
        self.next_document_id += 1;
        DocumentId(self.next_document_id)
    }

    /// Adds `document` without showing it anywhere, records `document.opened`,
    /// and returns its index.
    pub(crate) fn push_document(&mut self, mut document: Document) -> usize {
        document.resource_sequence = self.next_resource_sequence();
        self.trace.record(
            "document.opened",
            format!("{}:{}", document.kind, document.resource),
        );
        self.documents.push(document);
        self.documents.len() - 1
    }

    /// Lets another provider supply the document at `index`, which had nothing to show.
    pub(crate) fn replace_provider(&mut self, index: usize, provider: Rc<dyn ViewProvider>) {
        let document = &mut self.documents[index];
        document.provider = provider;
        let name = format!("{}:{}", document.kind, document.resource);
        self.trace.record("document.reopened", name);
    }

    /// Opens (or activates, if already open) a document once the current
    /// handler returns.
    pub fn open_document(&mut self, kind: DocumentKind, resource: impl Into<String>) {
        self.requests.push_back(ShellRequest::OpenDocument {
            kind,
            resource: resource.into(),
            event: None,
            is_exact: false,
            showing: Showing::Tab,
        });
    }

    /// Opens a document to look at it. Its tab gives way to the next document
    /// opened like this, unless an edit or [`Self::keep_document`] keeps it.
    pub fn preview_document(&mut self, kind: DocumentKind, resource: impl Into<String>) {
        self.requests.push_back(ShellRequest::OpenDocument {
            kind,
            resource: resource.into(),
            event: None,
            is_exact: false,
            showing: Showing::Preview,
        });
    }

    /// Opens or activates a document, then delivers its initial navigation event.
    pub fn open_document_with_event(
        &mut self,
        kind: DocumentKind,
        resource: impl Into<String>,
        event: ViewEvent,
    ) {
        self.requests.push_back(ShellRequest::OpenDocument {
            kind,
            resource: resource.into(),
            event: Some(event),
            is_exact: false,
            showing: Showing::Tab,
        });
    }

    /// Delivers `event`, a jump to a place, to the document of the file
    /// `path`. When the document in front shows the file as a part of itself,
    /// the user stays there. Otherwise the file comes to the front in a tab.
    pub fn go_to_document(
        &mut self,
        kind: DocumentKind,
        path: impl Into<String>,
        event: ViewEvent,
    ) {
        self.requests.push_back(ShellRequest::OpenDocument {
            kind,
            resource: path.into(),
            event: Some(event),
            is_exact: false,
            showing: Showing::InPlace,
        });
    }

    /// Delivers `event`, a jump to a place, like [`Self::go_to_document`], but
    /// only for a look: a tab opened for it gives way to the next one, as with
    /// [`Self::preview_document`].
    pub fn look_at_document(
        &mut self,
        kind: DocumentKind,
        path: impl Into<String>,
        event: ViewEvent,
    ) {
        self.requests.push_back(ShellRequest::OpenDocument {
            kind,
            resource: path.into(),
            event: Some(event),
            is_exact: false,
            showing: Showing::Look,
        });
    }

    /// Opens the file at a path that the caller has checked. The document shows an error
    /// instead of another file when a link has taken the place of the file since then.
    pub fn open_document_at_checked_path(
        &mut self,
        kind: DocumentKind,
        path: &Path,
        event: ViewEvent,
    ) -> Result<(), CommandError> {
        let resource = path
            .to_str()
            .ok_or_else(|| CommandError::failed("This file path is not UTF-8"))?
            .to_owned();
        self.requests.push_back(ShellRequest::OpenDocument {
            kind,
            resource,
            event: Some(event),
            is_exact: true,
            showing: Showing::Tab,
        });
        Ok(())
    }

    /// Brings a docked view to the front, opens a dialog view, or shows a source of the
    /// Output pane, once the current handler returns.
    pub fn show_view(&mut self, view: ViewId) {
        self.requests.push_back(ShellRequest::ShowView(view, None));
    }

    /// Shows `view`, which tells why something that the user started has failed. A pane in
    /// which the user may be typing stays: then a source of Output is only chosen behind
    /// it. Any other pane gives way, and the keyboard goes from it to the one shown.
    pub fn show_failure(&mut self, view: &ViewId) {
        let pane = self.pane_of(view);
        let dock = self.dock_of(&pane);
        let front = dock.and_then(|dock| self.active_view(dock)).cloned();
        let keyboard = self.keyboard.filter(|(place, _)| Some(*place) == dock);
        if let Some((dock, takes_text)) = keyboard {
            if takes_text {
                // In Output it is a search in the source there, which stays too.
                if front.as_ref() != Some(&pane) {
                    self.choose_output(view);
                }
                return;
            }
            let before = front.map(|front| self.view_in_pane(&front));
            if self.replaced_pane.is_none() {
                self.replaced_pane = before.map(|before| (dock, before));
            }
        }
        self.choose_output(view);
        self.show_view(view.clone());
    }

    /// The pane that a failure brought to the front in the place of the one with the
    /// keyboard, which it gets now. Called by the front end.
    pub fn take_pane_to_enter(&mut self) -> Option<ViewId> {
        let (dock, before) = self.replaced_pane.take()?;
        let front = self.active_view(dock)?;
        (self.view_in_pane(front) != before).then(|| front.clone())
    }

    /// Opens a view with temporary context. Ordinary activation or hiding the dock clears it.
    pub fn show_view_with_context(&mut self, view: ViewId, context: NativeValue) {
        self.requests
            .push_back(ShellRequest::ShowView(view, Some(context)));
    }

    /// Returns the context supplied when this currently displayed view was opened.
    pub fn view_context<T: 'static>(&self, view: &str) -> Option<&T> {
        let is_source =
            (self.active_view(ViewLocation::Output)).is_some_and(|source| source.as_str() == view);
        // The Output pane has the context of the source in it.
        let view = if is_source { VIEW_OUTPUT } else { view };
        let (location, _) =
            (self.active_views.iter()).find(|(_, active)| active.as_str() == view)?;
        self.view_contexts.get(location)?.get()
    }

    pub(crate) fn set_view_context(
        &mut self,
        location: ViewLocation,
        context: Option<NativeValue>,
    ) {
        if let Some(context) = context {
            self.view_contexts.insert(location, context);
        } else {
            self.view_contexts.remove(&location);
        }
    }

    /// Runs another command once the current handler returns.
    pub fn run_command(&mut self, command: CommandId, args: Option<Value>) {
        self.requests
            .push_back(ShellRequest::RunCommand { command, args });
    }

    /// The view in front at `location`. At [`ViewLocation::Output`] it is the chosen source
    /// of the Output pane, also while that is not shown.
    pub fn active_view(&self, location: ViewLocation) -> Option<&ViewId> {
        self.active_views.get(&location)
    }

    /// Whether `view` is in front in a dock that is shown, is the open dialog, or is the
    /// source that the Output pane shows.
    pub fn is_view_shown(&self, view: &str) -> bool {
        self.active_views.iter().any(|(&location, active)| {
            active.as_str() == view
                && match location {
                    ViewLocation::Dialog => true,
                    ViewLocation::Output => self.is_view_shown(VIEW_OUTPUT),
                    _ => self.layout.is_visible(location),
                }
        })
    }

    /// Takes the views modules registered as sources of the Output pane, in display
    /// order. The first one is chosen.
    pub(crate) fn set_output_sources(&mut self, sources: Vec<ViewSpec>) {
        if let Some(first) = sources.first() {
            self.set_active_view(ViewLocation::Output, first.id.clone());
        }
        self.output_sources = sources;
    }

    /// What the Output pane can show, in display order.
    pub(crate) fn output_sources(&self) -> &[ViewSpec] {
        &self.output_sources
    }

    /// Has the Output pane show `source` from now on, without bringing the pane to the
    /// front. A view that is not a source changes nothing.
    pub(crate) fn choose_output(&mut self, source: &ViewId) {
        if self.is_output_source(source) {
            self.set_active_view(ViewLocation::Output, source.clone());
        }
    }

    fn is_output_source(&self, view: &ViewId) -> bool {
        self.output_sources.iter().any(|source| source.id == *view)
    }

    /// The pane with `view`: the Output pane for one of its sources, else the view itself.
    pub fn pane_of(&self, view: &ViewId) -> ViewId {
        if self.is_output_source(view) {
            ViewId::literal(VIEW_OUTPUT)
        } else {
            view.clone()
        }
    }

    /// The view whose content the pane `view` has: the chosen source for the Output pane,
    /// else the view itself.
    pub fn view_in_pane(&self, view: &ViewId) -> ViewId {
        let source = (view.as_str() == VIEW_OUTPUT)
            .then(|| self.active_view(ViewLocation::Output))
            .flatten();
        source.unwrap_or(view).clone()
    }

    /// Brings `view` to the front at `location`. Records `view.activated`
    /// only when the front view changes. The caller checks that `view` is
    /// docked at `location`.
    pub(crate) fn set_active_view(&mut self, location: ViewLocation, view: ViewId) {
        self.open_view_tab(&view);
        if self.active_views.get(&location) != Some(&view) {
            self.trace.record("view.activated", view.as_str());
            self.active_views.insert(location, view);
            let dock = match location {
                ViewLocation::Output => self.dock_of(&ViewId::literal(VIEW_OUTPUT)),
                dock => Some(dock),
            };
            dock.and_then(|dock| self.view_contexts.remove(&dock));
        }
    }

    /// Takes the views modules registered for docks, in display order.
    pub(crate) fn dock_views(&mut self, views: Vec<ViewSpec>) {
        self.dockable_views = views;
        self.settle_active_views();
    }

    /// The views with a tab in the dock at `location`, in display order.
    pub fn docked_views(&self, location: ViewLocation) -> Vec<&ViewSpec> {
        let mut views = self.views_of(location);
        views.retain(|view| self.layout.has_tab(view));
        views
    }

    /// The views that belong in the dock at `location`, in display order, with
    /// or without a tab there.
    fn views_of(&self, location: ViewLocation) -> Vec<&ViewSpec> {
        let mut views: Vec<_> = (self.dockable_views.iter())
            .filter(|view| self.layout.place_of(view) == location)
            .collect();
        self.layout.arrange(location, &mut views);
        views
    }

    /// Whether `view` has a tab in its dock.
    pub fn has_view_tab(&self, view: &ViewId) -> bool {
        (self.dockable_view(view)).is_some_and(|view| self.layout.has_tab(view))
    }

    /// Gives `view` a tab in its dock without bringing it to the front.
    pub fn open_view_tab(&mut self, view: &ViewId) {
        self.set_view_tab(view, true);
    }

    /// Takes the tab of `view` out of its dock, and brings the next one to the
    /// front if it was there. The last tab stays, and its dock is hidden.
    pub fn close_view_tab(&mut self, view: &ViewId) {
        let Some(location) = self.dock_of(view) else {
            return;
        };
        if !self.has_view_tab(view) {
            return;
        }
        match self.neighbor(location, view) {
            None => self.set_dock_visible(location, false),
            Some(next) => {
                if self.active_view(location) == Some(view) {
                    self.set_active_view(location, next);
                }
                self.set_view_tab(view, false);
            }
        }
    }

    /// The view that comes to the front when `view` leaves the dock at
    /// `location`: the next tab, or else the one before.
    fn neighbor(&self, location: ViewLocation, view: &ViewId) -> Option<ViewId> {
        let views = self.docked_views(location);
        let position = views.iter().position(|spec| &spec.id == view)?;
        (views.get(position + 1))
            .or_else(|| views.get(position.checked_sub(1)?))
            .map(|spec| spec.id.clone())
    }

    /// Puts `view` into the dock at `to`, in the place of the tab `at` or after
    /// the last one, and brings it to the front there. A view that is not
    /// docked stays as it is.
    pub(crate) fn move_view(&mut self, view: &ViewId, to: ViewLocation, at: Option<&ViewId>) {
        let Some(spec) = (self.dockable_view(view)).filter(|_| to != ViewLocation::Dialog) else {
            return;
        };
        let from = self.layout.place_of(spec);
        let mut order: Vec<ViewId> = (self.views_of(to).into_iter())
            .map(|view| view.id.clone())
            .collect();
        let place = at.and_then(|at| order.iter().position(|id| id == at));
        order.retain(|id| id != view);
        order.insert(place.unwrap_or(order.len()).min(order.len()), view.clone());

        let mut layout = self.layout.clone();
        layout.put(spec, to, order);
        layout.set_tab(spec, true);
        layout.set_visible(to, true);
        let was_in_front = self.active_view(from) == Some(view);
        let context = (was_in_front.then(|| self.view_contexts.remove(&from))).flatten();
        if was_in_front
            && from != to
            && let Some(next) = self.neighbor(from, view)
        {
            self.set_active_view(from, next);
        }
        self.set_layout(layout);
        self.set_active_view(to, view.clone());
        self.set_view_context(to, context);
        self.use_dock(to);
    }

    fn set_view_tab(&mut self, view: &ViewId, open: bool) {
        let Some(spec) = self.dockable_view(view) else {
            return;
        };
        let mut layout = self.layout.clone();
        layout.set_tab(spec, open);
        self.set_layout(layout);
    }

    pub(crate) fn dockable_view(&self, view: &ViewId) -> Option<&ViewSpec> {
        self.dockable_views.iter().find(|spec| &spec.id == view)
    }

    /// Where `view` is docked; `None` for a view that is not docked.
    pub fn dock_of(&self, view: &ViewId) -> Option<ViewLocation> {
        Some(self.layout.place_of(self.dockable_view(view)?))
    }

    /// The views of all docks, in the order they were registered with.
    pub(crate) fn panels(&self) -> impl Iterator<Item = &ViewSpec> {
        self.dockable_views.iter()
    }

    /// Tells that the user works in the dock at `location`.
    pub fn use_dock(&mut self, location: ViewLocation) {
        self.dock_in_use = Some(location);
    }

    /// The view that commands without the name of a panel act on: the front one
    /// of the dock that was used last, or else of the first dock from the right.
    pub(crate) fn current_panel(&self) -> Option<&ViewSpec> {
        let docks = ViewLocation::DOCKS.into_iter().rev();
        let view = (self.dock_in_use.into_iter().chain(docks))
            .filter(|location| self.layout.is_visible(*location))
            .find_map(|location| self.active_view(location))?;
        self.dockable_view(view)
    }

    /// Whether `view` can be seen, or brought to the front with a click, in the
    /// right dock.
    pub(crate) fn is_on_right(&self, view: &ViewSpec) -> bool {
        self.layout.right.visible
            && self.layout.has_tab(view)
            && self.layout.place_of(view) == ViewLocation::Right
    }

    /// Brings `view`, one of [`Self::panels`], to the front of the right dock.
    pub(crate) fn show_on_right(&mut self, view: &ViewId) {
        if self.dock_of(view) == Some(ViewLocation::Right) {
            self.set_active_view(ViewLocation::Right, view.clone());
            self.set_dock_visible(ViewLocation::Right, true);
        } else {
            self.move_view(view, ViewLocation::Right, None);
        }
    }

    /// Takes `view` out of the right dock. It returns to its place in the dock
    /// it was registered for; one that has no other dock loses its tab.
    pub(crate) fn take_from_right(&mut self, view: &ViewId) {
        let Some(spec) = self.dockable_view(view) else {
            return;
        };
        let mut layout = self.layout.clone();
        if spec.location == ViewLocation::Right {
            layout.set_tab(spec, false);
        }
        layout.send_home(spec);
        self.set_layout(layout);
    }

    /// Gives every dock a front view that is docked there: the one it has, or
    /// else its first tab. A dock without views has none.
    fn settle_active_views(&mut self) {
        for location in ViewLocation::DOCKS {
            let views = self.docked_views(location);
            let active = self.active_views.get(&location);
            if views.iter().any(|view| Some(&view.id) == active) {
                continue;
            }
            match views.first().map(|view| view.id.clone()) {
                Some(first) => self.set_active_view(location, first),
                None => {
                    self.active_views.remove(&location);
                    self.view_contexts.remove(&location);
                }
            }
        }
    }

    /// Size and visibility of the docks.
    pub fn layout(&self) -> &DockLayout {
        &self.layout
    }

    /// How large the window is, or was at the end of the last session. `None`
    /// before the front end has ever told.
    pub fn window_size(&self) -> Option<WindowSize> {
        self.window_size
    }

    /// Takes how large the window is, which is saved for the next start.
    pub fn set_window_size(&mut self, size: WindowSize) {
        self.window_size = Some(size);
    }

    /// Replaces the layout. Records `layout.changed` when it differs. A dock
    /// whose front view is docked elsewhere now shows its first tab.
    pub(crate) fn set_layout(&mut self, layout: DockLayout) {
        if self.layout == layout {
            return;
        }
        for location in ViewLocation::DOCKS {
            if self.layout.is_visible(location) != layout.is_visible(location) {
                self.view_contexts.remove(&location);
            }
        }
        self.trace.record("layout.changed", layout.to_string());
        let moved = !self.layout.has_same_tabs(&layout);
        self.layout = layout;
        if moved {
            self.settle_active_views();
        }
    }

    /// Puts `arrangement` on screen, with one editor group that holds the tabs
    /// of both.
    pub(crate) fn reset_layout(&mut self, arrangement: Arrangement) {
        if let Some(second) = self.groups.groups().get(1).map(|group| group.id()) {
            self.close_group(second);
        }
        self.arrange(arrangement);
    }

    /// Shows or hides the dock at `location`. Records `layout.changed` when
    /// that changes it. A dock without views is not shown either way.
    pub fn set_dock_visible(&mut self, location: ViewLocation, visible: bool) {
        let mut layout = self.layout.clone();
        layout.set_visible(location, visible);
        self.set_layout(layout);
    }

    /// Sets the size of the dock at `location`, within its limits. Records
    /// `layout.changed` when that changes it.
    pub(crate) fn set_dock_size(&mut self, location: ViewLocation, size: f32) {
        let mut layout = self.layout.clone();
        layout.set_size(location, size);
        self.set_layout(layout);
    }

    /// Closes the dialog that shows a view, if one is open.
    pub fn close_dialog(&mut self) {
        self.view_contexts.remove(&ViewLocation::Dialog);
        if let Some(view) = self.active_views.remove(&ViewLocation::Dialog) {
            self.trace.record("view.closed", view.as_str());
        }
    }

    /// Asks the front end to quit after the current action, once the user has decided about
    /// each unsaved text.
    pub fn request_quit(&mut self) {
        self.restart_requested = false;
        self.go_on_quitting();
    }

    /// Does the same, and has the front end begin again at once with the same words. The
    /// next window restores the unsaved texts that the recovery files have, so nobody is
    /// asked about those.
    pub fn request_restart(&mut self) {
        self.restart_requested = true;
        self.go_on_quitting();
    }

    /// Asks about the next document that would lose something, or else quits.
    fn go_on_quitting(&mut self) {
        for index in 0..self.documents.len() {
            if let Err(reason) = self.document_can_end(index) {
                self.request_close(index, &reason, AfterClosing::Quit);
                self.set_status(format!("{}: {reason}", self.documents[index].title));
                return;
            }
        }
        self.quit_requested = true;
    }

    /// Whether the front end is to begin again after its end.
    pub fn restart_requested(&self) -> bool {
        self.quit_requested && self.restart_requested
    }

    /// Fails when the end of the window would lose something of a document.
    fn document_can_end(&self, index: usize) -> Result<(), crate::CloseError> {
        if self.restart_requested && self.protected.contains(&self.documents[index].id) {
            return Ok(());
        }
        self.document_can_close(index)
    }

    /// The first document that would lose something when the window ends, with its title
    /// and the reason.
    pub fn close_blocker(&self) -> Option<String> {
        self.documents
            .iter()
            .enumerate()
            .find_map(|(index, document)| {
                self.document_can_end(index)
                    .err()
                    .map(|reason| format!("{}: {reason}", document.title))
            })
    }

    /// Whether quitting was requested.
    pub fn quit_requested(&self) -> bool {
        self.quit_requested
    }

    /// Asks the front end to move keyboard focus to `target`.
    pub fn request_focus(&mut self, target: FocusTarget) {
        self.focus_request = Some(target);
    }

    /// Returns and clears the pending focus request. Called by the front end.
    pub fn take_focus_request(&mut self) -> Option<FocusTarget> {
        self.focus_request.take()
    }

    /// Asks the front end to give the keyboard to a text field of the form in
    /// `view`, with its text selected. Unlike other requests, this one does not
    /// wait until a dialog closes, because the form may be in it.
    pub fn request_field(&mut self, view: impl Into<ViewTarget>, field: impl Into<String>) {
        self.field_request = Some((view.into(), field.into()));
    }

    /// Returns and clears the request for a field. Called by the front end.
    pub fn take_field_request(&mut self) -> Option<(ViewTarget, String)> {
        self.field_request.take()
    }

    /// Asks the front end to carry out `command` on the active source's
    /// selection, as the user's own edit. A later request replaces one
    /// the front end has not yet taken.
    pub fn request_line_command(&mut self, command: LineCommand) {
        self.line_command = Some(command);
    }

    /// Returns and clears the pending line command. Called by the front end.
    pub fn take_line_command(&mut self) -> Option<LineCommand> {
        self.line_command.take()
    }

    /// Asks the front end to carry out `command` in the review in front. A
    /// later request replaces one the front end has not yet taken.
    pub fn request_review_command(&mut self, command: ReviewCommand) {
        self.review_command = Some(command);
    }

    /// Returns and clears the pending review command. Called by the front end.
    pub fn take_review_command(&mut self) -> Option<ReviewCommand> {
        self.review_command.take()
    }

    /// The list currently attached to a source editor, including pending replies.
    pub fn source_choices(&self) -> Option<&SourceChoices> {
        self.source_choices.as_ref()
    }

    /// Removes the current list so its owner can update it without copying rows.
    pub fn take_source_choices(&mut self) -> Option<SourceChoices> {
        self.source_choices.take()
    }

    /// Replaces or closes the transient list at the source caret.
    pub fn set_source_choices(&mut self, choices: Option<SourceChoices>) {
        self.source_choices = choices;
    }

    /// Records where the editor of `document` has its cursor, for commands
    /// that act on or remember it. Called by the front end.
    pub fn set_cursor(&mut self, document: DocumentId, cursor: TextPoint) {
        self.cursors.insert(document, cursor);
    }

    /// Where the editor of `document` has its cursor, as the front end last
    /// reported. `None` for a document it never reported.
    pub fn cursor(&self, document: DocumentId) -> Option<TextPoint> {
        self.cursors.get(&document).copied()
    }

    /// What modules count in the file at `path`.
    pub fn file_counts(&self, path: &Path) -> impl Iterator<Item = &FileCount> {
        (self.file_counts.values()).filter_map(move |files| files.get(path))
    }

    /// Records whether the lines of text in a view, such as the output of a
    /// program, have the keyboard. Called by the front end.
    pub fn set_text_focused(&mut self, focused: bool) {
        self.text_focused = focused;
    }

    /// Records which dock has the keyboard, if any, and whether what has it there may take
    /// text, such as a field or a terminal. Called by the front end.
    pub fn set_keyboard(&mut self, dock: Option<ViewLocation>, takes_text: bool) {
        self.keyboard = dock.map(|dock| (dock, takes_text));
    }

    /// Whether the lines of text in a view have the keyboard, as the front end
    /// last reported. Commands on text, such as Find and Copy, are meant for
    /// them then, and not for the active document.
    pub fn is_text_focused(&self) -> bool {
        self.text_focused
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{TextModel, ViewContent};

    #[test]
    fn a_view_context_expires_when_the_dock_changes_views_or_is_hidden() {
        let mut shell = Shell::default();
        let dock = ViewLocation::Bottom;
        let view = ViewId::literal("test.result");
        shell.set_active_view(dock, view.clone());
        shell.set_view_context(dock, Some(NativeValue::new(42_u64)));
        shell.set_dock_size(dock, 240.);
        assert_eq!(shell.view_context::<u64>(view.as_str()), Some(&42));

        shell.set_active_view(dock, ViewId::literal("test.other"));
        shell.set_active_view(dock, view.clone());
        assert_eq!(shell.view_context::<u64>(view.as_str()), None);

        shell.set_view_context(dock, Some(NativeValue::new(43_u64)));
        shell.set_dock_visible(dock, false);
        shell.set_dock_visible(dock, true);
        assert_eq!(shell.view_context::<u64>(view.as_str()), None);
    }

    #[test]
    fn a_view_keeps_its_context_in_the_right_dock() {
        let mut shell = Shell::default();
        let view = ViewId::literal("test.result");
        shell.dock_views(vec![ViewSpec {
            id: view.clone(),
            title: "Result".into(),
            location: ViewLocation::Bottom,
            on_demand: false,
            order: 0,
            owner: ModuleId::literal("test"),
        }]);
        shell.set_view_context(ViewLocation::Bottom, Some(NativeValue::new(42_u64)));
        // Choosing it again changes nothing.
        for _ in 0..2 {
            shell.show_on_right(&view);
            assert_eq!(shell.dock_of(&view), Some(ViewLocation::Right));
            assert_eq!(shell.view_context::<u64>(view.as_str()), Some(&42));
        }
    }

    struct Blank;
    impl ViewProvider for Blank {
        fn content(&self, _shell: &Shell) -> ViewContent {
            ViewContent::Text(TextModel::default())
        }
    }

    fn shell_with(resources: &[&str]) -> Shell {
        let mut shell = Shell::default();
        for resource in resources {
            let id = shell.new_document_id();
            let index = shell.push_document(Document {
                id,
                resource_sequence: 0,
                kind: DocumentKind::literal("test.doc"),
                resource: (*resource).to_owned(),
                title: (*resource).to_owned(),
                provider: Rc::new(Blank),
                owner: ModuleId::literal("test"),
                backing_file: None,
                opened_paths: BTreeSet::new(),
            });
            let id = shell.documents[index].id;
            shell.groups.add(id);
        }
        shell
    }

    fn active(shell: &Shell) -> Option<&str> {
        shell
            .active_document()
            .map(|document| document.resource.as_str())
    }

    #[test]
    fn cursors_are_reported_per_document_and_forgotten_when_it_closes() {
        let mut shell = shell_with(&["a", "b"]);
        let (a, b) = (shell.documents[0].id, shell.documents[1].id);
        assert_eq!(shell.cursor(a), None);
        shell.set_cursor(a, TextPoint::new(3, 2));
        assert_eq!(shell.cursor(a), Some(TextPoint::new(3, 2)));
        assert_eq!(shell.cursor(b), None);
        assert!(shell.close_document(0));
        assert_eq!(shell.cursor(a), None);
    }

    #[test]
    fn file_reservations_compare_backing_paths_across_document_kinds() {
        let mut shell = shell_with(&["/original.rs", "log-id"]);
        let (source, log) = (shell.documents[0].id, shell.documents[1].id);
        shell.documents[0].backing_file = Some("/original.rs".into());
        shell.documents[1].kind = DocumentKind::literal("test.log");
        shell.documents[1].backing_file = Some("/open.log".into());

        assert!(shell.file_in_use(source, Path::new("/open.log"), None));
        assert!(
            shell
                .reserve_resource(source, "/open.log".into(), "Log".into(), None)
                .is_err()
        );
        let change = shell
            .reserve_resource(source, "/copy.rs".into(), "Copy".into(), None)
            .unwrap();
        assert!(shell.file_reserved(Path::new("/copy.rs"), None));
        assert!(shell.file_in_use(log, Path::new("/copy.rs"), None));
        assert!(shell.file_in_use(log, Path::new("/original.rs"), None));

        shell.finish_resource_change(change, true);
        assert!(!shell.file_reserved(Path::new("/copy.rs"), None));
        assert!(shell.file_in_use(log, Path::new("/copy.rs"), None));
        assert!(!shell.file_in_use(log, Path::new("/original.rs"), None));
    }

    #[test]
    fn file_reservations_protect_open_and_pending_aliases() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("Target.rs");
        let alias = directory.path().join("sibling.rs");
        let alternate_case = directory.path().join("target.rs");
        std::fs::write(&target, "target").unwrap();
        std::fs::hard_link(&target, &alias).unwrap();
        let mut shell = shell_with(&["/original.rs", "log-id"]);
        let (source, log) = (shell.documents[0].id, shell.documents[1].id);
        shell.documents[0].backing_file = Some("/original.rs".into());
        shell.documents[1].kind = DocumentKind::literal("test.log");
        shell.documents[1].backing_file = Some(target.clone());
        struct OpenFile(FileIdentity);
        impl ViewProvider for OpenFile {
            fn content(&self, shell: &Shell) -> ViewContent {
                Blank.content(shell)
            }

            fn file_identity(&self) -> Option<FileIdentity> {
                Some(self.0)
            }
        }

        let place = crate::here();
        let identity_of = |path: &Path| crate::document_file::file_identity(place.files(), path);
        let target_identity = identity_of(&target).unwrap();
        shell.documents[1].provider = Rc::new(OpenFile(target_identity));
        let aliases: Vec<_> = [&alias, &alternate_case]
            .into_iter()
            .filter_map(|path| identity_of(path).map(|identity| (path, identity)))
            .collect();
        assert_eq!(aliases.first(), Some(&(&alias, target_identity)));
        // The paths are unavailable before any shell checks run.
        directory.close().unwrap();
        for &(path, identity) in &aliases {
            assert!(shell.file_in_use(source, path, Some(identity)));
            assert!(
                shell
                    .reserve_resource(
                        source,
                        path.display().to_string(),
                        "Target".into(),
                        Some(identity)
                    )
                    .is_err()
            );
        }

        assert!(shell.close_document(1));
        let change = shell
            .reserve_resource(
                source,
                target.display().to_string(),
                "Target".into(),
                Some(target_identity),
            )
            .unwrap();
        for (path, identity) in aliases {
            assert!(shell.file_reserved(path, Some(identity)));
            assert!(shell.file_in_use(log, path, Some(identity)));
        }
        shell.finish_resource_change(change, false);
        assert!(!shell.file_reserved(&alias, Some(target_identity)));
    }

    #[test]
    fn resource_reservations_keep_identity_and_exclude_competing_opens_and_saves() {
        let mut shell = shell_with(&["a", "b"]);
        let a = shell.documents[0].id;
        let b = shell.documents[1].id;
        assert!(
            shell
                .reserve_resource(a, "b".into(), "B".into(), None)
                .is_err()
        );
        let change = shell
            .reserve_resource(a, "new".into(), "New".into(), None)
            .unwrap();
        assert_eq!(
            shell.find_document(&DocumentKind::literal("test.doc"), "new"),
            Some(0)
        );
        assert!(
            shell
                .reserve_resource(b, "new".into(), "New".into(), None)
                .is_err()
        );
        assert!(
            shell
                .reserve_resource(a, "another".into(), "Another".into(), None)
                .is_err()
        );
        assert!(!shell.close_document(0));
        shell.request_quit();
        assert!(!shell.quit_requested());
        shell.finish_resource_change(change.clone(), false);
        assert_eq!(shell.document(a).unwrap().resource, "a");
        let retry = shell
            .reserve_resource(a, "new".into(), "New".into(), None)
            .unwrap();
        shell.finish_resource_change(change, true);
        assert_eq!(shell.document(a).unwrap().resource, "a");
        shell.finish_resource_change(retry, true);
        assert_eq!(shell.document(a).unwrap().resource, "new");
        assert_eq!(shell.document(a).unwrap().title, "New");
        assert_eq!(
            shell.find_document(&DocumentKind::literal("test.doc"), "a"),
            None
        );
        assert!(shell.close_document(0));
        assert!(
            shell
                .reserve_resource(a, "other".into(), "Other".into(), None)
                .is_err()
        );
    }

    struct Guard(RefCell<Result<(), crate::CloseError>>);
    impl ViewProvider for Guard {
        fn content(&self, _: &Shell) -> ViewContent {
            ViewContent::Text(TextModel::default())
        }
        fn can_close(&self) -> Result<(), crate::CloseError> {
            self.0.borrow().clone()
        }
    }

    #[test]
    fn discard_events_keep_identity_and_cannot_replay_or_replace_newer_consent() {
        let mut shell = shell_with(&["a", "b"]);
        let id = shell.documents[0].id;
        let guard = Rc::new(Guard(RefCell::new(Err(crate::CloseError::Unsaved {
            revision: 1,
        }))));
        shell.documents[0].provider = guard.clone();
        shell
            .discard_then(id, ViewEvent::Reveal(TextPoint::new(3, 1)))
            .unwrap();
        let cancelled = shell.take_confirmation().unwrap();
        shell.answer_confirmation(&cancelled, false);
        shell.answer_confirmation(&cancelled, true);
        assert!(shell.requests.is_empty());
        shell
            .discard_then(id, ViewEvent::Reveal(TextPoint::new(4, 1)))
            .unwrap();
        let stale = shell.take_confirmation().unwrap();
        *guard.0.borrow_mut() = Err(crate::CloseError::Unsaved { revision: 2 });
        shell.answer_confirmation(&stale, true);
        assert!(shell.requests.is_empty());
        shell
            .discard_then(id, ViewEvent::Reveal(TextPoint::new(5, 1)))
            .unwrap();
        let current = shell.take_confirmation().unwrap();
        shell.answer_confirmation(&stale, true);
        shell.activate_document(1);
        shell.answer_confirmation(&current, true);
        assert!(
            matches!(shell.requests.pop_front(), Some(ShellRequest::DocumentEvent { document, event: ViewEvent::Reveal(TextPoint { line: 5, column: 1 }) }) if document == id)
        );
        assert_eq!(shell.documents.len(), 2);
        shell.answer_confirmation(&current, true);
        assert!(shell.requests.is_empty());
        *guard.0.borrow_mut() = Err(crate::CloseError::Blocked("Working".into()));
        assert!(
            shell
                .discard_then(id, ViewEvent::Reveal(TextPoint::new(6, 1)))
                .is_err()
        );
        *guard.0.borrow_mut() = Ok(());
        shell
            .discard_then(id, ViewEvent::Reveal(TextPoint::new(7, 1)))
            .unwrap();
        assert!(
            matches!(shell.requests.pop_front(), Some(ShellRequest::DocumentEvent { document, event: ViewEvent::Reveal(TextPoint { line: 7, column: 1 }) }) if document == id)
        );
        shell.close_document(0);
        assert!(
            shell
                .discard_then(id, ViewEvent::Reveal(TextPoint::new(8, 1)))
                .is_err()
        );
    }

    #[test]
    fn discard_requires_the_same_document_revision_and_never_bypasses_busy_work() {
        use crate::CloseError;
        let mut shell = shell_with(&["a", "b"]);
        let guard = Rc::new(Guard(RefCell::new(Err(CloseError::Unsaved {
            revision: 1,
        }))));
        shell.documents[0].provider = guard.clone();
        assert!(!shell.close_document(0));
        let request = shell.take_confirmation().unwrap();
        shell.answer_confirmation(&request, false);
        assert_eq!(shell.documents.len(), 2);
        shell.answer_confirmation(&request, true);
        assert_eq!(
            shell.documents.len(),
            2,
            "cancelled consent cannot be replayed"
        );
        for changed in [
            Err(CloseError::Unsaved { revision: 2 }),
            Err(CloseError::Blocked("Saving".into())),
            Ok(()),
        ] {
            *guard.0.borrow_mut() = Err(CloseError::Unsaved { revision: 1 });
            assert!(!shell.close_document(0));
            let fresh = shell.take_confirmation().unwrap();
            shell.answer_confirmation(&request, true);
            assert_eq!(
                shell.documents.len(),
                2,
                "an older question cannot answer a newer one"
            );
            *guard.0.borrow_mut() = changed;
            shell.answer_confirmation(&fresh, true);
            assert_eq!(shell.documents.len(), 2);
        }
        *guard.0.borrow_mut() = Err(CloseError::Blocked("Saving".into()));
        assert!(!shell.close_document(0));
        assert!(shell.take_confirmation().is_none());
        *guard.0.borrow_mut() = Err(CloseError::Unsaved { revision: 3 });
        assert!(!shell.close_document(0));
        let request = shell.take_confirmation().unwrap();
        shell.activate_document(1);
        shell.answer_confirmation(&request, true);
        assert_eq!(active(&shell), Some("b"));
        shell.answer_confirmation(&request, true);
        assert_eq!(shell.documents.len(), 1);
    }

    #[test]
    fn a_module_question_authorizes_its_event_once_and_only_when_agreed() {
        let mut shell = shell_with(&["a", "b"]);
        let (first, second) = (shell.documents[0].id, shell.documents[1].id);
        let question = Question {
            kind: "overwrite",
            title: "Replace x?".into(),
            detail: "x exists".into(),
            agree: "Replace",
            enter: Answer::Cancel,
        };
        let ask = |shell: &mut Shell, document| {
            shell.confirm_then(
                document,
                question.clone(),
                ViewEvent::Reveal(Default::default()),
            )
        };

        ask(&mut shell, first).unwrap();
        assert!(
            ask(&mut shell, second)
                .unwrap_err()
                .contains("open question")
        );
        let asked = shell.take_confirmation().unwrap();
        assert_eq!(asked.document(), Some(first));
        assert_eq!(asked.question(), &question);
        assert!(shell.take_confirmation().is_none());
        shell.answer_confirmation(&asked, false);
        assert_eq!(shell.status(), "Replace cancelled");
        assert!(shell.requests.is_empty());
        shell.answer_confirmation(&asked, true);
        assert!(
            shell.requests.is_empty(),
            "a refused question stays refused"
        );

        ask(&mut shell, first).unwrap();
        let asked = shell.take_confirmation().unwrap();
        shell.answer_confirmation(&asked, true);
        shell.answer_confirmation(&asked, true);
        assert_eq!(shell.requests.len(), 1);
        assert!(matches!(
            shell.requests[0],
            ShellRequest::DocumentEvent { document, .. } if document == first
        ));

        // A question about a document that closed neither runs nor blocks the next.
        ask(&mut shell, first).unwrap();
        let abandoned = shell.take_confirmation().unwrap();
        shell.close_document(0);
        ask(&mut shell, second).unwrap();
        shell.answer_confirmation(&abandoned, true);
        assert_eq!(shell.requests.len(), 1);
        assert!(ask(&mut shell, first).unwrap_err().contains("closed"));
    }

    #[test]
    fn quitting_confirms_each_dirty_document_and_can_stop_without_discarding_the_rest() {
        let mut shell = shell_with(&["a", "b"]);
        for document in &mut shell.documents {
            document.provider = Rc::new(Guard(RefCell::new(Err(crate::CloseError::Unsaved {
                revision: 0,
            }))));
        }
        shell.request_quit();
        assert!(!shell.quit_requested());
        let first = shell.take_confirmation().unwrap();
        shell.answer_confirmation(&first, true);
        assert_eq!(shell.documents.len(), 1);
        assert!(!shell.quit_requested());
        let second = shell.take_confirmation().unwrap();
        shell.answer_confirmation(&second, false);
        assert_eq!(shell.documents.len(), 1);
        shell.request_quit();
        let second = shell.take_confirmation().unwrap();
        shell.answer_confirmation(&second, true);
        assert!(shell.quit_requested());
        assert!(shell.documents.is_empty());
    }

    #[test]
    fn beginning_again_asks_only_about_texts_that_are_not_protected() {
        let mut shell = shell_with(&["protected", "too large"]);
        for document in &mut shell.documents {
            let unsaved = crate::CloseError::Unsaved { revision: 0 };
            document.provider = Rc::new(Guard(RefCell::new(Err(unsaved))));
        }
        let [protected, too_large] = [0, 1].map(|index| shell.documents[index].id);
        shell.protected.insert(protected);
        let mut ask = |begin: fn(&mut Shell), agrees| {
            begin(&mut shell);
            assert!(!shell.quit_requested());
            let question = shell.take_confirmation().unwrap();
            shell.answer_confirmation(&question, agrees);
            question.document()
        };
        assert_eq!(ask(Shell::request_restart, false), Some(too_large));
        assert_eq!(ask(Shell::request_quit, false), Some(protected));
        assert_eq!(ask(Shell::request_restart, true), Some(too_large));
        assert!(shell.restart_requested() && shell.close_blocker().is_none());
        assert_eq!(shell.documents.len(), 1);
    }

    #[test]
    fn a_document_closes_after_its_save_and_quitting_goes_on() {
        let mut shell = shell_with(&["a", "b"]);
        let unsaved = Err(crate::CloseError::Unsaved { revision: 0 });
        let guards: Vec<_> = (shell.documents.iter_mut())
            .map(|document| {
                let guard = Rc::new(Guard(RefCell::new(unsaved.clone())));
                document.provider = guard.clone();
                guard
            })
            .collect();
        shell.request_quit();
        let first = shell.take_confirmation().unwrap();
        shell.save_and_close(&first);
        assert!(matches!(
            shell.requests.back(),
            Some(ShellRequest::DocumentEvent { document, .. })
                if Some(*document) == first.document()
        ));
        *guards[0].0.borrow_mut() = Err(crate::CloseError::Blocked("saving".into()));
        shell.finish_closing();
        assert_eq!(shell.documents.len(), 2);
        *guards[0].0.borrow_mut() = Ok(());
        shell.finish_closing();
        assert_eq!(shell.documents.len(), 1);

        // The save of the other one fails, so it stays and nothing quits.
        let second = shell.take_confirmation().unwrap();
        shell.save_and_close(&second);
        shell.finish_closing();
        *guards[1].0.borrow_mut() = Ok(());
        shell.finish_closing();
        assert_eq!(shell.documents.len(), 1);
        assert!(!shell.quit_requested());
    }

    #[test]
    fn quitting_ends_with_one_answer_for_a_file_that_a_review_shows() {
        for saves in [false, true] {
            let mut shell = shell_with(&["review", "file"]);
            let [review, file] = [0, 1].map(|index| shell.documents[index].id);
            let unsaved = Err(crate::CloseError::Unsaved { revision: 0 });
            let guard = Rc::new(Guard(RefCell::new(unsaved)));
            shell.documents[1].provider = guard.clone();
            shell.hold(review, file);
            shell.request_quit();
            let question = shell.take_confirmation().unwrap();
            if saves {
                shell.save_and_close(&question);
                *guard.0.borrow_mut() = Err(crate::CloseError::Blocked("saving".into()));
                shell.finish_closing();
                assert!(!shell.quit_requested());
                *guard.0.borrow_mut() = Ok(());
                shell.finish_closing();
            } else {
                shell.answer_confirmation(&question, true);
            }
            assert!(shell.quit_requested());
        }
    }

    #[test]
    fn documents_that_close_together_take_their_parts_along() {
        let mut shell = shell_with(&["review", "file", "other"]);
        let [review, file, other] = [0, 1, 2].map(|index| shell.documents[index].id);
        let unsaved = Err(crate::CloseError::Unsaved { revision: 0 });
        shell.documents[1].provider = Rc::new(Guard(RefCell::new(unsaved)));
        shell.hold(review, file);
        let close = |shell: &mut Shell, documents: &[DocumentId]| {
            let question = |asked: &[&Document]| Question {
                kind: "close",
                title: asked.iter().map(|it| it.title.as_str()).collect(),
                detail: String::new(),
                agree: "Don't Save",
                enter: Answer::Save,
            };
            let then = Box::new(|_, _: &mut CommandContext<'_>| Ok(()));
            shell
                .close_together(documents.to_vec(), question, None, then)
                .unwrap();
            shell.take_confirmation()
        };
        // It goes on in the review, so there is nothing to ask.
        assert_eq!(close(&mut shell, &[file]), None);
        assert!(shell.document(file).is_some() && shell.has_no_tab(file));

        let question = close(&mut shell, &[review, file]).unwrap();
        assert_eq!(question.question().title, "file");
        shell.answer_confirmation(&question, false);
        assert_eq!(shell.documents.len(), 3);
        let question = close(&mut shell, &[review, file]).unwrap();
        shell.answer_confirmation(&question, true);
        let left: Vec<_> = shell.documents.iter().map(|it| it.id).collect();
        assert_eq!(left, [other]);
        assert_eq!(shell.groups.focused().tabs(), [other]);
    }

    #[test]
    fn closing_keeps_the_same_document_active_or_moves_to_a_neighbour() {
        let mut shell = shell_with(&["a", "b", "c"]);
        shell.activate_document(1);

        shell.close_document(0);
        assert_eq!(active(&shell), Some("b"), "closing before the active one");

        shell.close_document(1);
        assert_eq!(active(&shell), Some("b"), "closing after the active one");

        shell.close_document(0);
        assert_eq!(active(&shell), None, "closing the last document");
        shell.close_document(0);
        assert!(shell.documents().is_empty());
    }

    #[test]
    fn closing_the_active_last_tab_activates_the_previous_one() {
        let mut shell = shell_with(&["a", "b", "c"]);
        shell.activate_document(2);
        shell.close_document(2);
        assert_eq!(active(&shell), Some("b"));
    }

    #[test]
    fn trace_is_bounded_and_keeps_sequence_numbers() {
        let mut trace = Trace::new(3);
        for n in 1..=5 {
            trace.record("test", n.to_string());
        }
        let kept: Vec<(u64, String)> = trace
            .since(0)
            .into_iter()
            .map(|event| (event.seq, event.detail))
            .collect();
        assert_eq!(
            kept,
            [
                (3, "3".to_owned()),
                (4, "4".to_owned()),
                (5, "5".to_owned())
            ]
        );
        assert_eq!(trace.last_seq(), 5);
        assert_eq!(trace.since(4).len(), 1);
    }
}
