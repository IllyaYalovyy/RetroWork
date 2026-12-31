//! Source documents: the text of a file, its editing session, and what happens to
//! the file.
//!
//! A document never touches its file. It asks for what it needs and goes on once the
//! answer is there. A document that was closed in the meantime does not hear of it.

use crate::{
    DOCUMENT_SOURCE, FormatResult, MAX_SOURCE_BYTES, SaveFormatters, SourceLanguage,
    SourceLanguages,
    file_config::{FileConfig, FormatterSettings, is_config_file},
    window::{
        commands,
        history::History,
        settings::{Decided, FileRules, RulesOf},
    },
    works::{
        Contents, FindAlias, Found, LookAtDestination, LookAtSource, MoveFiles, ReadConfig,
        ReadSource, Refusal, SaveSource, Saved, Source,
    },
};
use retrowork_host::work::{Never, Told, Work};
use retrowork_platform::{
    Caller, CommandContext, CommandError, DesktopRequest, DocumentFactory, DocumentId, InputAction,
    NativeValue, OpenRequest, OpenedDocument, Question, ResourceChange, Reveal, Shell, SourceModel,
    TextPoint, Tone, ViewContent, ViewEvent, ViewId, ViewProvider,
    core::VIEW_MESSAGES,
    document_file::{
        self, Baseline, CreateFile, Destination, Digest, Disk, FileIdentity, FileView, FindNewPath,
    },
    document_session::{
        DocumentSession, ExternalChange, Observed, PendingSave, RecoveryOutcome, SourceEvent,
    },
    host::{Host, Running},
    recovery::{RecoveredText, Unsaved},
    size,
    watch::{Follow, Followed, WatchFiles},
};
use ropey::Rope;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    ffi::OsStr,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::Arc,
};

/// Shown for files that cannot be written.
const READ_ONLY: &str = "Read-only file";

/// Shown until the first read of the file finishes.
const LOADING: &str = "Loading source…";
/// The button of a file that is not shown for reading it once more.
const TRY_AGAIN: &str = "try-again";
/// The button that opens such a file in another program.
const OPEN_OUTSIDE: &str = "open-outside";

/// Tells every source document which files may have changed on disk.
#[derive(Clone, Debug, PartialEq)]
struct FilesChanged(Rc<BTreeSet<PathBuf>>);

/// Tells every source document to read its configuration files again, because one
/// of them was saved.
#[derive(Clone, Debug, PartialEq)]
struct ConfigFileSaved;

/// Reads the document again after the user agreed to lose its edits.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Reload;

/// Chooses where a document is saved.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SaveAs {
    /// To a path that the user gave.
    Path(PathBuf),
    /// Over an existing file, as the user agreed.
    Over(Destination),
}

fn report_file_error(
    cx: &mut CommandContext<'_>,
    action: &str,
    path: &Path,
    error: &dyn std::fmt::Display,
) {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    let message = format!("Cannot {action} {name}: {error}");
    (cx.shell.output()).append(format!("{message} ({})", path.display()), Tone::Error);
    (cx.shell).set_failure(message, ViewId::literal(VIEW_MESSAGES));
}

/// Makes an empty file and opens it, unless something is there already.
pub(crate) fn create_file(path: PathBuf, cx: &CommandContext<'_>) {
    let question = FindNewPath(path.clone());
    let create = move |found: Result<PathBuf, String>, cx: &mut CommandContext<'_>| {
        let created = found
            .map_err(CommandError::failed)
            .and_then(|found| create_at(found, cx));
        if let Err(error) = created {
            report_file_error(cx, "create", &path, &error);
        }
    };
    cx.services.host().ask(question, create).detach();
}

/// Makes an empty file at a path without links, which stays reserved until then.
fn create_at(path: PathBuf, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    if cx.shell.is_read_only_source(&path) {
        return Err(CommandError::failed("Dependency source is read-only"));
    }
    if cx.shell.file_path_in_use(&path) {
        return Err(CommandError::failed("Destination is already in use"));
    }
    let lease = cx
        .shell
        .reserve_edit(vec![(path.clone(), None)])
        .ok_or_else(|| CommandError::failed("A workspace edit is in progress"))?;
    let question = CreateFile {
        path: path.clone(),
        text: String::new(),
    };
    let open = move |created: Result<(), String>, cx: &mut CommandContext<'_>| {
        drop(lease);
        if let Err(error) = created {
            return report_file_error(cx, "create", &path, &error);
        }
        let shown = path.display().to_string();
        cx.shell.trace_mut().record("file.created", shown);
        crate::open_source_file(cx.shell, &path);
    };
    cx.services.host().ask(question, open).detach();
    Ok(())
}

/// Moves a file or folder to a path where nothing is yet. Both paths have no links.
/// Open documents among it keep their text and history. Reserves the paths until
/// that is done.
pub fn move_source(
    source: &Path,
    destination: &Path,
    cx: &mut CommandContext<'_>,
) -> Result<(), CommandError> {
    if [source, destination]
        .iter()
        .any(|path| cx.shell.is_read_only_source(path))
    {
        return Err(CommandError::failed("Dependency source is read-only"));
    }
    if destination == source {
        return Ok(());
    }
    if destination.starts_with(source) {
        return Err(CommandError::failed("A folder cannot go into itself"));
    }
    let mut open = Vec::new();
    for tab in cx.shell.documents() {
        let Some(path) = (tab.backing_file())
            .and_then(|file| document_file::moved_path(file, source, destination))
        else {
            continue;
        };
        if let Err(retrowork_platform::CloseError::Blocked(reason)) = tab.provider.can_close() {
            return Err(CommandError::failed(reason));
        }
        let session = (tab.provider.session()).ok_or_else(|| {
            CommandError::failed(format!("{} is read-only or still loading", tab.title))
        })?;
        let baseline = session.rename_baseline().map_err(CommandError::failed)?;
        open.push((tab.id, baseline, path));
    }
    let mut held: Vec<_> = (open.iter())
        .map(|(_, file, _)| (file.path().to_owned(), Some(file.file_identity())))
        .collect();
    held.push((source.to_owned(), None));
    if (held.iter()).any(|(path, identity)| cx.shell.file_reserved(path, *identity)) {
        return Err(CommandError::failed("The source is busy; try again"));
    }
    if cx.shell.file_path_in_use(destination) {
        return Err(CommandError::failed("Destination is already in use"));
    }
    held.push((destination.to_owned(), None));
    let mut changes = Vec::new();
    let mut baselines = Vec::new();
    let reserved = (|| {
        for (id, baseline, path) in open {
            let resource = path.to_str().ok_or("Destination path is not UTF-8")?;
            let title = (path.file_name().unwrap_or_default()).to_string_lossy();
            let change =
                (cx.shell).reserve_resource(id, resource.to_owned(), title.into_owned(), None)?;
            changes.push((id, change));
            baselines.push(baseline);
        }
        (cx.shell.reserve_edit(held)).ok_or_else(|| "A workspace edit is in progress".to_owned())
    })();
    let lease = match reserved {
        Ok(lease) => lease,
        Err(reason) => {
            for (_, change) in changes {
                cx.shell.finish_resource_change(change, false);
            }
            return Err(CommandError::failed(reason));
        }
    };
    let (source, destination) = (source.to_owned(), destination.to_owned());
    let question = MoveFiles {
        source: source.clone(),
        destination: destination.clone(),
        open: baselines,
    };
    let finish = move |moved: Result<Vec<Baseline>, String>, cx: &mut CommandContext<'_>| {
        for (index, (id, change)) in changes.into_iter().enumerate() {
            if let Ok(files) = &moved {
                cx.shell
                    .document(id)
                    .and_then(|tab| tab.provider.session())
                    .expect("reserved document keeps its session")
                    .renamed(files[index].clone());
            }
            cx.shell.finish_resource_change(change, moved.is_ok());
        }
        drop(lease);
        report_move(&source, &destination, moved.map(drop), cx);
    };
    cx.services.host().ask(question, finish).detach();
    Ok(())
}

/// Says how a move went.
fn report_move(
    source: &Path,
    destination: &Path,
    moved: Result<(), String>,
    cx: &mut CommandContext<'_>,
) {
    let is_renamed = source.parent() == destination.parent();
    if let Err(error) = moved {
        let action = if is_renamed { "rename" } else { "move" };
        return report_file_error(cx, action, source, &error);
    }
    (cx.shell).files_moved(vec![(source.to_owned(), destination.to_owned())]);
    let shown = destination.display().to_string();
    cx.shell.trace_mut().record("file.renamed", shown);
    let name = |path: Option<&OsStr>| path.unwrap_or_default().to_string_lossy().into_owned();
    let (was, is) = (name(source.file_name()), name(destination.file_name()));
    cx.shell.set_status(if is_renamed {
        format!("Renamed {was} to {is}")
    } else {
        let folder = destination.parent().and_then(Path::file_name);
        format!("Moved {is} into {}", name(folder))
    });
}

/// Refuses Save, Save As or Reload while an edit owns the backing file.
fn check_workspace_reservation(
    session: &DocumentSession,
    shell: &Shell,
) -> Result<(), CommandError> {
    if let Some(path) = session.backing_path()
        && shell.edit_file_reserved(&path, session.file_identity())
    {
        Err(CommandError::failed("A workspace edit is in progress"))
    } else {
        Ok(())
    }
}

/// The report of a destination that Save As cannot write.
fn cannot_save_as(path: &Path, reason: &dyn std::fmt::Display) -> CommandError {
    CommandError::failed(format!("Cannot save as {}: {reason}", path.display()))
}

/// Refuses a destination that another document uses.
fn check_not_open(
    shell: &Shell,
    document: DocumentId,
    destination: &Destination,
) -> Result<(), CommandError> {
    let path = destination.path();
    if shell.is_read_only_source(path) {
        return Err(CommandError::failed("Dependency source is read-only"));
    }
    if shell.file_in_use(document, path, destination.file_identity()) {
        return Err(cannot_save_as(path, &OPEN_ELSEWHERE));
    }
    Ok(())
}

const OPEN_ELSEWHERE: &str = "it is open in another document";

/// What is asked before an existing file is replaced.
fn replace_question(path: &Path) -> Question {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    Question {
        kind: "overwrite",
        title: format!("Replace {name}?"),
        detail: format!(
            "{} already exists. Replacing it overwrites its contents. Cancel to keep it unchanged.",
            path.display()
        ),
        agree: "Replace",
        enter: retrowork_platform::Answer::Cancel,
    }
}

/// Sends `event` to every open source document.
fn broadcast<T: Clone + std::fmt::Debug + PartialEq + 'static>(
    event: T,
    cx: &mut CommandContext<'_>,
) {
    let sources: Vec<_> = cx
        .shell
        .documents()
        .iter()
        .filter(|document| document.kind.as_str() == DOCUMENT_SOURCE)
        .map(|document| document.provider.clone())
        .collect();
    for provider in sources {
        let _ = provider.handle(ViewEvent::Native(NativeValue::new(event.clone())), cx);
    }
}

/// Opens source documents.
pub(crate) struct SourceFactory(Rc<Shared>);

/// What all source documents use.
struct Shared {
    rules_of: RulesOf,
    /// Remembers where jumps to the documents came from.
    history: Rc<History>,
    languages: Rc<SourceLanguages>,
    formatters: Vec<FormatterSettings>,
    host: Host,
    /// Tells when their files change.
    watching: Running<Follow>,
}

impl SourceFactory {
    pub(crate) fn new(
        rules_of: RulesOf,
        history: Rc<History>,
        languages: Rc<SourceLanguages>,
        host: Host,
    ) -> Self {
        let watching = host.start(WatchFiles, |told, cx| {
            let problem = match told {
                Told::Event(Followed::Changed(files)) => {
                    return broadcast(FilesChanged(Rc::new(files)), cx);
                }
                Told::Event(Followed::Unwatched(path, reason)) => format!(
                    "Cannot watch {} for changes made outside RetroWork: {reason}",
                    path.display()
                ),
                Told::Ended(Err(reason)) => {
                    format!("Changes made outside RetroWork will not be detected: {reason}")
                }
                Told::Ended(Ok(())) => return,
            };
            cx.shell.output().append(problem, Tone::Warning);
        });
        Self(Rc::new(Shared {
            rules_of,
            history,
            languages,
            formatters: host.shared(),
            host,
            watching,
        }))
    }
}

impl DocumentFactory for SourceFactory {
    fn backing_file(&self, resource: &str) -> Option<PathBuf> {
        Some(resource.into())
    }

    fn identify(&self, resource: &str) -> Result<String, CommandError> {
        let path = std::path::absolute(resource)
            .map_err(|error| CommandError::failed(format!("cannot open {resource}: {error}")))?;
        // A path that was made absolute starts with the folder of the process.
        path.into_os_string().into_string().map_err(|_| {
            CommandError::failed(format!("cannot open {resource}: its path is not UTF-8"))
        })
    }

    fn open(
        &self,
        request: &OpenRequest<'_>,
        _: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        let path = PathBuf::from(request.resource);
        let title = path.file_name().map_or_else(
            || request.resource.to_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
        let provider = SourceDocument::open(&self.0, request.document, path, request.is_exact);
        Ok(OpenedDocument { title, provider })
    }
}

/// Why the file of `view` is only shown.
fn why_shown(view: &FileView) -> String {
    match &view.encoding {
        Some(encoding) => format!("its text is {encoding}"),
        None => format!("it is larger than {}", size(MAX_SOURCE_BYTES)),
    }
}

/// What a document has of its file.
enum State {
    /// Nothing until the first read has finished.
    Loading(#[expect(dead_code, reason = "dropping it ends the read")] Running),
    /// Nothing, as it could not be read.
    Refused { reason: String, is_foreign: bool },
    /// A text that cannot be edited.
    Shown {
        path: PathBuf,
        /// `None` while there is no such file.
        identity: Option<FileIdentity>,
        /// Tells the text from others. `None` for a text that is not followed on
        /// disk, as it is not one that could be edited.
        digest: Option<Digest>,
    },
    /// A text to edit.
    Editing(DocumentSession),
}

/// The document of one file.
struct SourceDocument {
    id: DocumentId,
    me: Weak<Self>,
    shared: Rc<Shared>,
    state: RefCell<State>,
    /// What has to end before the document can be saved or read again, with a name
    /// for it.
    pending: RefCell<Option<(&'static str, Running)>>,
    /// The latest look at the file on disk.
    looking: RefCell<Option<Running>>,
    /// Whether to look again once nothing else works with the file.
    looks_later: Cell<bool>,
    /// The path at which changes of the file are told.
    watched: RefCell<Option<PathBuf>>,
    /// What the configuration files and the language decided for the file.
    decided: RefCell<Decided>,
    reading_config: RefCell<Option<Running>>,
    text: RefCell<Arc<str>>,
    hint: RefCell<String>,
    reveal: Cell<Option<Reveal>>,
    /// Numbers reveal requests, so a repeated request moves the cursor again.
    serial: Cell<u64>,
    /// The place that the document was opened for.
    asked_place: Cell<Option<TextPoint>>,
    /// Text from an interrupted session, waiting for the file to load.
    recovered: RefCell<Option<RecoveredText>>,
    /// Where the cursor goes once the text is loaded and a session holds it.
    wanted_cursor: Cell<Option<TextPoint>>,
}

impl SourceDocument {
    /// A document that shows the file at `path` once that is read.
    fn open(shared: &Rc<Shared>, id: DocumentId, path: PathBuf, is_exact: bool) -> Rc<Self> {
        Rc::new_cyclic(|me: &Weak<Self>| {
            let document = me.clone();
            let question = ReadSource { path, is_exact };
            let loading = shared.host.ask(question, move |found, cx| {
                if let Some(document) = document.upgrade() {
                    document.show(found, cx);
                }
            });
            Self {
                id,
                me: me.clone(),
                shared: Rc::clone(shared),
                state: RefCell::new(State::Loading(loading)),
                pending: RefCell::new(None),
                looking: RefCell::new(None),
                looks_later: Cell::new(false),
                watched: RefCell::new(None),
                decided: RefCell::default(),
                reading_config: RefCell::new(None),
                text: RefCell::new(Arc::from("")),
                hint: RefCell::new(LOADING.into()),
                reveal: Cell::new(None),
                serial: Cell::new(0),
                asked_place: Cell::new(None),
                recovered: RefCell::new(None),
                wanted_cursor: Cell::new(None),
            }
        })
    }

    /// The session, also of a dependency that can only be read.
    fn editing(&self) -> Option<DocumentSession> {
        match &*self.state.borrow() {
            State::Editing(session) => Some(session.clone()),
            _ => None,
        }
    }

    fn is_refused(&self) -> bool {
        matches!(&*self.state.borrow(), State::Refused { .. })
    }

    /// The path of the file, once it was read.
    fn path(&self) -> Option<PathBuf> {
        match &*self.state.borrow() {
            State::Editing(session) => Some(session.path()),
            State::Shown { path, .. } => Some(path.clone()),
            State::Loading(_) | State::Refused { .. } => None,
        }
    }

    /// Fails while something has to end first.
    fn check_idle(&self) -> Result<(), CommandError> {
        match &*self.pending.borrow() {
            Some((name, _)) => Err(CommandError::failed(*name)),
            None => Ok(()),
        }
    }

    /// Asks what has to be known before the document can go on. Until the answer is
    /// there, `name` tells why nothing else can start. A failure of `then` is shown.
    fn ask<Q: Work<Request = Never, Event = Never>>(
        &self,
        name: &'static str,
        question: Q,
        then: impl FnOnce(&Self, Q::Answer, &mut CommandContext<'_>) -> Result<(), CommandError>
        + 'static,
    ) {
        let me = self.me.clone();
        let asked = self.shared.host.ask(question, move |answer, cx| {
            let Some(document) = me.upgrade() else { return };
            document.pending.take();
            if let Err(error) = then(&document, answer, cx) {
                *document.hint.borrow_mut() = error.to_string();
                cx.shell.report_failure(error.to_string());
            }
            document.look_if_due(cx.shell);
        });
        *self.pending.borrow_mut() = Some((name, asked));
    }

    /// Shows what was found at the path of a document without a session.
    fn show(&self, found: Result<Found, String>, cx: &mut CommandContext<'_>) {
        let source = match found {
            Ok(found) => {
                let other = (cx.shell).file_found(self.id, &found.path, found.alias.as_deref());
                if let Some(other) = other {
                    if let Some(place) = self.asked_place.get() {
                        (cx.shell).send_to_document(other, ViewEvent::Reveal(place));
                    }
                    return;
                }
                found.source
            }
            Err(reason) => Err(reason.into()),
        };
        let source = source.and_then(|source| {
            let (path, identity) = match &source.contents {
                Contents::File(file) => (file.path(), file.file_identity()),
                Contents::View(view) => (view.path.as_path(), view.identity),
            };
            match cx.shell.file_reservation_reason(path, Some(identity)) {
                Some(reason) => Err(format!("Cannot open {}: {reason}", path.display()).into()),
                None => Ok(source),
            }
        });
        let (state, hint) = match source {
            Ok(source) => self.shown(source, cx.shell),
            Err(Refusal { reason, is_foreign }) => {
                let hint = reason.clone();
                (State::Refused { reason, is_foreign }, hint)
            }
        };
        *self.state.borrow_mut() = state;
        *self.hint.borrow_mut() = hint;
        self.apply_recovery(cx.shell);
        self.follow(cx.shell);
    }

    /// Takes over a file that was read, and says what is to be known about it.
    fn shown(&self, source: Source, shell: &Shell) -> (State, String) {
        let Source { contents, config } = source;
        match contents {
            Contents::View(view) => {
                *self.text.borrow_mut() = Arc::clone(&view.text);
                self.set_config(&view.path, config, shell);
                let hint = format!(
                    "{READ_ONLY}: {}. Reload from Disk shows later changes.",
                    why_shown(&view)
                );
                let state = State::Shown {
                    path: view.path,
                    identity: Some(view.identity),
                    digest: None,
                };
                (state, hint)
            }
            Contents::File(file) => {
                *self.text.borrow_mut() = file.text();
                self.set_config(file.path(), config, shell);
                let is_dependency = shell.is_read_only_source(file.path());
                if file.is_read_only() && !is_dependency {
                    let state = State::Shown {
                        path: file.path().to_owned(),
                        identity: Some(file.file_identity()),
                        digest: Some(*file.digest()),
                    };
                    return (state, READ_ONLY.into());
                }
                let session = DocumentSession::new(file);
                session.set_dependency_read_only(is_dependency);
                if let Some(cursor) = self.wanted_cursor.take() {
                    session.set_cursor(cursor);
                }
                (State::Editing(session), String::new())
            }
        }
    }

    /// Takes over what the configuration files decide for the file at `path`.
    fn set_config(&self, path: &Path, config: FileConfig, shell: &Shell) {
        let language = self.language(path, &self.text.borrow());
        let of_formatter = (config.formatters.iter())
            .filter(|found| (language.as_ref()).is_some_and(|it| it.name == found.language))
            .flat_map(|found| &found.problems);
        for problem in config.problems.iter().chain(of_formatter) {
            shell.output().append(problem, Tone::Warning);
        }
        *self.decided.borrow_mut() =
            Decided::new(&config, language.as_deref(), &self.shared.formatters);
    }

    /// Reads the configuration files again.
    fn read_config(&self, path: PathBuf) {
        let me = self.me.clone();
        let question = ReadConfig(path.clone());
        let reading = self.shared.host.ask(question, move |config, cx| {
            if let (Some(document), Some(config)) = (me.upgrade(), config) {
                document.set_config(&path, config, cx.shell);
            }
        });
        *self.reading_config.borrow_mut() = Some(reading);
    }

    /// How the file is shown and saved.
    fn rules(&self) -> FileRules {
        (self.shared.rules_of)(&self.decided.borrow())
    }

    /// The language of a text at `path`, unless it is too long to be edited.
    fn language(&self, path: &Path, text: &str) -> Option<Rc<SourceLanguage>> {
        (text.len() as u64 <= MAX_SOURCE_BYTES)
            .then(|| self.shared.languages.for_file(path, text))
            .flatten()
    }

    /// Has the file watched at the path that it has now. A save, a move or an edit of
    /// the workspace can have given it another one.
    fn follow(&self, shell: &Shell) {
        let path = match &*self.state.borrow() {
            State::Editing(session) => Some(session.path()),
            State::Shown { path, digest, .. } => digest.is_some().then(|| path.clone()),
            State::Refused { is_foreign, .. } => (shell.document(self.id))
                .and_then(|document| document.backing_file())
                .filter(|_| !is_foreign)
                .map(Path::to_owned),
            State::Loading(_) => None,
        };
        if *self.watched.borrow() == path {
            return;
        }
        if let Some(path) = &path {
            self.shared.watching.send(Follow::Start(path.clone()));
        }
        if let Some(before) = self.watched.replace(path.clone()) {
            self.shared.watching.send(Follow::Stop(before));
            if let Some(path) = path {
                self.read_config(path);
            }
        }
    }

    /// Whether something works with the file that decides what is in it.
    fn is_busy(&self, path: &Path, shell: &Shell) -> bool {
        self.pending.borrow().is_some()
            || (self.editing()).is_some_and(|session| session.status().saving)
            || shell.edit_file_reserved(path, None)
    }

    /// Compares the text with the file on disk, or reads a file that could not be read
    /// before. This is done at once or when nothing else works with the file any more.
    fn look(&self, shell: &Shell) {
        let Some(path) = self.watched.borrow().clone() else {
            return;
        };
        let is_busy = self.is_busy(&path, shell);
        self.looks_later.set(is_busy);
        if is_busy {
            return;
        }
        let (known, baseline) = match &*self.state.borrow() {
            State::Editing(session) => (Some(session.saved_digest()), session.baseline()),
            State::Shown { digest, .. } => (*digest, 0),
            State::Refused { .. } => return self.read_again(path),
            State::Loading(_) => return,
        };
        let me = self.me.clone();
        let question = LookAtSource {
            path: path.clone(),
            known,
        };
        let looking = self.shared.host.ask(question, move |disk, cx| {
            if let (Some(document), Some(disk)) = (me.upgrade(), disk) {
                document.observe(&path, baseline, disk, cx);
            }
        });
        *self.looking.borrow_mut() = Some(looking);
    }

    /// Shows the file at `path`, which could not be read before, if that is possible now.
    /// One that a link leads to is shown only when the user asks for it.
    fn read_again(&self, path: PathBuf) {
        let me = self.me.clone();
        let question = ReadSource {
            path,
            is_exact: true,
        };
        let reading = self.shared.host.ask(question, move |found, cx| {
            // The user may have asked for the file meanwhile.
            if let Some(document) = me.upgrade()
                && document.is_refused()
                && document.check_idle().is_ok()
            {
                document.show(found, cx);
            }
        });
        *self.looking.borrow_mut() = Some(reading);
    }

    /// Makes up for a look that had to wait.
    fn look_if_due(&self, shell: &Shell) {
        if self.looks_later.get() {
            self.look(shell);
        }
    }

    /// Takes over what a look at the file found: a document without edits shows the new
    /// contents, and any difference it cannot absorb is reported in the status and Output.
    fn observe(&self, path: &Path, baseline: u64, disk: Disk, cx: &mut CommandContext<'_>) {
        if self.is_busy(path, cx.shell) {
            return self.looks_later.set(true);
        }
        let editing = self.editing();
        if (editing.as_ref())
            .is_some_and(|session| session.removed_by_edit() || session.path() != path)
        {
            return;
        }
        let outcome = match &editing {
            Some(session) => session.observe(disk, baseline),
            None => self.observe_shown(disk),
        };
        let shown = path.display();
        match outcome {
            Observed::Unchanged => {}
            Observed::Resolved => {
                let message = format!("{shown}: file on disk matches again");
                cx.shell.output().append(&message, Tone::Info);
                // Replace the conflict warning only if the status bar still shows it.
                if cx.shell.status().starts_with(&format!("{shown}: ")) {
                    cx.shell.set_status(message);
                }
            }
            Observed::Stale => self.look(cx.shell),
            Observed::Refreshed(text) => {
                if editing.is_some() {
                    cx.shell.document_reloaded(path.to_owned());
                }
                *self.text.borrow_mut() = text;
                self.reveal.set(None);
                // The status bar may hold the answer to the command that
                // changed the file, such as a discard.
                cx.shell
                    .output()
                    .append(format!("Reloaded {shown}: it changed on disk"), Tone::Info);
            }
            Observed::Flagged(change) => {
                let has_edits = self.session().is_some_and(|it| it.status().dirty);
                if change == ExternalChange::Removed && !has_edits {
                    // A command such as the switch to another branch did it.
                    let message = format!("{shown} was deleted on disk");
                    cx.shell.output().append(message, Tone::Info);
                } else {
                    let message = format!("{shown}: {}", change.message(has_edits));
                    cx.shell.set_status(&message);
                    cx.shell.output().append(message, Tone::Warning);
                }
            }
        }
    }

    /// A document without an editing session shows the file as it is.
    fn observe_shown(&self, disk: Disk) -> Observed {
        let State::Shown {
            identity, digest, ..
        } = &mut *self.state.borrow_mut()
        else {
            return Observed::Unchanged;
        };
        let change = match disk {
            Disk::Same(file) => {
                *identity = Some(file.file_identity());
                let before = self.hint.replace(READ_ONLY.into());
                return if before == READ_ONLY {
                    Observed::Unchanged
                } else {
                    Observed::Resolved
                };
            }
            Disk::Present(file) => {
                *identity = Some(file.file_identity());
                *digest = Some(*file.digest());
                *self.hint.borrow_mut() = READ_ONLY.into();
                return Observed::Refreshed(file.text());
            }
            Disk::Missing => {
                *identity = None;
                ExternalChange::Removed
            }
            Disk::ReadDenied { reason, metadata } => {
                *identity = Some(metadata.identity);
                ExternalChange::Unreadable(reason)
            }
            Disk::Unreadable(reason, found) => {
                *identity = found;
                ExternalChange::Unreadable(reason)
            }
        };
        let message = change.message(false);
        if *self.hint.borrow() == message {
            return Observed::Unchanged;
        }
        *self.hint.borrow_mut() = message;
        Observed::Flagged(change)
    }

    fn edit_source(&self, shell: &Shell, edit: impl FnOnce(&DocumentSession)) {
        if let Some(session) = self.session() {
            edit(&session);
            let status = session.status();
            if status.external.is_some() && !status.dirty {
                // Undo can make it possible to adopt the pending disk change.
                self.look(shell);
            }
        }
    }

    /// Reserves one write, then cleans the ends of the lines and asks for
    /// formatting, except before a launch. If typing continues while that request
    /// is pending, only the original snapshot may be saved.
    fn save(&self, event: &SourceEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.check_idle()?;
        self.hint.borrow_mut().clear();
        let session = self
            .session()
            .ok_or_else(|| CommandError::failed("Source is read-only or still loading"))?;
        check_workspace_reservation(&session, cx.shell)?;
        let path = session.path();
        let is_launch = matches!(event, SourceEvent::SaveForLaunch { .. });
        let unsaved = session.unsaved().filter(|_| !is_launch);
        let mut save = session.save().map_err(CommandError::failed)?;
        if let Some(edits) = unsaved
            && let Some((text, cursor)) = self.cleaned(&session, &edits)
        {
            (session.replace(edits.revision, text.clone(), Some(cursor)))
                .map_err(CommandError::failed)?;
            save.set_text(text);
        }
        let revision = session.revision();
        let tab = match event {
            SourceEvent::SaveDocument { document, through }
            | SourceEvent::SaveForLaunch { document, through } => {
                save.require_aliases(through.clone());
                cx.shell.document(*document)
            }
            _ => cx.shell.document(self.id),
        }
        .filter(|tab| tab.backing_file() == Some(path.as_path()));
        let aliases = tab
            .map(|tab| tab.opened_paths().map(Path::to_owned).collect())
            .unwrap_or_default();
        let formatter = tab.filter(|_| !is_launch).and_then(|tab| {
            let registry = cx.services.get::<SaveFormatters>()?;
            let formatter = registry
                .values()
                .into_iter()
                .find(|entry| entry.call(|it| it.enabled(&session)).unwrap_or_default())?;
            Some((tab.id, formatter))
        });
        let write = Write {
            document: self.me.clone(),
            path: path.clone(),
            aliases,
            change: None,
            is_config: is_config_file(&path, &self.shared.formatters),
        };
        let host = self.shared.host.clone();
        let Some((document, formatter)) = formatter else {
            write.start(save, &host);
            return Ok(());
        };
        cx.shell.set_status("Formatting before saving…");
        let editor = Caller::now();
        // The formatter can fail without an answer. Then the text is saved as it is.
        let finish = Rc::new(Cell::new(Some(
            move |result: FormatResult, cx: &mut CommandContext<'_>| {
                let formatted = result.and_then(|edit| {
                    if let Some((text, cursor)) = edit {
                        session.replace(revision, text.clone(), Some(cursor))?;
                        save.set_text(text);
                    }
                    Ok(())
                });
                let shown = path.display();
                if let Err(reason) = formatted {
                    let name = path
                        .file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy();
                    cx.shell
                        .set_status(format!("Saving {name} without formatting: {reason}"));
                    cx.shell.output().append(
                        format!("Saving {shown} without formatting: {reason}"),
                        Tone::Warning,
                    );
                } else {
                    cx.shell.set_status(format!("Saving {shown}…"));
                }
                write.start(save, &host);
            },
        )));
        let waiting = Rc::clone(&finish);
        let reply = move |result: FormatResult, cx: &mut CommandContext<'_>| {
            if let Some(finish) = waiting.take() {
                let _ = editor.call_with(cx, |cx| finish(result, cx));
            }
        };
        let asked = formatter.call_with(cx, |it, cx| it.format(document, Box::new(reply), cx));
        if let Err(failure) = asked
            && let Some(finish) = finish.take()
        {
            finish(Err(failure.to_string()), cx);
        }
        Ok(())
    }

    /// The text of `edits` with the ends that its lines are to have in the file, if
    /// it has others, and the place of the caret there.
    fn cleaned(&self, session: &DocumentSession, edits: &Unsaved) -> Option<(Rope, TextPoint)> {
        let (saved, text) = (edits.saved.to_string(), edits.text.to_string());
        let cleaned = self.rules().line_ends.clean(&saved, &text)?;
        let TextPoint { line, column } = session.cursor();
        let length = cleaned
            .lines()
            .nth(line - 1)
            .map_or(0, |line| line.chars().count());
        let caret = TextPoint::new(line, column.min(length + 1));
        Some((Rope::from(cleaned.as_str()), caret))
    }

    /// Where the cursor is: the editor's, or the restored one until the file
    /// has loaded as an editable document.
    fn cursor(&self) -> Option<TextPoint> {
        (self.editing())
            .map(|session| session.cursor())
            .or(self.wanted_cursor.get())
    }

    /// Goes to the place that the document was opened for.
    fn go_to(&self, point: TextPoint) {
        self.asked_place.set(Some(point));
        self.reveal_at(point);
    }

    /// Asks the editor to move the cursor to `point`. The modules see it there
    /// at once, or as soon as the text is loaded.
    fn reveal_at(&self, point: TextPoint) {
        match self.editing() {
            Some(session) => session.set_cursor(point),
            None => self.wanted_cursor.set(Some(point)),
        }
        let serial = self.serial.get() + 1;
        self.serial.set(serial);
        self.reveal.set(Some(Reveal { point, serial }));
    }

    /// Installs text from an interrupted session once the file was read, and says in
    /// Output how that went. Text that the document cannot take stays stored by the
    /// platform for the next start.
    fn apply_recovery(&self, shell: &Shell) {
        let reason = match &*self.state.borrow() {
            State::Loading(_) => return,
            State::Refused { reason, .. } => reason.clone(),
            State::Shown { path, .. } => format!("{} is read-only", path.display()),
            State::Editing(_) => String::new(),
        };
        let Some(recovered) = self.recovered.take() else {
            return;
        };
        let Some(session) = self.editing() else {
            return shell.output().append(
                format!(
                    "Cannot restore unsaved changes: {reason}. They are kept for the next start."
                ),
                Tone::Warning,
            );
        };
        let path = session.path();
        let outcome = session.recover(&recovered);
        if matches!(
            outcome,
            Ok(RecoveryOutcome::Restored | RecoveryOutcome::Stale)
        ) {
            // A new text identity makes editors show the recovered session text. The place
            // that was saved is one in this text, so they go there again.
            *self.text.borrow_mut() = Arc::from(recovered.text.to_string());
            if let Some(Reveal { point, .. }) = self.reveal.get() {
                session.set_cursor(point);
            }
        }
        let (message, tone) = match outcome {
            Ok(RecoveryOutcome::Restored) => (
                format!("Restored unsaved changes to {}", path.display()),
                Tone::Info,
            ),
            Ok(RecoveryOutcome::Stale) => (
                format!(
                    "Restored unsaved changes to {}, which changed on disk after they were made. Use Save As to keep both versions or Reload to drop the changes.",
                    path.display()
                ),
                Tone::Warning,
            ),
            Ok(RecoveryOutcome::AlreadySaved) => (
                format!("{} already contains the recovered changes", path.display()),
                Tone::Info,
            ),
            Err(error) => (
                format!(
                    "Cannot restore unsaved changes to {}: {error}. They are kept for the next start.",
                    path.display()
                ),
                Tone::Warning,
            ),
        };
        shell.output().append(message, tone);
    }

    /// What is to be known about the text, if anything.
    fn message(&self) -> String {
        if self.editing().is_some_and(|session| session.is_read_only()) {
            READ_ONLY.into()
        } else {
            self.hint.borrow().clone()
        }
    }

    /// What may help while the file cannot be shown.
    fn remedy(&self) -> Option<InputAction> {
        let State::Refused { is_foreign, .. } = *self.state.borrow() else {
            return None;
        };
        let (id, label) = if is_foreign {
            (OPEN_OUTSIDE, "Open in Default Application")
        } else {
            (TRY_AGAIN, "Try Again")
        };
        Some(InputAction {
            id,
            label: label.into(),
            enabled: self.pending.borrow().is_none(),
        })
    }

    /// Reads the file once more. The text stays until that has succeeded, and also when
    /// it was edited in the meantime.
    fn reload(&self, cx: &CommandContext<'_>) -> Result<(), CommandError> {
        const NAME: &str = "Reloading source";
        self.check_idle()?;
        if let Some(session) = self.editing() {
            check_workspace_reservation(&session, cx.shell)?;
            if session.removed_by_edit() {
                return Err(CommandError::failed(
                    "This source was deleted. Use Undo Language Edit or Save As",
                ));
            }
            if session.status().saving {
                return Err(CommandError::failed("A save is still running"));
            }
            let revision = session.revision();
            let question = ReadSource {
                path: session.path(),
                is_exact: true,
            };
            self.ask(NAME, question, move |document, found, cx| {
                document.reloaded(&session, revision, found, cx);
                Ok(())
            });
        } else {
            let path = (cx.shell.document(self.id))
                .and_then(|document| document.backing_file())
                .map(Path::to_owned)
                .ok_or_else(|| CommandError::failed("Document is closed"))?;
            let question = ReadSource {
                path,
                is_exact: false,
            };
            self.ask(NAME, question, |document, found, cx| {
                document.show(found, cx);
                document.tell_reloaded(cx.shell);
                Ok(())
            });
        }
        *self.hint.borrow_mut() = format!("{NAME}…");
        Ok(())
    }

    /// Gives the session the text that was read again.
    fn reloaded(
        &self,
        session: &DocumentSession,
        revision: u64,
        found: Result<Found, String>,
        cx: &mut CommandContext<'_>,
    ) {
        let source = found.and_then(|found| found.source.map_err(|refusal| refusal.reason));
        let reloaded = source.and_then(|Source { contents, config }| {
            let file = match contents {
                Contents::File(file) => file,
                Contents::View(view) => {
                    return Err(format!("{}, so it cannot be edited", why_shown(&view)));
                }
            };
            let text = file.text();
            let is_changed = session.reload(file, revision)?;
            Ok((text, config, is_changed))
        });
        match reloaded {
            Ok((text, config, is_changed)) => {
                *self.text.borrow_mut() = text;
                self.reveal.set(None);
                self.hint.borrow_mut().clear();
                self.set_config(&session.path(), config, cx.shell);
                if is_changed {
                    cx.shell.document_reloaded(session.path());
                }
            }
            Err(error) => {
                let message = format!("Cannot reload {}: {error}", session.path().display());
                cx.shell.output().append(&message, Tone::Error);
                *self.hint.borrow_mut() = message;
            }
        }
        self.tell_reloaded(cx.shell);
    }

    fn tell_reloaded(&self, shell: &mut Shell) {
        let message = self.message();
        let path = self.path().unwrap_or_default();
        shell.set_status(if message.is_empty() {
            format!("Reloaded {}", path.display())
        } else {
            message
        });
    }

    /// Goes on with Save As, whose steps are: look at the destination, ask before an
    /// existing file is replaced, reserve the path, and write.
    fn save_as(&self, event: &SaveAs, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.check_idle()?;
        match event {
            SaveAs::Path(path) => {
                let path = path.clone();
                let question = LookAtDestination(path.clone());
                self.ask("Preparing Save As", question, move |document, found, cx| {
                    let destination = found.map_err(|error| cannot_save_as(&path, &error))?;
                    document.check_destination(destination, false, None, cx)
                });
                self.hint.borrow_mut().clear();
                Ok(())
            }
            SaveAs::Over(destination) => {
                self.check_destination(destination.clone(), true, None, cx)
            }
        }
    }

    /// Makes sure that no other document has the file, before the user is asked and
    /// again after. `checked` are the paths of the others and whether one leads to the
    /// file. That says nothing any more once there are others.
    fn check_destination(
        &self,
        destination: Destination,
        is_confirmed: bool,
        checked: Option<(Vec<(DocumentId, PathBuf)>, bool)>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        check_not_open(cx.shell, self.id, &destination)?;
        if let Some(file) = destination.file_identity() {
            let others: Vec<_> = (cx.shell.documents().iter())
                .filter(|tab| tab.id != self.id)
                .filter_map(|tab| Some((tab.id, tab.backing_file()?.to_owned())))
                .collect();
            match checked {
                Some((known, is_open)) if known == others => {
                    if is_open {
                        return Err(cannot_save_as(destination.path(), &OPEN_ELSEWHERE));
                    }
                }
                _ if others.is_empty() => {}
                _ => {
                    let paths = others.iter().map(|(_, path)| path.clone()).collect();
                    let question = FindAlias { file, paths };
                    let name = "Checking Save As destination";
                    self.ask(name, question, move |document, found, cx| {
                        let is_open =
                            found.map_err(|error| cannot_save_as(destination.path(), &error))?;
                        let checked = Some((others, is_open));
                        document.check_destination(destination, is_confirmed, checked, cx)
                    });
                    return Ok(());
                }
            }
        }
        if is_confirmed || matches!(destination, Destination::New(_)) {
            return self.save_at(&destination, cx);
        }
        let question = replace_question(destination.path());
        let path = destination.path().to_owned();
        let event = ViewEvent::Native(NativeValue::new(SaveAs::Over(destination)));
        (cx.shell.confirm_then(self.id, question, event))
            .map_err(|error| cannot_save_as(&path, &error))?;
        self.hint.borrow_mut().clear();
        Ok(())
    }

    /// Reserves the destination and writes the text there. When that fails, the document
    /// stays at its current path.
    fn save_at(
        &self,
        destination: &Destination,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let path = destination.path();
        let resource = path
            .to_str()
            .ok_or_else(|| CommandError::failed("Destination path is not UTF-8"))?
            .to_owned();
        let title = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let session = self
            .editing()
            .ok_or_else(|| CommandError::failed("Source is not loaded"))?;
        check_workspace_reservation(&session, cx.shell)?;
        let change = cx
            .shell
            .reserve_resource(self.id, resource, title, destination.file_identity())
            .map_err(|error| cannot_save_as(path, &error))?;
        let save = match destination {
            Destination::New(path) => session.save_as(path.clone()),
            Destination::Existing(target) => session.overwrite(target.clone()),
        };
        let save = match save {
            Ok(save) => save,
            Err(reason) => {
                cx.shell.finish_resource_change(change, false);
                return Err(CommandError::failed(reason));
            }
        };
        let write = Write {
            document: self.me.clone(),
            path: path.to_owned(),
            aliases: Vec::new(),
            change: Some(change),
            is_config: is_config_file(path, &self.shared.formatters),
        };
        write.start(save, &self.shared.host);
        self.hint.borrow_mut().clear();
        Ok(())
    }
}

impl Drop for SourceDocument {
    fn drop(&mut self) {
        if let Some(path) = self.watched.take() {
            self.shared.watching.send(Follow::Stop(path));
        }
    }
}

/// A save that is ready to be written, and who hears of it.
struct Write {
    document: Weak<SourceDocument>,
    path: PathBuf,
    /// Other paths of the tab.
    aliases: Vec<PathBuf>,
    /// Gives the document its new path with Save As.
    change: Option<ResourceChange>,
    /// Whether other files follow what is in this one.
    is_config: bool,
}

impl Write {
    /// Writes the text beside the files. This goes on when the document is gone.
    fn start(self, save: PendingSave, host: &Host) {
        let Self {
            document,
            path,
            aliases,
            change,
            is_config,
        } = self;
        let question = SaveSource {
            save: save.request(),
            aliases,
        };
        let finish = move |saved: Saved, cx: &mut CommandContext<'_>| {
            let Saved { result, aliases } = saved;
            let failure = (result.as_ref().err()).map(|error| error.message.clone());
            save.finish(result);
            let succeeded = failure.is_none();
            if let Some(reason) = failure {
                let message = format!("Cannot save {}: {reason}", path.display());
                cx.shell.report_failure(message);
            }
            if succeeded && is_config {
                broadcast(ConfigFileSaved, cx);
            }
            if let Some(change) = change {
                cx.shell.finish_resource_change(change, succeeded);
            }
            (cx.shell).document_save_finished_with_aliases(path, aliases, succeeded);
            if let Some(document) = document.upgrade() {
                document.follow(cx.shell);
                document.look_if_due(cx.shell);
            }
        };
        host.ask(question, finish).detach();
    }
}

impl ViewProvider for SourceDocument {
    fn content(&self, shell: &Shell) -> ViewContent {
        self.follow(shell);
        self.look_if_due(shell);
        let text = Arc::clone(&self.text.borrow());
        let path = self.path();
        let language = (path.as_deref()).and_then(|path| self.language(path, &text));
        let mut style = self.rules().style;
        // Counting the rows of a large text would delay the first look at it.
        style.soft_wrap &= text.len() as u64 <= MAX_SOURCE_BYTES;
        ViewContent::Source(SourceModel {
            language: language.as_ref().map(|language| language.name),
            style,
            text,
            editing: self.session(),
            reveal: self.reveal.get(),
            message: self.message(),
            actions: self.remedy().into_iter().collect(),
        })
    }

    fn session(&self) -> Option<DocumentSession> {
        self.editing().filter(|session| !session.is_read_only())
    }

    fn analysis_session(&self) -> Option<DocumentSession> {
        self.editing()
    }

    fn file_identity(&self) -> Option<FileIdentity> {
        match &*self.state.borrow() {
            State::Editing(session) => session.file_identity(),
            State::Shown { identity, .. } => *identity,
            State::Loading(_) | State::Refused { .. } => None,
        }
    }

    fn loaded(&self) -> Option<Result<(), String>> {
        match &*self.state.borrow() {
            State::Loading(_) => None,
            State::Refused { reason, .. } => Some(Err(reason.clone())),
            State::Shown { .. } | State::Editing(_) => Some(Ok(())),
        }
    }

    /// Saves the cursor.
    fn persisted_state(&self) -> Option<Value> {
        let cursor = self.cursor()?;
        Some(json!({ "cursor": { "line": cursor.line, "column": cursor.column } }))
    }

    /// Moves the cursor to the saved place once the text is shown. A value
    /// that is not a cursor is ignored.
    fn restore_state(&self, state: &Value) {
        let number = |key| {
            (state["cursor"][key].as_u64())
                .and_then(|value| usize::try_from(value).ok())
                .filter(|value| *value > 0)
        };
        let (Some(line), Some(column)) = (number("line"), number("column")) else {
            return;
        };
        self.reveal_at(TextPoint::new(line, column));
    }

    fn can_close(&self) -> Result<(), retrowork_platform::CloseError> {
        if let Some((name, _)) = &*self.pending.borrow() {
            return Err(retrowork_platform::CloseError::Blocked((*name).into()));
        }
        (self.editing()).map_or(Ok(()), |session| session.can_close())
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let event = match event {
            ViewEvent::Reveal(point) => {
                self.go_to(point);
                return Ok(());
            }
            ViewEvent::Jump(point) => {
                self.shared.history.jumped(cx.shell, point, false);
                if let Some(point) = point {
                    self.go_to(point);
                }
                return Ok(());
            }
            ViewEvent::InputAction { action, .. } => {
                if action == TRY_AGAIN {
                    return commands::reload(cx);
                }
                let file =
                    (cx.shell.document(self.id)).and_then(|document| document.backing_file());
                if let Some(file) = file.map(Path::to_owned) {
                    cx.shell.ask_desktop(DesktopRequest::Open(file));
                }
                return Ok(());
            }
            ViewEvent::Native(event) => event,
            _ => return Ok(()),
        };
        if let Some(crate::window::SearchJump(point)) = event.get::<crate::window::SearchJump>() {
            self.shared.history.jumped(cx.shell, Some(*point), true);
            self.go_to(*point);
        } else if let Some(crate::window::Look(point)) = event.get::<crate::window::Look>() {
            self.shared.history.looked(cx.shell, *point);
            self.go_to(*point);
        } else if event.get::<crate::window::OpenFile>().is_some() {
            self.shared.history.jumped(cx.shell, None, false);
            self.reveal_at(self.cursor().unwrap_or_default());
        } else if event.get::<Reload>().is_some() {
            self.reload(cx)?;
        } else if let Some(FilesChanged(files)) = event.get::<FilesChanged>() {
            let is_mine = |path: &PathBuf| files.contains(path);
            if self.watched.borrow().as_ref().is_some_and(is_mine) {
                self.look(cx.shell);
            }
        } else if event.get::<ConfigFileSaved>().is_some() {
            if let Some(path) = self.path() {
                self.read_config(path);
            }
        } else if let Some(event) = event.get::<SaveAs>() {
            self.save_as(event, cx)
                .inspect_err(|error| *self.hint.borrow_mut() = error.to_string())?;
        } else if let Some(event) = event.get::<SourceEvent>() {
            match event {
                SourceEvent::Edited(text) => {
                    self.edit_source(cx.shell, |session| session.edit(text.clone()));
                }
                SourceEvent::Save
                | SourceEvent::SaveDocument { .. }
                | SourceEvent::SaveForLaunch { .. } => self.save(event, cx)?,
                SourceEvent::Recover(text) => {
                    *self.recovered.borrow_mut() = Some(text.clone());
                    self.apply_recovery(cx.shell);
                }
            }
        }
        Ok(())
    }

    fn source_edits(
        &self,
        edits: &[retrowork_platform::document_session::SourceEdit],
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.edit_source(cx.shell, |session| session.edit_ranges(edits));
        Ok(())
    }
}
