//! Log Explorer: a bundled module contributing
//!
//! - the **Sources** tree (left dock), filled through the `logs.sources`
//!   extension point,
//! - the **log document** (centre): a records table with a filter,
//! - the **Record** detail view (bottom dock),
//! - commands to focus, set and clear the filter and to reload a log,
//! - the [`LogWorkspace`] service other modules use to read the active log.
//!
//! Everything here is toolkit-independent; the workbench draws the models.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

pub mod query;
pub mod record;

use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    io::{self, Read as _},
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_host::{
    files::{Files, Open},
    place::Place,
    work::{Lost, Question, Works},
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    DocumentFactory, DocumentId, DocumentKind, FilterModel, FocusTarget, MenuId, Module, ModuleId,
    ModuleManifest, OpenRequest, OpenedDocument, PropertyModel, ServiceAccess, Shell, TableColumn,
    TableModel, TableRow, Tone, TreeModel, TreeNode, ViewContent, ViewEvent, ViewId, ViewLocation,
    ViewProvider,
    core::MENU_VIEW,
    counted,
    document_file::{self, FileIdentity},
    host::{Host, Running},
};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    query::Query,
    record::{Level, LogRecord, parse_log},
};

/// Module id that packages and modules name to depend on the Log Explorer.
pub const MODULE_ID: &str = "retrowork.logs";
/// Document kind of an opened log; its resource is the source id.
pub const DOCUMENT_KIND: &str = "logs.source";
/// Id of the Sources tree in the left dock.
pub const VIEW_SOURCES: &str = "logs.sources";
/// Id of the Record view in the bottom dock.
pub const VIEW_RECORD: &str = "logs.record";
/// Id of the Filters menu, which packages may add saved filters to.
pub const MENU_FILTERS: &str = "filters";
/// Extension point: `{ id, title, group, path }` adds a log file to Sources.
pub const POINT_SOURCES: &str = "logs.sources";

/// Moves keyboard focus to the active log's filter field.
pub const COMMAND_FILTER_FOCUS: &str = "logs.filter.focus";
/// Sets the active log's filter to the `query` argument.
pub const COMMAND_FILTER_SET: &str = "logs.filter.set";
/// Clears the active log's filter.
pub const COMMAND_FILTER_CLEAR: &str = "logs.filter.clear";
/// Reads the active log from disk again, keeping its filter.
pub const COMMAND_RELOAD: &str = "logs.reload";

/// Largest log file opened, in bytes. Files are read into memory whole.
pub const MAX_LOG_BYTES: u64 = 64 * 1024 * 1024;

/// A log file contributed through the `logs.sources` extension point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogSource {
    /// Stable id; also the document resource and what gets persisted.
    pub id: String,
    /// Name shown in the log list.
    pub title: String,
    /// Folder the source is listed under.
    pub group: String,
    /// File to read; at most `MAX_LOG_BYTES` long.
    pub path: PathBuf,
    /// Module that contributed the source.
    pub owner: ModuleId,
}

struct DocumentState {
    records: Rc<Vec<LogRecord>>,
    filter: String,
    query: Query,
    /// Indices into `records` that pass the filter.
    visible: Rc<Vec<usize>>,
    rows: Rc<Vec<TableRow>>,
    /// Index into `visible`.
    selected: Option<usize>,
}

/// One opened log: its records, filter and selection.
pub struct LogDocument {
    id: DocumentId,
    source: LogSource,
    file: Cell<Option<FileIdentity>>,
    reading: RefCell<Option<Running>>,
    /// Whether the records are there, or why the file could not be read. `None` until
    /// the first read has ended.
    loaded: RefCell<Option<Result<(), String>>>,
    state: RefCell<DocumentState>,
}

/// The records of a log that pass its filter.
pub struct FilteredRecords {
    records: Rc<Vec<LogRecord>>,
    visible: Rc<Vec<usize>>,
}

impl FilteredRecords {
    /// The records that pass the filter, in file order.
    pub fn iter(&self) -> impl Iterator<Item = &LogRecord> {
        self.visible.iter().map(|&index| &self.records[index])
    }

    /// Number of records that pass the filter.
    pub fn len(&self) -> usize {
        self.visible.len()
    }

    /// Whether no record passes the filter.
    pub fn is_empty(&self) -> bool {
        self.visible.is_empty()
    }

    /// Number of records in the log before filtering.
    pub fn total(&self) -> usize {
        self.records.len()
    }
}

fn tone(level: Level) -> Tone {
    match level {
        Level::Error => Tone::Error,
        Level::Warn => Tone::Warning,
        Level::Info => Tone::Normal,
        Level::Debug | Level::Trace | Level::Unknown => Tone::Muted,
    }
}

impl LogDocument {
    fn new(id: DocumentId, source: LogSource) -> Self {
        Self {
            id,
            source,
            file: Cell::new(None),
            reading: RefCell::new(None),
            loaded: RefCell::new(None),
            state: RefCell::new(DocumentState {
                records: Rc::default(),
                filter: String::new(),
                query: Query::default(),
                visible: Rc::default(),
                rows: Rc::default(),
                selected: None,
            }),
        }
    }

    /// Reads the file. The records that are there stay until it is done, and also when
    /// it fails.
    fn read(self: &Rc<Self>, host: &Host) {
        let document = Rc::downgrade(self);
        let reading = host.ask(ReadLog(self.source.path.clone()), move |log, cx| {
            if let Some(document) = document.upgrade() {
                document.take(log, cx.shell);
            }
        });
        *self.reading.borrow_mut() = Some(reading);
    }

    /// Takes over what was read, and says how that went.
    fn take(&self, log: Result<Log, String>, shell: &mut Shell) {
        let log =
            log.and_then(
                |log| match shell.file_reservation_reason(&log.path, Some(log.file)) {
                    Some(reason) => Err(reason.to_owned()),
                    None => Ok(log),
                },
            );
        let former = self.loaded.borrow().clone();
        let LogSource { title, path, .. } = &self.source;
        match log {
            Ok(Log {
                path,
                file,
                records,
            }) => {
                // The tab is known by the source, so it never gives way to another.
                shell.file_found(self.id, &path, None);
                self.file.set(Some(file));
                let count = counted(records.len(), "record");
                *self.loaded.borrow_mut() = Some(Ok(()));
                self.set_records(records);
                if former.is_none() {
                    // The new tab says enough in the window.
                    let message = format!("Opened {title} ({count})");
                    shell.output().append(message, Tone::Normal);
                } else {
                    let message = format!("Reloaded {title} ({count})");
                    shell.output().append(&message, Tone::Normal);
                    shell.set_status(message);
                }
            }
            Err(reason) => {
                let message = format!("cannot read {title} ({}): {reason}", path.display());
                if former != Some(Ok(())) {
                    *self.loaded.borrow_mut() = Some(Err(message.clone()));
                }
                shell.report_failure(message);
            }
        }
    }

    /// Where the log came from.
    pub fn source(&self) -> &LogSource {
        &self.source
    }

    /// The filter text as typed.
    pub fn filter(&self) -> String {
        self.state.borrow().filter.clone()
    }

    /// The records that pass the filter now. Cheap: shares the lists.
    pub fn filtered(&self) -> FilteredRecords {
        let state = self.state.borrow();
        FilteredRecords {
            records: Rc::clone(&state.records),
            visible: Rc::clone(&state.visible),
        }
    }

    /// The record selected in the table, if it passes the filter.
    pub fn selected_record(&self) -> Option<LogRecord> {
        let state = self.state.borrow();
        state
            .selected
            .map(|row| state.records[state.visible[row]].clone())
    }

    /// Replaces the filter text. The selection is kept when the selected
    /// record still passes the filter and dropped otherwise.
    pub fn set_filter(&self, filter: &str) {
        {
            let mut state = self.state.borrow_mut();
            if state.filter == filter {
                return;
            }
            state.filter = filter.to_owned();
            state.query = Query::parse(filter);
        }
        self.refilter();
    }

    fn set_records(&self, records: Vec<LogRecord>) {
        {
            let mut state = self.state.borrow_mut();
            state.records = Rc::new(records);
            state.selected = None;
        }
        self.refilter();
    }

    fn refilter(&self) {
        let mut state = self.state.borrow_mut();
        let selected_record = state.selected.map(|row| state.visible[row]);
        let visible: Vec<usize> = state
            .records
            .iter()
            .enumerate()
            .filter(|(_, record)| state.query.matches(record))
            .map(|(index, _)| index)
            .collect();
        let rows = visible
            .iter()
            .map(|&index| {
                let record = &state.records[index];
                TableRow {
                    kind: None,
                    cells: vec![
                        record.line.to_string(),
                        record.timestamp.clone(),
                        record.level.to_string(),
                        record.component.clone(),
                        record.message.clone(),
                    ],
                    tone: tone(record.level),
                }
            })
            .collect();
        state.selected =
            selected_record.and_then(|record| visible.iter().position(|&index| index == record));
        state.visible = Rc::new(visible);
        state.rows = Rc::new(rows);
    }

    fn select_row(&self, row: usize) -> bool {
        let mut state = self.state.borrow_mut();
        let valid = row < state.visible.len();
        if valid {
            state.selected = Some(row);
        }
        valid
    }

    fn summary(&self) -> String {
        match &*self.loaded.borrow() {
            Some(Ok(())) => {}
            Some(Err(reason)) => return reason.clone(),
            None => return "Loading…".to_owned(),
        }
        let state = self.state.borrow();
        match state.query.problem() {
            Some(problem) => format!("Filter problem: {problem}"),
            None if state.query.is_empty() => counted(state.records.len(), "record"),
            None => format!("{} of {} records", state.visible.len(), state.records.len()),
        }
    }
}

#[derive(Default)]
struct WorkspaceState {
    sources: Vec<LogSource>,
    collapsed_groups: BTreeSet<String>,
    selected_node: Option<String>,
    documents: Vec<Rc<LogDocument>>,
}

/// Service: the registered log sources and the logs opened from them.
#[derive(Default)]
pub struct LogWorkspace {
    state: RefCell<WorkspaceState>,
}

impl LogWorkspace {
    /// All registered sources, in registration order.
    pub fn sources(&self) -> Vec<LogSource> {
        self.state.borrow().sources.clone()
    }

    /// The opened log for source `id`, if it was opened in this session.
    pub fn document(&self, id: &str) -> Option<Rc<LogDocument>> {
        self.state
            .borrow()
            .documents
            .iter()
            .find(|document| document.source.id == id)
            .cloned()
    }

    /// The log shown in the active centre tab, if that tab is a log.
    pub fn active_document(&self, shell: &Shell) -> Option<Rc<LogDocument>> {
        shell
            .active_document()
            .filter(|document| document.kind.as_str() == DOCUMENT_KIND)
            .and_then(|document| self.document(&document.resource))
    }

    /// The log shown in the active centre tab, or an error that says to open
    /// one, for commands that work on it.
    pub fn require_active(&self, shell: &Shell) -> Result<Rc<LogDocument>, CommandError> {
        self.active_document(shell)
            .ok_or_else(|| CommandError::failed("no log is open; select one in Sources first"))
    }

    /// The availability rule of a command that works on the active log: it is
    /// refused, with the reason of [`Self::require_active`], while the active
    /// tab is not a log.
    pub fn needs_active_log(
        self: &Rc<Self>,
    ) -> impl Fn(&Shell, &ServiceAccess<'_>, Option<&Value>) -> Result<(), String> + 'static {
        let workspace = Rc::clone(self);
        move |shell, _, _| {
            workspace
                .require_active(shell)
                .map(drop)
                .map_err(|error| error.to_string())
        }
    }

    fn source(&self, id: &str) -> Option<LogSource> {
        self.state
            .borrow()
            .sources
            .iter()
            .find(|source| source.id == id)
            .cloned()
    }
}

/// Reads a log and finds its records.
#[derive(Debug, Serialize, Deserialize)]
struct ReadLog(PathBuf);

/// What was read of a log.
#[derive(Debug, Serialize, Deserialize)]
struct Log {
    /// The path of the file without links.
    path: PathBuf,
    file: FileIdentity,
    records: Vec<LogRecord>,
}

impl Question for ReadLog {
    const NAME: &'static str = "read a log";
    type Answer = Result<Log, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        read_log(place.files(), &self.0).map_err(|error| match error.kind() {
            io::ErrorKind::FileTooLarge => {
                format!("file is larger than the limit of {MAX_LOG_BYTES} bytes")
            }
            _ => error.to_string(),
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Reads the file that `path` leads to now.
fn read_log(files: &Files, path: &Path) -> io::Result<Log> {
    let path = document_file::identity(files, path);
    let file = files.open_with(&path, Open::read().without_following())?;
    let identity = file.metadata()?.identity;
    let mut bytes = Vec::new();
    file.take(MAX_LOG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_LOG_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    // Logs are not always valid UTF-8; show what can be shown.
    let records = parse_log(&String::from_utf8_lossy(&bytes));
    Ok(Log {
        path,
        file: identity,
        records,
    })
}

const GROUP_PREFIX: &str = "group:";
const SOURCE_PREFIX: &str = "source:";

struct SourcesView(Rc<LogWorkspace>);

impl ViewProvider for SourcesView {
    fn content(&self, _shell: &Shell) -> ViewContent {
        let state = self.0.state.borrow();
        let mut groups: Vec<&str> = state
            .sources
            .iter()
            .map(|source| source.group.as_str())
            .collect();
        groups.sort_unstable();
        groups.dedup();
        let roots = groups
            .into_iter()
            .map(|group| {
                TreeNode::folder(
                    format!("{GROUP_PREFIX}{group}"),
                    group.to_owned(),
                    !state.collapsed_groups.contains(group),
                    state
                        .sources
                        .iter()
                        .filter(|source| source.group == group)
                        .map(|source| {
                            TreeNode::leaf(
                                format!("{SOURCE_PREFIX}{}", source.id),
                                source.title.clone(),
                            )
                        })
                        .collect(),
                )
            })
            .collect();
        ViewContent::Tree(TreeModel {
            roots,
            selected: state.selected_node.clone(),
            empty_hint: "No log sources. Install a package that contributes `logs.sources`."
                .to_owned(),
            ..TreeModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::TreeToggle(node) => {
                if let Some(group) = node.strip_prefix(GROUP_PREFIX) {
                    let mut state = self.0.state.borrow_mut();
                    if !state.collapsed_groups.remove(group) {
                        state.collapsed_groups.insert(group.to_owned());
                    }
                }
            }
            // Selecting a source shows it: browsing logs should not need a
            // second gesture. Folders are only selected.
            ViewEvent::TreeSelect(node) | ViewEvent::TreeActivate(node) => {
                if let Some(source) = node.strip_prefix(SOURCE_PREFIX) {
                    cx.shell
                        .open_document(DocumentKind::literal(DOCUMENT_KIND), source);
                }
                self.0.state.borrow_mut().selected_node = Some(node);
            }
            ViewEvent::RowSelect(_)
            | ViewEvent::RowActivate(_)
            | ViewEvent::FilterChanged(_)
            | ViewEvent::Reveal(_)
            | ViewEvent::Jump(_)
            | ViewEvent::Native(_)
            | ViewEvent::InputSubmitted(_)
            | ViewEvent::InputEdited(_)
            | ViewEvent::FieldChanged(..)
            | ViewEvent::InputAction { .. }
            | ViewEvent::TreeCheck(_)
            | ViewEvent::TreeSearch(_)
            | ViewEvent::TreePreview(_)
            | ViewEvent::TreeMove { .. }
            | ViewEvent::OpenLink(_)
            | ViewEvent::OpenPlace(..) => {}
        }
        Ok(())
    }
}

struct LogDocumentView(Rc<LogDocument>);

impl ViewProvider for LogDocumentView {
    fn file_identity(&self) -> Option<FileIdentity> {
        self.0.file.get()
    }

    fn loaded(&self) -> Option<Result<(), String>> {
        self.0.loaded.borrow().clone()
    }

    fn content(&self, _shell: &Shell) -> ViewContent {
        let state = self.0.state.borrow();
        ViewContent::Table(TableModel {
            columns: vec![
                TableColumn::new("Line", Some(56.)),
                TableColumn::new("Time", Some(176.)),
                TableColumn::new("Level", Some(64.)),
                TableColumn::new("Component", Some(150.)),
                TableColumn::new("Message", None),
            ],
            rows: Rc::clone(&state.rows),
            selected: state.selected,
            filter: Some(FilterModel {
                text: state.filter.clone(),
                placeholder: "Filter: text, level:error, component:auth".into(),
            }),
            summary: {
                drop(state);
                self.0.summary()
            },
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::FilterChanged(text) => {
                self.0.set_filter(&text);
                cx.shell.set_status(self.0.summary());
            }
            ViewEvent::RowSelect(row) => {
                if self.0.select_row(row) {
                    cx.shell.show_view(ViewId::literal(VIEW_RECORD));
                }
            }
            ViewEvent::RowActivate(_)
            | ViewEvent::TreeSelect(_)
            | ViewEvent::TreeActivate(_)
            | ViewEvent::TreeToggle(_)
            | ViewEvent::Reveal(_)
            | ViewEvent::Jump(_)
            | ViewEvent::Native(_)
            | ViewEvent::InputSubmitted(_)
            | ViewEvent::InputEdited(_)
            | ViewEvent::FieldChanged(..)
            | ViewEvent::InputAction { .. }
            | ViewEvent::TreeCheck(_)
            | ViewEvent::TreeSearch(_)
            | ViewEvent::TreePreview(_)
            | ViewEvent::TreeMove { .. }
            | ViewEvent::OpenLink(_)
            | ViewEvent::OpenPlace(..) => {}
        }
        Ok(())
    }

    fn persisted_state(&self) -> Option<Value> {
        Some(json!({ "filter": self.0.filter() }))
    }

    fn restore_state(&self, state: &Value) {
        if let Some(filter) = state.get("filter").and_then(Value::as_str) {
            self.0.set_filter(filter);
        }
    }

    fn export(&self, max_rows: usize) -> Option<Value> {
        let filtered = self.0.filtered();
        let rows: Vec<Value> = filtered
            .iter()
            .take(max_rows)
            .map(|record| {
                json!({
                    "line": record.line,
                    "timestamp": record.timestamp,
                    "level": record.level.as_str(),
                    "component": record.component,
                    "message": record.message,
                })
            })
            .collect();
        Some(json!({
            "filter": self.0.filter(),
            "total": filtered.total(),
            "matching": filtered.len(),
            "truncated": filtered.len() > rows.len(),
            "records": rows,
        }))
    }
}

struct RecordView(Rc<LogWorkspace>);

impl ViewProvider for RecordView {
    fn content(&self, shell: &Shell) -> ViewContent {
        let record = self
            .0
            .active_document(shell)
            .and_then(|document| document.selected_record());
        ViewContent::Properties(PropertyModel {
            rows: record
                .map(|record| {
                    vec![
                        ("Line".to_owned(), record.line.to_string()),
                        ("Time".to_owned(), record.timestamp),
                        ("Level".to_owned(), record.level.to_string()),
                        ("Component".to_owned(), record.component),
                        ("Message".to_owned(), record.message),
                    ]
                })
                .unwrap_or_default(),
            empty_hint: "Select a record to see its fields.".to_owned(),
        })
    }
}

struct LogDocumentFactory {
    workspace: Rc<LogWorkspace>,
    host: Host,
}

impl DocumentFactory for LogDocumentFactory {
    fn backing_file(&self, resource: &str) -> Option<PathBuf> {
        self.workspace.source(resource).map(|source| source.path)
    }

    fn open(
        &self,
        request: &OpenRequest<'_>,
        _: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        let id = request.resource;
        let source = (self.workspace.source(id))
            .ok_or_else(|| CommandError::failed(format!("unknown log source `{id}`")))?;
        let title = source.title.clone();
        let document = Rc::new(LogDocument::new(request.document, source));
        document.read(&self.host);
        let mut state = self.workspace.state.borrow_mut();
        (state.documents).retain(|existing| existing.source.id != id);
        state.documents.push(Rc::clone(&document));
        Ok(OpenedDocument {
            title,
            provider: Rc::new(LogDocumentView(document)),
        })
    }
}

fn is_source_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
}

/// Validates a `logs.sources` contribution.
fn parse_source(
    data: &Value,
    base_dir: Option<&Path>,
    owner: &ModuleId,
) -> Result<LogSource, ActivationError> {
    let field = |name: &str| {
        data.get(name)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ActivationError::new(format!("`{name}` must be a non-empty string")))
    };
    let known = ["id", "title", "group", "path"];
    if let Some(unknown) = data
        .as_object()
        .and_then(|object| object.keys().find(|key| !known.contains(&key.as_str())))
    {
        return Err(ActivationError::new(format!("unknown key `{unknown}`")));
    }
    let id = field("id")?;
    if !is_source_id(id) {
        return Err(ActivationError::new(format!(
            "source id `{id}` may only use a-z, 0-9, `-`, `_`, `.`"
        )));
    }
    let relative = Path::new(field("path")?);
    let path = match (relative.is_absolute(), base_dir) {
        (true, _) => relative.to_owned(),
        (false, Some(base_dir)) => base_dir.join(relative),
        (false, None) => {
            return Err(ActivationError::new(format!(
                "relative path `{}` needs a package directory",
                relative.display()
            )));
        }
    };
    Ok(LogSource {
        id: id.to_owned(),
        title: field("title")?.to_owned(),
        group: field("group")?.to_owned(),
        path,
        owner: owner.clone(),
    })
}

/// Registers the Sources and Record views, the log document kind, the filter
/// and reload commands, and the `logs.sources` extension point.
#[derive(Default)]
pub struct LogsModule;

impl Module for LogsModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Log Explorer", Version::new(0, 1, 0))
    }

    fn works(&self, works: &mut Works) {
        works.add::<ReadLog>();
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let workspace = Rc::new(LogWorkspace::default());
        cx.provide(Rc::clone(&workspace))?;

        cx.extension_point(POINT_SOURCES, {
            let workspace = Rc::clone(&workspace);
            // Ids accepted but not yet committed, by contributor: a package
            // must not list the same source twice either.
            let accepted = RefCell::new(BTreeSet::<(ModuleId, String)>::new());
            move |extension| {
                let source = parse_source(extension.data, extension.base_dir, extension.owner)?;
                let fresh = accepted
                    .borrow_mut()
                    .insert((extension.owner.clone(), source.id.clone()));
                if !fresh || workspace.source(&source.id).is_some() {
                    return Err(ActivationError::new(format!(
                        "log source `{}` is already registered",
                        source.id
                    )));
                }
                let workspace = Rc::clone(&workspace);
                Ok(Box::new(move || {
                    workspace.state.borrow_mut().sources.push(source);
                }))
            }
        })?;

        cx.view(
            ViewId::literal(VIEW_SOURCES),
            "Sources",
            ViewLocation::Left,
            0,
            Rc::new(SourcesView(Rc::clone(&workspace))),
        )?;
        cx.view(
            ViewId::literal(VIEW_RECORD),
            "Record",
            ViewLocation::Bottom,
            10,
            Rc::new(RecordView(Rc::clone(&workspace))),
        )?;
        cx.document_factory(
            DocumentKind::literal(DOCUMENT_KIND),
            Rc::new(LogDocumentFactory {
                workspace: Rc::clone(&workspace),
                // Logs come with the packages, which belong to the user.
                host: cx.own_host(),
            }),
        )?;

        cx.menu(MenuId::literal(MENU_FILTERS), "Filters", 150)?;

        // Commands on the active log are available only while there is one.
        // Focus Filter's shortcut, which other modules share, then goes to
        // them.
        cx.register_command(
            CommandDefinition::new(CommandId::literal(COMMAND_FILTER_FOCUS), "Focus Filter", {
                let workspace = Rc::clone(&workspace);
                move |cx| {
                    workspace.require_active(cx.shell)?;
                    cx.shell.request_focus(FocusTarget::DocumentFilter);
                    cx.shell.set_status("Type to filter records");
                    Ok(())
                }
            })
            .available_when(workspace.needs_active_log()),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_VIEW),
            "focus-filter",
            "Focus Filter",
            CommandId::literal(COMMAND_FILTER_FOCUS),
            None,
            10,
        )?;
        cx.key_binding("ctrl-f", CommandId::literal(COMMAND_FILTER_FOCUS), None)?;

        let filtered = Rc::clone(&workspace);
        cx.register_command(
            CommandDefinition::new(
                CommandId::literal(COMMAND_FILTER_SET),
                "Set Filter",
                move |cx| {
                    let query = cx.string_arg("query")?.to_owned();
                    let document = filtered.require_active(cx.shell)?;
                    document.set_filter(&query);
                    cx.shell.set_status(document.summary());
                    Ok(())
                },
            )
            .requires_arguments()
            .available_when(workspace.needs_active_log()),
        )?;

        let cleared = Rc::clone(&workspace);
        let log = Rc::clone(&workspace);
        cx.register_command(
            CommandDefinition::new(
                CommandId::literal(COMMAND_FILTER_CLEAR),
                "Clear Filter",
                move |cx| {
                    let document = cleared.require_active(cx.shell)?;
                    document.set_filter("");
                    cx.shell.set_status(document.summary());
                    Ok(())
                },
            )
            .available_when(move |shell, _, _| {
                let document = log
                    .require_active(shell)
                    .map_err(|error| error.to_string())?;
                if document.state.borrow().filter.is_empty() {
                    return Err("The log filter is already clear".into());
                }
                Ok(())
            }),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_FILTERS),
            "clear",
            "Clear Filter",
            CommandId::literal(COMMAND_FILTER_CLEAR),
            None,
            0,
        )?;
        cx.toolbar_item(
            "logs.clear-filter",
            "Clear Filter",
            Some("funnel-x"),
            CommandId::literal(COMMAND_FILTER_CLEAR),
            None,
            20,
        )?;
        cx.key_binding("ctrl-alt-f", CommandId::literal(COMMAND_FILTER_CLEAR), None)?;

        let reloaded = Rc::clone(&workspace);
        cx.register_command(
            CommandDefinition::new(
                CommandId::literal(COMMAND_RELOAD),
                "Reload Log",
                move |cx| {
                    let document = reloaded.require_active(cx.shell)?;
                    document.read(&cx.services.own_host());
                    Ok(())
                },
            )
            .available_when(workspace.needs_active_log()),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_VIEW),
            "reload-log",
            "Reload Log",
            CommandId::literal(COMMAND_RELOAD),
            None,
            20,
        )?;
        cx.toolbar_item(
            "logs.reload",
            "Reload",
            Some("refresh-cw"),
            CommandId::literal(COMMAND_RELOAD),
            None,
            10,
        )?;
        cx.key_binding("f5", CommandId::literal(COMMAND_RELOAD), None)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::symlink, time::Duration};

    use retrowork_platform::{Platform, ViewTarget, document_file::file_identity};

    use super::*;

    const LIMIT: Duration = Duration::from_secs(10);

    /// A platform with these logs.
    fn platform(logs: &[(&str, &Path)]) -> (Platform, Rc<LogWorkspace>) {
        let platform = Platform::builder().module(LogsModule).build();
        let workspace = platform.services().get::<LogWorkspace>().unwrap();
        for (id, path) in logs {
            workspace.state.borrow_mut().sources.push(LogSource {
                id: (*id).into(),
                title: (*id).into(),
                group: "Test".into(),
                path: (*path).to_owned(),
                owner: ModuleId::literal(MODULE_ID),
            });
        }
        (platform, workspace)
    }

    /// Opens a log, or shows its tab, and waits until it is read.
    fn open(platform: &mut Platform, id: &str) -> DocumentId {
        let kind = DocumentKind::literal(DOCUMENT_KIND);
        platform.shell_mut().open_document(kind, id);
        platform.flush_requests().unwrap();
        platform.settle(LIMIT);
        platform.shell().active_document().unwrap().id
    }

    fn reload(platform: &mut Platform) {
        let reload = CommandId::literal(COMMAND_RELOAD);
        platform.execute(&reload, None).unwrap();
        platform.settle(LIMIT);
    }

    fn first_message(document: &LogDocument) -> String {
        let records = document.filtered();
        let record = records.iter().next().expect("the log has a record");
        record.message.clone()
    }

    #[test]
    fn log_commands_follow_the_active_tab_and_filter() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.log");
        fs::write(&path, "first\nsecond\n").unwrap();
        let (mut platform, workspace) = platform(&[("test", &path)]);
        let clear = CommandId::literal(COMMAND_FILTER_CLEAR);
        let reload = CommandId::literal(COMMAND_RELOAD);
        let no_log = Some("no log is open; select one in Sources first");
        for command in [&clear, &reload] {
            assert_eq!(
                platform.command_disabled_reason(command, None).as_deref(),
                no_log
            );
        }
        let id = open(&mut platform, "test");
        assert_eq!(platform.command_disabled_reason(&reload, None), None);
        platform.execute(&reload, None).unwrap();
        platform.settle(LIMIT);
        assert_eq!(platform.shell().status(), "Reloaded test (2 records)");
        let document = workspace.document("test").unwrap();
        assert_eq!(
            platform.command_disabled_reason(&clear, None).as_deref(),
            Some("The log filter is already clear")
        );
        platform
            .view_event(
                &ViewTarget::Document(id),
                ViewEvent::FilterChanged("second".into()),
            )
            .unwrap();
        assert_eq!(platform.command_disabled_reason(&clear, None), None);
        platform.execute(&clear, None).unwrap();
        assert!(document.filter().is_empty());
        assert_eq!(
            platform.command_disabled_reason(&clear, None).as_deref(),
            Some("The log filter is already clear")
        );
        let close = CommandId::literal(retrowork_platform::core::COMMAND_CLOSE_DOCUMENT);
        platform.execute(&close, None).unwrap();
        assert_eq!(
            platform.command_disabled_reason(&reload, None).as_deref(),
            no_log
        );
    }

    #[test]
    fn a_tab_is_there_before_its_log_is_read_and_says_why_it_cannot_be() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("later.log");
        let (mut platform, workspace) = platform(&[("later", &path)]);
        let kind = DocumentKind::literal(DOCUMENT_KIND);
        platform.shell_mut().open_document(kind, "later");
        platform.flush_requests().unwrap();
        let document = workspace.document("later").unwrap();
        let tab = Rc::clone(&platform.shell().active_document().unwrap().provider);
        assert_eq!(document.summary(), "Loading…");
        assert_eq!(tab.loaded(), None);
        platform.settle(LIMIT);
        let reason = tab.loaded().unwrap().unwrap_err();
        assert!(reason.starts_with("cannot read later ("), "{reason}");
        assert_eq!(document.summary(), reason);
        assert_eq!(platform.shell().status(), reason);

        fs::write(&path, "there now").unwrap();
        let reload = CommandId::literal(COMMAND_RELOAD);
        platform.execute(&reload, None).unwrap();
        platform.settle(LIMIT);
        assert_eq!(tab.loaded(), Some(Ok(())));
        assert_eq!(document.summary(), "1 record");
        assert_eq!(platform.shell().status(), "Reloaded later (1 record)");
    }

    #[test]
    fn a_log_that_is_too_large_is_not_read() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("large.log");
        fs::File::create(&path)
            .and_then(|file| file.set_len(MAX_LOG_BYTES + 1))
            .unwrap();
        let place = Place::this_computer(Works::default());
        let refused = ReadLog(path).answer(&place).unwrap_err();
        assert_eq!(refused, "file is larger than the limit of 67108864 bytes");
    }

    #[test]
    fn a_log_behind_a_link_is_known_by_its_file() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let path = |name: &str| root.join(name);
        let (first, second) = (path("a.log"), path("b.log"));
        fs::write(&first, "first").unwrap();
        fs::write(&second, "second").unwrap();
        let (other_name, link) = (path("other-name.log"), path("link.log"));
        fs::hard_link(&first, &other_name).unwrap();
        symlink(&other_name, &link).unwrap();
        let (mut platform, workspace) = platform(&[("link", &link), ("other", &second)]);
        let files = retrowork_platform::here().files().clone();

        // Another document is about to be saved over the file.
        let other = open(&mut platform, "other");
        let change = platform
            .shell_mut()
            .reserve_resource(
                other,
                first.to_str().unwrap().to_owned(),
                "First".to_owned(),
                file_identity(&files, &first),
            )
            .unwrap();
        let id = open(&mut platform, "link");
        assert!(platform.shell().status().contains("Save As is in progress"));
        let document = workspace.document("link").unwrap();
        assert!(document.filtered().is_empty());
        platform.shell_mut().finish_resource_change(change, false);

        reload(&mut platform);
        assert_eq!(first_message(&document), "first");
        let shown = platform.shell().document(id).unwrap().backing_file();
        assert_eq!(shown, Some(other_name.as_path()));
        let is_in_use = |platform: &Platform, path: &Path| {
            let file = file_identity(&files, path);
            platform.shell().file_in_use(other, path, file)
        };
        assert!(is_in_use(&platform, &first));
        assert!(!is_in_use(&platform, &second));

        // The next read finds where the link leads by then.
        fs::remove_file(&link).unwrap();
        symlink(&second, &link).unwrap();
        reload(&mut platform);
        assert_eq!(first_message(&document), "second");
        let shown = platform.shell().document(id).unwrap().backing_file();
        assert_eq!(shown, Some(second.as_path()));
    }
}
