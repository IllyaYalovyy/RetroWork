//! Language assistance on request: completion, signature help,
//! documentation, rename and code actions.
//!
//! Assistance actions run from commands on the active document. The import
//! probe only determines whether the Organize Imports command can be offered.
//! Changes to the text still require a user command.
//! Code actions and edits to multiple files or closed files require
//! confirmation. Undo Language Edit takes a change back across all its files.

mod completion;

use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    ops,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use lsp_types::{
    CodeActionContext, CodeActionKind, CodeActionParams, CodeActionTriggerKind,
    Diagnostic as ProtocolDiagnostic, DiagnosticSeverity, HoverParams, Position, Range,
    RenameParams, SignatureHelpContext, SignatureHelpParams, SignatureHelpTriggerKind,
    TextDocumentIdentifier, TextDocumentPositionParams,
    request::{
        CodeActionRequest, Completion, HoverRequest, Rename, Request as _, SignatureHelpRequest,
    },
};
use retrowork_platform::{
    CommandContext, CommandError, DocumentId, DocumentObserver as _, FocusTarget, InputModel,
    ModuleResource, Severity, Shell, SourceChoiceEvent, SourceChoices, TextPoint, TreeModel,
    TreeNode, ViewContent, ViewEvent, ViewId, ViewProvider,
    document_session::{Diagnostic, DocumentSession},
    task::Cancellation,
    workspace_edit::{self, DiskCompletion, PreviewDecision, PublishedFiles, WorkspaceEdit},
};
use serde_json::Value;

use crate::{
    LanguageServers, RequestError, RequestHandle, VIEW_ASSIST, answers,
    answers::{Choice, Choices},
    edits::{DiskSnapshot, EditError, Known, Operation},
    found::file_name,
    navigation::{active_session, available},
    servers::OrganizeImports,
    text::{self, Encoding},
};

/// What the user asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Complete,
    Signature,
    Documentation,
    Rename,
    CodeActions,
    OrganizeImports,
}

impl Action {
    /// The command's title, for menus and messages.
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Complete => "Complete",
            Self::Signature => "Signature Help",
            Self::Documentation => "Show Documentation",
            Self::Rename => "Rename Symbol",
            Self::CodeActions => "Code Actions",
            Self::OrganizeImports => "Organize Imports",
        }
    }

    fn needs_editable_source(self) -> bool {
        matches!(
            self,
            Self::Complete | Self::Rename | Self::CodeActions | Self::OrganizeImports
        )
    }

    fn method(self) -> &'static str {
        match self {
            Self::Complete => Completion::METHOD,
            Self::Signature => SignatureHelpRequest::METHOD,
            Self::Documentation => HoverRequest::METHOD,
            Self::Rename => Rename::METHOD,
            Self::CodeActions | Self::OrganizeImports => CodeActionRequest::METHOD,
        }
    }

    /// Encodes the request for the captured editor position and revision.
    fn params(
        self,
        document: TextDocumentIdentifier,
        spot: &Spot,
        session: &DocumentSession,
        name: &str,
    ) -> Value {
        let text = session.text();
        let position = |point| text::position(&text, point, spot.encoding);
        let at = TextDocumentPositionParams {
            text_document: document.clone(),
            position: position(spot.point),
        };
        let value = match self {
            Self::Complete => unreachable!("completion builds its own parameters"),
            Self::Signature => serde_json::to_value(SignatureHelpParams {
                text_document_position_params: at,
                context: Some(SignatureHelpContext {
                    trigger_kind: SignatureHelpTriggerKind::INVOKED,
                    trigger_character: None,
                    is_retrigger: false,
                    active_signature_help: None,
                }),
                work_done_progress_params: Default::default(),
            }),
            Self::Documentation => serde_json::to_value(HoverParams {
                text_document_position_params: at,
                work_done_progress_params: Default::default(),
            }),
            Self::Rename => serde_json::to_value(RenameParams {
                text_document_position: at,
                new_name: name.to_owned(),
                work_done_progress_params: Default::default(),
            }),
            Self::CodeActions | Self::OrganizeImports => {
                let organize = self == Self::OrganizeImports;
                let range = match (organize, &spot.selection) {
                    (true, _) => Range::new(
                        Position::default(),
                        text::position_at(&text, text.len(), spot.encoding),
                    ),
                    (false, Some(bytes)) => Range::new(
                        text::position_at(&text, bytes.start, spot.encoding),
                        text::position_at(&text, bytes.end, spot.encoding),
                    ),
                    (false, None) => Range::new(at.position, at.position),
                };
                let point = |position| text::point(Some(&text), position, spot.encoding);
                let selection = point(range.start)..point(range.end);
                serde_json::to_value(CodeActionParams {
                    text_document: document,
                    range,
                    context: CodeActionContext {
                        diagnostics: if organize {
                            Vec::new()
                        } else {
                            diagnostics_in(&session.diagnostics(), selection, position)
                        },
                        only: organize.then(|| vec![CodeActionKind::SOURCE_ORGANIZE_IMPORTS]),
                        trigger_kind: Some(CodeActionTriggerKind::INVOKED),
                    },
                    work_done_progress_params: Default::default(),
                    partial_result_params: Default::default(),
                })
            }
        };
        value.expect("protocol parameters serialize")
    }

    /// Describes what was found for `word`, which may be empty.
    fn summary(self, count: usize, word: &str) -> String {
        let subject = |relation: &str| match word {
            "" => String::new(),
            word => format!("{relation} `{word}`"),
        };
        let (one, many, relation) = match self {
            Self::Complete => ("completion", "completions", " for"),
            Self::CodeActions => ("code action", "code actions", " at"),
            Self::OrganizeImports => ("organize-imports action", "organize-imports actions", ""),
            Self::Signature => return found_or_none(count, "Signature help", &subject(" for")),
            Self::Documentation => {
                return found_or_none(count, "Documentation", &subject(" for"));
            }
            Self::Rename => return format!("Renamed{}", subject("")),
        };
        match count {
            0 => format!("No {many}{}", subject(relation)),
            1 => format!("1 {one}{}", subject(relation)),
            count => format!("{count} {many}{}", subject(relation)),
        }
    }
}

pub(crate) fn is_organize_imports(kind: &str) -> bool {
    let family = CodeActionKind::SOURCE_ORGANIZE_IMPORTS;
    kind.strip_prefix(family.as_str())
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('.'))
}

/// `what` and `subject`, or that there is no `what`.
fn found_or_none(lines: usize, what: &str, subject: &str) -> String {
    match lines {
        0 => format!("No {}{subject}", what.to_lowercase()),
        _ => format!("{what}{subject}"),
    }
}

/// Where the user asked in a document at a particular revision.
#[derive(Clone, Debug)]
struct Spot {
    document: DocumentId,
    path: PathBuf,
    revision: u64,
    point: TextPoint,
    selection: Option<ops::Range<usize>>,
    encoding: Encoding,
}

impl Spot {
    fn active(shell: &Shell) -> Result<(Self, DocumentSession), CommandError> {
        let (document, session) = active_session(shell)?;
        let spot = Self {
            document,
            path: session.path(),
            revision: session.revision(),
            point: session.cursor(),
            selection: session.selection(),
            encoding: Encoding::default(),
        };
        Ok((spot, session))
    }

    /// Finds the session only while it still represents the captured text.
    fn session(&self, shell: &Shell) -> Option<DocumentSession> {
        shell
            .document(self.document)?
            .provider
            .analysis_session()
            .filter(|session| session.revision() == self.revision && session.path() == self.path)
    }
}

/// A request that was sent, and what the server had when it was sent.
#[derive(Clone)]
struct Asked {
    action: Action,
    spot: Spot,
    known: Known,
    disk: Arc<DiskSnapshot>,
    generation: u64,
    synchronized: BTreeSet<PathBuf>,
    /// The word at the cursor, for messages.
    word: String,
}

/// What the Assistance view shows.
#[derive(Default)]
struct Shown {
    /// One line describing what is listed; empty before the first request.
    summary: String,
    lines: Vec<String>,
    choices: Vec<Choice>,
    selected: Option<String>,
    /// Where choices were asked for, so that picking one can be checked.
    asked: Option<Asked>,
    /// A rename waiting for its new name.
    rename: Option<Spot>,
    preview: Option<Preview>,
}

struct Preview {
    edit: WorkspaceEdit,
    applied_summary: String,
    created: Option<Created>,
}

/// The only source file that a code action creates. It opens once it is
/// written, and Undo Language Edit closes it again.
struct Created {
    path: PathBuf,
    /// The document that the action was asked for in.
    origin: DocumentId,
}

/// The document revision and server analysis for which a probe is valid.
#[derive(Clone, PartialEq, Eq)]
struct ImportTarget {
    document: DocumentId,
    path: PathBuf,
    revision: u64,
    generation: u64,
    analysis_cycle: u64,
}

impl ImportTarget {
    fn new(
        document: DocumentId,
        session: &DocumentSession,
        generation: u64,
        analysis_cycle: u64,
    ) -> Self {
        Self {
            document,
            path: session.path(),
            revision: session.revision(),
            generation,
            analysis_cycle,
        }
    }
}

enum ImportProbe {
    Pending(RequestHandle),
    Known(bool),
    Retry(Instant),
}

/// The assistance of the application and the edit that can be undone.
pub(crate) struct Assist {
    servers: Rc<LanguageServers>,
    pending: RefCell<Option<RequestHandle>>,
    completion: RefCell<completion::CompletionState>,
    presentation: Cell<u64>,
    imports: Rc<RefCell<Option<(ImportTarget, ImportProbe)>>>,
    shown: RefCell<Shown>,
    last_edit: RefCell<Option<Preview>>,
    snapshot: RefCell<Option<Cancellation>>,
    disk_task: RefCell<Option<Preview>>,
    worker: RefCell<Option<thread::JoinHandle<()>>>,
}

impl Assist {
    pub(crate) fn new(servers: Rc<LanguageServers>) -> Self {
        Self {
            servers,
            pending: RefCell::default(),
            completion: RefCell::default(),
            presentation: Cell::default(),
            imports: Rc::default(),
            shown: RefCell::default(),
            last_edit: RefCell::default(),
            snapshot: RefCell::default(),
            disk_task: RefCell::default(),
            worker: RefCell::default(),
        }
    }

    /// Why assistance cannot be asked for now, for command availability.
    pub(crate) fn available(&self, shell: &Shell, action: Action) -> Result<(), String> {
        self.idle()?;
        if action.needs_editable_source()
            && active_session(shell).is_ok_and(|(_, session)| session.is_read_only())
        {
            return Err("Dependency source is read-only".into());
        }
        available(&self.servers, shell, action.method())?;
        if action == Action::OrganizeImports {
            let (id, session) = active_session(shell).map_err(|error| error.to_string())?;
            match self.servers.organize_imports(id) {
                OrganizeImports::Supported => {}
                OrganizeImports::Unspecified {
                    generation,
                    analysis_cycle,
                    ..
                } => {
                    let target = ImportTarget::new(id, &session, generation, analysis_cycle);
                    if !matches!(&*self.imports.borrow(), Some((key, ImportProbe::Known(true))) if *key == target)
                    {
                        return Err(
                            "No Organize Imports action is available for this revision".into()
                        );
                    }
                }
                OrganizeImports::Unsupported => {
                    return Err("The language server does not support Organize Imports".into());
                }
            }
        }
        Ok(())
    }

    fn idle(&self) -> Result<(), String> {
        if self.disk_task.borrow().is_some() {
            Err("A language edit is still running".into())
        } else {
            Ok(())
        }
    }

    /// Runs `action` in the active document. Rename first
    /// asks for the new name in the view.
    pub(crate) fn run(
        self: &Rc<Self>,
        action: Action,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (spot, session) = Spot::active(cx.shell)?;
        if action.needs_editable_source() && session.is_read_only() {
            return Err(CommandError::failed("Dependency source is read-only"));
        }
        self.dismiss_completion(cx.shell);
        if action == Action::Complete {
            return self.start_completion(spot, cx);
        }
        if action == Action::CodeActions {
            let result = self.ask(action, spot.clone(), "", cx);
            if result.is_ok() {
                self.publish_choices(action, &spot, Vec::new(), None, cx.shell);
                follow_editor(cx.shell);
                cx.shell.request_focus(FocusTarget::DocumentEditor);
            }
            return result;
        }
        if action != Action::Rename {
            return self.ask(action, spot, "", cx);
        }
        let word = text::word_at(&session.text(), spot.point);
        if word.is_empty() {
            return Err(CommandError::failed(
                "Rename Symbol: put the cursor in a name first",
            ));
        }
        self.withdraw();
        *self.shown.borrow_mut() = Shown {
            summary: format!("Rename `{word}`: type the new name below and press Enter"),
            rename: Some(spot),
            ..Shown::default()
        };
        cx.shell.show_view(ViewId::literal(VIEW_ASSIST));
        cx.shell
            .request_focus(FocusTarget::ViewInput(ViewId::literal(VIEW_ASSIST)));
        cx.shell.set_status(format!(
            "Rename `{word}`: enter the new name in the Assistance view"
        ));
        Ok(())
    }

    /// Withdraws the request still waiting for an answer.
    fn withdraw(&self) {
        self.cancel_requests();
        let mut shown = self.shown.borrow_mut();
        shown.preview = None;
        shown.asked = None;
    }

    fn cancel_requests(&self) {
        if let Some(snapshot) = self.snapshot.take() {
            snapshot.cancel();
        }
        if let Some(previous) = self.pending.take() {
            self.servers.cancel(&previous);
        }
    }

    /// Sends the request for `action` at `spot`. The answer arrives later and
    /// is dropped if the document changed in between.
    fn ask(
        self: &Rc<Self>,
        action: Action,
        spot: Spot,
        name: &str,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.withdraw();
        if matches!(
            action,
            Action::Rename | Action::CodeActions | Action::OrganizeImports
        ) && let Some(root) = self.servers.root(spot.document)
        {
            let cancellation = Cancellation::default();
            let worker = cancellation.clone();
            let inbox = cx.services.inbox();
            let name = name.to_owned();
            let status = format!("{}: reading the workspace…", action.title());
            thread::Builder::new()
                .name("language-edit-baseline".into())
                .spawn(move || {
                    let disk = DiskSnapshot::capture(root, || worker.is_cancelled());
                    if worker.is_cancelled() {
                        return;
                    }
                    let _ = inbox.post_blocking(Box::new(move |cx| {
                        if let Some(assist) = cx.services.get::<Assist>()
                            && !worker.is_cancelled()
                        {
                            assist.snapshot.take();
                            if let Err(error) = assist.send(action, spot, &name, disk, cx) {
                                if action == Action::CodeActions {
                                    cx.shell.set_source_choices(None);
                                }
                                report(cx.shell, action, &error);
                            }
                        }
                    }));
                })
                .map_err(|error| CommandError::failed(format!("{status} {error}")))?;
            *self.snapshot.borrow_mut() = Some(cancellation);
            cx.shell.set_status(status);
            return Ok(());
        }
        self.send(action, spot, name, DiskSnapshot::default(), cx)
    }

    fn send(
        self: &Rc<Self>,
        action: Action,
        spot: Spot,
        name: &str,
        disk: DiskSnapshot,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let title = action.title();
        let (asked, session) = self.capture(action, spot, disk, cx.shell)?;
        let status = format!("{title}: asking about `{}`…", asked.word);
        let this = Rc::clone(self);
        let requested_name = name.to_owned();
        let request_spot = asked.spot.clone();
        let handle = (self.servers)
            .request_synced(
                cx.shell,
                asked.spot.document,
                action.method(),
                |identifier| action.params(identifier, &request_spot, &session, name),
                move |result, cx| {
                    if action == Action::Rename {
                        this.rename_reply(asked, Some(&requested_name), result, cx);
                    } else {
                        this.reply(action, asked, result, cx);
                    }
                },
            )
            .map_err(|error| CommandError::failed(format!("{title}: {error}")))?;
        *self.pending.borrow_mut() = Some(handle);
        cx.shell.set_status(status);
        Ok(())
    }

    /// Synchronizes the open buffers and records the server's edit baseline.
    fn capture(
        &self,
        action: Action,
        mut spot: Spot,
        disk: DiskSnapshot,
        shell: &Shell,
    ) -> Result<(Asked, DocumentSession), CommandError> {
        let title = action.title();
        let session = spot
            .session(shell)
            .ok_or_else(|| CommandError::failed(format!("{title}: the text changed; ask again")))?;
        let text = session.text();
        // Bring the server up to date first, so what it knows is what is recorded.
        self.servers.documents_changed(shell);
        spot.encoding = self.servers.encoding(spot.document);
        let word_point = match (action, &spot.selection) {
            (Action::CodeActions, Some(bytes)) => {
                let start = text.floor_char_boundary(bytes.start.min(text.len()));
                text::point_at(&text, start)
            }
            _ => spot.point,
        };
        let asked = Asked {
            action,
            known: self.servers.known(shell, spot.document),
            disk: Arc::new(disk),
            generation: self.servers.generation(spot.document).unwrap_or_default(),
            synchronized: BTreeSet::new(),
            word: text::word_at(&text, word_point),
            spot,
        };
        Ok((asked, session))
    }

    /// Uses the first answer only to find closed targets. The second answer
    /// supplies the edit, while the exact target text is open on the same server.
    fn retry(
        self: &Rc<Self>,
        mut asked: Asked,
        action: Action,
        name: &str,
        choice: Option<Choice>,
        files: &[Operation],
        cx: &mut CommandContext<'_>,
    ) -> Result<bool, CommandError> {
        let fail = |error: &dyn std::fmt::Display| CommandError::failed(error.to_string());
        if self.servers.generation(asked.spot.document) != Some(asked.generation) {
            return Err(fail(&RequestError::Outdated));
        }
        let overlay = asked
            .disk
            .overlays(cx.shell, files)
            .map_err(|error| fail(&error))?;
        if overlay.is_empty() {
            return Ok(false);
        }
        if let Some(choice) = &choice
            && choice.ambiguous
        {
            return Err(CommandError::failed(format!(
                "The server offered more than one `{}` action of the same kind",
                choice.label
            )));
        }
        let session = asked
            .spot
            .session(cx.shell)
            .ok_or_else(|| fail(&RequestError::Outdated))?;
        asked
            .synchronized
            .extend(overlay.iter().map(|(path, _)| path.clone()));
        self.servers.documents_changed(cx.shell);
        let this = Rc::clone(self);
        let request_spot = asked.spot.clone();
        let handle = self
            .servers
            .request_with_overlay(
                cx.shell,
                (asked.spot.document, action.method()),
                Some((asked.generation, overlay)),
                |identifier| action.params(identifier, &request_spot, &session, name),
                move |result, cx| {
                    this.pending.take();
                    if let Some(choice) = choice {
                        follow_editor(cx.shell);
                        let shown = result
                            .map_err(|error| error.to_string())
                            .and_then(|answer| answers::retried_code_action(answer.value, &choice))
                            .and_then(|found| {
                                this.offer_choice(&asked, &found, cx)
                                    .map_err(|error| error.to_string())
                            });
                        if let Err(error) = shown {
                            report(cx.shell, action, &error);
                        }
                    } else {
                        this.rename_reply(asked, None, result, cx);
                    }
                },
            )
            .map_err(|error| fail(&error))?;
        *self.pending.borrow_mut() = Some(handle);
        cx.shell.set_status(format!(
            "{}: asking about synchronized files…",
            action.title()
        ));
        Ok(true)
    }

    fn rename_reply(
        self: &Rc<Self>,
        asked: Asked,
        discovery_name: Option<&str>,
        result: Result<crate::servers::Answered, RequestError>,
        cx: &mut CommandContext<'_>,
    ) {
        self.pending.take();
        let result = (|| {
            let answer = result.map_err(|error| error.to_string())?;
            let incomplete = || {
                answer
                    .loading
                    .clone()
                    .map(|name| RequestError::Loading(name).to_string())
            };
            let files = answers::rename(answer.value)?.ok_or_else(|| {
                incomplete().unwrap_or_else(|| "there is nothing to rename here".into())
            })?;
            if let Some(name) = discovery_name
                && self
                    .retry(asked.clone(), Action::Rename, name, None, &files, cx)
                    .map_err(|error| error.to_string())?
            {
                return Ok(None);
            }
            let plan = self
                .plan(&asked, &files, cx.shell)
                .map_err(|error| error.to_string())?;
            if plan.is_empty()
                && let Some(message) = incomplete()
            {
                return Err(message);
            }
            let word = asked.word;
            let summary = match plan.len() {
                0 => format!("Renaming `{word}` changed nothing"),
                changed => format!(
                    "{} in {}",
                    Action::Rename.summary(0, &word),
                    files_text(changed)
                ),
            };
            self.offer(plan, summary, false, cx.shell)
                .map(Some)
                .map_err(|error| error.to_string())
        })();
        match result {
            Ok(Some(shown)) => self.show(shown, cx.shell),
            Ok(None) => {}
            Err(error) => report(cx.shell, Action::Rename, &error),
        }
    }

    fn reply(
        self: &Rc<Self>,
        action: Action,
        asked: Asked,
        result: Result<crate::servers::Answered, RequestError>,
        cx: &mut CommandContext<'_>,
    ) {
        self.pending.take();
        let code_actions = action == Action::CodeActions;
        let shown = result
            .map_err(|error| error.to_string())
            .and_then(|answer| self.present(action, asked, answer, cx.shell));
        if code_actions {
            cx.shell.set_source_choices(None);
        }
        match shown {
            Ok(mut shown) if action == Action::OrganizeImports && shown.choices.len() == 1 => {
                let choice = shown.choices.pop().expect("one action");
                let asked = shown.asked.expect("actions have a request");
                if let Err(error) = self.apply_choice(choice, asked, cx) {
                    report(cx.shell, action, &error);
                }
            }
            Ok(shown) if code_actions => {
                let asked = shown.asked.as_ref().expect("actions have a request");
                let rows: Vec<_> = shown
                    .choices
                    .iter()
                    .map(|choice| choice.label.clone())
                    .collect();
                if !rows.is_empty() {
                    self.publish_choices(action, &asked.spot, rows, Some(0), cx.shell);
                }
                cx.shell.set_status(&shown.summary);
                *self.shown.borrow_mut() = shown;
            }
            Ok(shown) => self.show(shown, cx.shell),
            Err(error) => report(cx.shell, action, &error),
        }
    }

    /// Publishes choices tied to the captured editor state, with a fresh row identity.
    fn publish_choices(
        &self,
        action: Action,
        spot: &Spot,
        rows: Vec<String>,
        selected: Option<usize>,
        shell: &mut Shell,
    ) -> u64 {
        let presentation = self.presentation.get() + 1;
        self.presentation.set(presentation);
        shell.set_source_choices(Some(SourceChoices {
            title: if action == Action::Complete {
                "Completion"
            } else {
                action.title()
            },
            owner: ViewId::literal(VIEW_ASSIST),
            document: spot.document,
            revision: spot.revision,
            point: spot.point,
            selection: spot.selection.clone().filter(|range| !range.is_empty()),
            presentation,
            rows,
            selected,
            applying: false,
        }));
        presentation
    }

    fn current_choices(shell: &Shell, id: u64, spot: &Spot) -> bool {
        shell.source_choices().is_some_and(|list| {
            list.presentation == id
                && list.owner.as_str() == VIEW_ASSIST
                && active_session(shell).is_ok_and(|(document, session)| {
                    list.matches_session(document, &session) && session.path() == spot.path
                })
        })
    }

    /// Dispatches keyboard and pointer input to the current source list.
    fn source_choice_event(
        self: &Rc<Self>,
        event: SourceChoiceEvent,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let Some(list) = cx
            .shell
            .source_choices()
            .filter(|list| list.owner.as_str() == VIEW_ASSIST)
        else {
            return Ok(());
        };
        let completion = self.completion.borrow().is_active();
        match event {
            SourceChoiceEvent::Move(down) => {
                if let Some(index) = list.selected {
                    let selected = if down {
                        (index + 1).min(list.rows.len() - 1)
                    } else {
                        index.saturating_sub(1)
                    };
                    let mut list = cx.shell.take_source_choices().expect("choices are shown");
                    list.selected = Some(selected);
                    cx.shell.set_source_choices(Some(list));
                }
            }
            SourceChoiceEvent::Refresh if completion => return self.refresh_completion(cx),
            SourceChoiceEvent::Dismiss | SourceChoiceEvent::Refresh => {
                self.dismiss_completion(cx.shell);
                if !completion {
                    self.withdraw();
                    cx.shell.set_status("Code Actions dismissed");
                }
            }
            SourceChoiceEvent::Accept { presentation, row } if completion => {
                return self.accept_completion(presentation, row, cx);
            }
            SourceChoiceEvent::Accept { presentation, row } => {
                let spot = self
                    .shown
                    .borrow()
                    .asked
                    .as_ref()
                    .map(|asked| asked.spot.clone());
                if row < list.rows.len()
                    && spot.is_some_and(|spot| Self::current_choices(cx.shell, presentation, &spot))
                {
                    self.idle().map_err(CommandError::failed)?;
                    cx.shell.set_source_choices(None);
                    return self.choose(row, cx);
                }
            }
        }
        Ok(())
    }

    fn show(&self, shown: Shown, shell: &mut Shell) {
        shell.set_status(&shown.summary);
        *self.shown.borrow_mut() = shown;
        shell.show_view(ViewId::literal(VIEW_ASSIST));
    }

    /// What to show for documentation, signature help or proposed actions.
    fn present(
        &self,
        action: Action,
        asked: Asked,
        answer: crate::servers::Answered,
        shell: &mut Shell,
    ) -> Result<Shown, String> {
        let crate::servers::Answered { value, loading } = answer;
        let incomplete = || {
            loading
                .clone()
                .map(|name| RequestError::Loading(name).to_string())
        };
        let word = asked.word.clone();
        let spot = &asked.spot;
        let mut shown = Shown::default();
        let count = match action {
            Action::Documentation => {
                shown.lines = answers::documentation(value)?;
                shown.lines.len()
            }
            Action::Signature => {
                shown.lines = answers::signatures(value)?;
                shown.lines.len()
            }
            Action::CodeActions | Action::OrganizeImports => {
                let current = if action == Action::CodeActions {
                    shell
                        .source_choices()
                        .is_some_and(|list| Self::current_choices(shell, list.presentation, spot))
                } else {
                    spot.session(shell).is_some()
                };
                if !current || self.servers.generation(spot.document) != Some(asked.generation) {
                    return Err(RequestError::Outdated.to_string());
                }
                let Choices { choices, hidden } = answers::code_actions(value, |kind| {
                    action != Action::OrganizeImports || is_organize_imports(kind)
                })?;
                shown.choices = choices;
                let count = shown.choices.len();
                if count == 0
                    && let Some(message) = incomplete()
                {
                    return Err(message);
                }
                shown.summary = action.summary(count, &word);
                if hidden > 0 {
                    shown
                        .summary
                        .push_str(&format!(" ({hidden} more require unsupported operations)"));
                }
                shown.asked = Some(asked);
                return Ok(shown);
            }
            Action::Complete | Action::Rename => unreachable!("separate reply handler"),
        };
        if count == 0
            && let Some(message) = incomplete()
        {
            return Err(message);
        }
        shown.summary = action.summary(count, &word);
        Ok(shown)
    }

    fn plan(
        &self,
        asked: &Asked,
        operations: &[Operation],
        shell: &Shell,
    ) -> Result<WorkspaceEdit, EditError> {
        crate::edits::plan(
            shell,
            &asked.known,
            &asked.disk,
            &asked.synchronized,
            asked.spot.encoding,
            operations,
        )
    }

    /// Confirms code actions and workspace changes through the same preview.
    fn offer(
        &self,
        mut edit: WorkspaceEdit,
        applied_summary: String,
        preview: bool,
        shell: &mut Shell,
    ) -> Result<Shown, EditError> {
        if edit.needs_preview() || (preview && !edit.is_empty()) {
            return Ok(Shown {
                summary: format!("Review changes to {}", files_text(edit.len())),
                preview: Some(Preview {
                    edit,
                    applied_summary,
                    created: None,
                }),
                ..Shown::default()
            });
        }
        if !edit.is_empty() {
            edit.apply(shell)?;
            *self.last_edit.borrow_mut() = Some(Preview {
                edit,
                applied_summary: applied_summary.clone(),
                created: None,
            });
        }
        Ok(Shown {
            summary: applied_summary,
            ..Shown::default()
        })
    }

    fn confirm(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.idle().map_err(CommandError::failed)?;
        let Some(mut preview) = self.shown.borrow_mut().preview.take() else {
            return Ok(());
        };
        follow_editor(cx.shell);
        if preview.edit.has_disk_changes() {
            return self.start_disk(preview, true, cx);
        }
        if let Err(error) = preview.edit.apply(cx.shell) {
            self.shown.borrow_mut().preview = Some(preview);
            return Err(CommandError::failed(format!(
                "Cannot apply the language edit: {error}"
            )));
        }
        self.record_applied(preview, cx.shell);
        Ok(())
    }

    fn record_applied(&self, preview: Preview, shell: &mut Shell) {
        self.shown
            .borrow_mut()
            .summary
            .clone_from(&preview.applied_summary);
        if let Some(created) = &preview.created {
            // Naming a place gives the editor the keyboard once the file loads.
            retrowork_editor::open_source(shell, &created.path, TextPoint::default());
        }
        *self.last_edit.borrow_mut() = Some(preview);
        shell.set_status(&self.shown.borrow().summary);
        shell.request_focus(FocusTarget::DocumentEditor);
    }

    fn start_disk(
        &self,
        preview: Preview,
        forward: bool,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let start = preview
            .edit
            .prepare(cx.shell, forward)
            .map_err(|error| error.to_string())
            .and_then(|job| {
                job.spawn(
                    cx.services.inbox(),
                    move |cx, published| {
                        let assist = cx.services.get::<Assist>()?;
                        let mut running = assist.disk_task.borrow_mut();
                        Some(commit(running.as_mut()?, forward, published, cx.shell))
                    },
                    move |result, cx| {
                        if let Some(assist) = cx.services.get::<Assist>() {
                            assist.finish_disk(result, forward, cx.shell);
                        }
                    },
                )
                .map_err(|error| error.to_string())
            });
        match start {
            Ok(worker) => {
                self.cancel_requests();
                *self.disk_task.borrow_mut() = Some(preview);
                *self.worker.borrow_mut() = Some(worker);
                cx.shell.set_status(if forward {
                    "Applying language edit…"
                } else {
                    "Undoing language edit…"
                });
                Ok(())
            }
            Err(error) => {
                self.keep_for_retry(preview, forward);
                Err(transition_error(forward, &error))
            }
        }
    }

    fn finish_disk(&self, result: DiskCompletion, forward: bool, shell: &mut Shell) {
        self.worker.take();
        let Some(mut preview) = self.disk_task.take() else {
            return;
        };
        follow_editor(shell);
        match preview.edit.finish(result, shell) {
            Ok(_) if forward => self.record_applied(preview, shell),
            Ok(changed) => self.record_undone(changed, &preview.applied_summary, shell),
            Err(error) => {
                self.keep_for_retry(preview, forward);
                let message = transition_error(forward, &error.to_string()).to_string();
                shell
                    .output()
                    .append(&message, retrowork_platform::Tone::Warning);
                shell.set_status(message);
            }
        }
    }

    fn record_undone(&self, changed: usize, applied_summary: &str, shell: &mut Shell) {
        let message = format!("Undid the language edit in {}", files_text(changed));
        let mut shown = self.shown.borrow_mut();
        if shown.summary == applied_summary {
            shown.summary.clone_from(&message);
        }
        shell.set_status(message);
    }

    fn keep_for_retry(&self, preview: Preview, forward: bool) {
        if forward {
            self.shown.borrow_mut().preview = Some(preview);
        } else {
            *self.last_edit.borrow_mut() = Some(preview);
        }
    }

    fn cancel_preview(&self, shell: &mut Shell) {
        let mut shown = self.shown.borrow_mut();
        if shown.preview.take().is_some() {
            shown.summary = "Language edit cancelled".into();
            shell.set_status(&shown.summary);
            follow_editor(shell);
            shell.request_focus(FocusTarget::DocumentEditor);
        }
    }

    /// Applies the choice `index` of the listed ones, if the document it was
    /// offered for is still the active one: typing continues in the document
    /// that was changed.
    fn choose(
        self: &Rc<Self>,
        index: usize,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (choice, asked) = {
            let shown = self.shown.borrow();
            (shown.choices.get(index).cloned(), shown.asked.clone())
        };
        let (Some(choice), Some(asked)) = (choice, asked) else {
            return Ok(());
        };
        self.apply_choice(choice, asked, cx)
    }

    fn apply_choice(
        self: &Rc<Self>,
        choice: Choice,
        asked: Asked,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let not_applied = |reason: &dyn std::fmt::Display| {
            CommandError::failed(format!("`{}` was not applied: {reason}", choice.label))
        };
        follow_editor(cx.shell);
        if cx.shell.active_document().map(|document| document.id) != Some(asked.spot.document) {
            return Err(not_applied(&format!(
                "it was offered for {}; ask again in this document",
                file_name(&asked.spot.path)
            )));
        }
        self.cancel_requests();
        if !matches!(choice.files.as_slice(), [Operation::Edit(file)] if file.path == asked.spot.path)
            && self.retry(
                asked.clone(),
                if asked.action == Action::OrganizeImports {
                    asked.action
                } else {
                    Action::CodeActions
                },
                "",
                Some(choice.clone()),
                &choice.files,
                cx,
            )?
        {
            return Ok(());
        }
        self.offer_choice(&asked, &choice, cx)
    }

    fn offer_choice(
        &self,
        asked: &Asked,
        choice: &Choice,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let not_applied = |reason: &dyn std::fmt::Display| {
            CommandError::failed(format!("`{}` was not applied: {reason}", choice.label))
        };
        if cx.shell.active_document().map(|document| document.id) != Some(asked.spot.document)
            || asked.spot.session(cx.shell).is_none()
            || self.servers.generation(asked.spot.document) != Some(asked.generation)
        {
            return Err(not_applied(&RequestError::Outdated));
        }
        let plan = self
            .plan(asked, &choice.files, cx.shell)
            .map_err(|e| not_applied(&e))?;
        let summary = if plan.is_empty() {
            format!("`{}` changed nothing", choice.label)
        } else {
            format!("Applied `{}` in {}", choice.label, files_text(plan.len()))
        };
        let mut shown = self
            .offer(plan, summary, asked.action == Action::CodeActions, cx.shell)
            .map_err(|e| not_applied(&e))?;
        if let Some(preview) = &mut shown.preview {
            preview.created = self.created_source(&choice.files).map(|path| Created {
                path,
                origin: asked.spot.document,
            });
        }
        cx.shell.set_status(&shown.summary);
        if shown.preview.is_some() {
            self.show(shown, cx.shell);
        } else {
            cx.shell.request_focus(FocusTarget::DocumentEditor);
        }
        Ok(())
    }

    /// The source file that `files` create, unless another file is new too.
    fn created_source(&self, files: &[Operation]) -> Option<PathBuf> {
        let mut new = files
            .iter()
            .filter(|operation| matches!(operation, Operation::Create(_) | Operation::Rename(..)));
        match (new.next(), new.next()) {
            (Some(Operation::Create(path)), None)
                if self.servers.handles_extension(path).is_some() =>
            {
                Some(path.clone())
            }
            _ => None,
        }
    }

    /// Asks the server to rename the symbol where Rename Symbol was run.
    fn rename_to(
        self: &Rc<Self>,
        name: &str,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let name = name.trim();
        let Some(spot) = self.shown.borrow().rename.clone() else {
            return Err(CommandError::failed("Run Rename Symbol first"));
        };
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err(CommandError::failed(
                "Rename Symbol: the new name must be one word",
            ));
        }
        self.shown.borrow_mut().rename = None;
        self.ask(Action::Rename, spot, name, cx)
    }

    /// Why the last edit cannot be undone, for command availability.
    pub(crate) fn can_undo(&self) -> Result<(), String> {
        self.idle()?;
        match *self.last_edit.borrow() {
            Some(_) => Ok(()),
            None => Err("No language edit to undo".into()),
        }
    }

    /// Takes the last edit back in every document, or in none.
    pub(crate) fn undo(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.idle().map_err(CommandError::failed)?;
        let applied = self.last_edit.borrow_mut().take();
        let Some(mut applied) = applied else {
            return Err(CommandError::failed("No language edit to undo"));
        };
        follow_editor(cx.shell);
        if applied.edit.has_disk_changes() {
            return self.start_disk(applied, false, cx);
        }
        match applied.edit.undo(cx.shell) {
            Ok(changed) => {
                self.record_undone(changed, &applied.applied_summary, cx.shell);
                Ok(())
            }
            Err(reason) => {
                *self.last_edit.borrow_mut() = Some(applied);
                Err(CommandError::failed(format!(
                    "Cannot undo the language edit: {reason}"
                )))
            }
        }
    }
}

impl retrowork_platform::DocumentObserver for Assist {
    fn documents_changed(&self, shell: &Shell) {
        // The server observer runs first and synchronizes the revision we probe.
        let current = Spot::active(shell).ok().and_then(|(spot, session)| {
            let OrganizeImports::Unspecified {
                generation,
                analysis_cycle,
                loading,
            } = self.servers.organize_imports(spot.document)
            else {
                return None;
            };
            let target = ImportTarget::new(spot.document, &session, generation, analysis_cycle);
            Some((target, spot, session, loading))
        });
        let mut imports = self.imports.borrow_mut();
        if imports
            .as_ref()
            .is_some_and(|(key, _)| current.as_ref().is_none_or(|(target, ..)| key != target))
            && let Some((_, ImportProbe::Pending(request))) = imports.take()
        {
            self.servers.cancel(&request);
        }
        let Some((target, mut spot, session, loading)) = current else {
            return;
        };
        if loading
            || matches!(
                &*imports,
                Some((_, ImportProbe::Pending(_) | ImportProbe::Known(_)))
            )
            || matches!(&*imports, Some((_, ImportProbe::Retry(at))) if *at > Instant::now())
        {
            return;
        }
        let action = Action::OrganizeImports;
        let pending = Rc::downgrade(&self.imports);
        spot.encoding = self.servers.encoding(spot.document);
        let requested = target.clone();
        let reply = self.servers.probe_synced(
            shell,
            spot.document,
            action.method(),
            |identifier| action.params(identifier, &spot, &session, ""),
            move |result, _| {
                let Some(pending) = pending.upgrade() else {
                    return;
                };
                let mut pending = pending.borrow_mut();
                let Some((key, probe @ ImportProbe::Pending(_))) = pending.as_mut() else {
                    return;
                };
                if *key != requested {
                    return;
                }
                *probe = match result {
                    Ok(answer) => match answers::code_actions(answer.value, is_organize_imports) {
                        Ok(choices)
                            if choices.choices.iter().any(|choice| {
                                choice.files.iter().any(|file|
                            matches!(file, Operation::Edit(edit) if !edit.edits.is_empty()))
                            }) =>
                        {
                            ImportProbe::Known(true)
                        }
                        Ok(_) if answer.loading.is_some() => ImportProbe::Retry(Instant::now()),
                        Ok(_) => ImportProbe::Known(false),
                        Err(_) => retry_import_probe(),
                    },
                    Err(_) => retry_import_probe(),
                };
            },
        );
        *imports = Some((
            target,
            reply.map_or_else(|_| retry_import_probe(), ImportProbe::Pending),
        ));
    }
}

/// Backs off on transient failures until a later platform turn.
fn retry_import_probe() -> ImportProbe {
    ImportProbe::Retry(Instant::now() + Duration::from_secs(1))
}

impl ModuleResource for Assist {
    fn shutdown(&self) {
        self.cancel_completion();
        self.withdraw();
        if let Some((_, ImportProbe::Pending(request))) = self.imports.borrow_mut().take() {
            self.servers.cancel(&request);
        }
    }

    fn begin_shutdown(&self) -> Option<retrowork_platform::ShutdownWorker> {
        self.shutdown();
        self.worker.take().map(Into::into)
    }
}

/// Commits the open documents of `running`. Where that closes the current
/// document, the one that the edit was asked for in comes to the front.
fn commit(
    running: &mut Preview,
    forward: bool,
    published: &PublishedFiles,
    shell: &mut Shell,
) -> Result<(), workspace_edit::EditError> {
    let current = shell.active_document().map(|document| document.id);
    let result = running.edit.commit_buffers(shell, forward, published);
    if let Some(Created { origin, .. }) = &running.created
        && current.is_some_and(|id| shell.document(id).is_none())
    {
        shell.activate_open_document(*origin);
        shell.request_focus(FocusTarget::DocumentEditor);
    }
    result
}

/// Makes the navigation views follow the current editor again. Whatever comes
/// of a language edit, a row that the user clicked before it no longer stays.
fn follow_editor(shell: &mut Shell) {
    if let Some(current) = shell.active_document().map(|document| document.id) {
        shell.activate_open_document(current);
    }
}

fn transition_error(forward: bool, reason: &str) -> CommandError {
    let action = if forward { "apply" } else { "undo" };
    CommandError::failed(format!("Cannot {action} the language edit: {reason}"))
}

fn report(shell: &mut Shell, action: Action, error: &dyn std::fmt::Display) {
    let message = format!("{}: {error}", action.title());
    shell
        .output()
        .append(&message, retrowork_platform::Tone::Warning);
    shell.set_status(message);
}

fn files_text(count: usize) -> String {
    match count {
        1 => "1 file".into(),
        count => format!("{count} files"),
    }
}

/// The diagnostics relevant to the requested selection or caret.
fn diagnostics_in(
    diagnostics: &[Diagnostic],
    selection: ops::Range<TextPoint>,
    position: impl Fn(TextPoint) -> Position,
) -> Vec<ProtocolDiagnostic> {
    diagnostics
        .iter()
        .filter(|diagnostic| {
            let (start, end) = (diagnostic.start, diagnostic.end);
            if selection.is_empty() {
                start <= selection.start && selection.start <= end
            } else if start == end {
                selection.contains(&start)
            } else {
                start < selection.end && selection.start < end
            }
        })
        .map(|diagnostic| ProtocolDiagnostic {
            range: Range::new(position(diagnostic.start), position(diagnostic.end)),
            severity: Some(match diagnostic.severity {
                Severity::Error => DiagnosticSeverity::ERROR,
                Severity::Warning => DiagnosticSeverity::WARNING,
                Severity::Note => DiagnosticSeverity::INFORMATION,
            }),
            source: Some(diagnostic.source.clone()),
            message: diagnostic.message.clone(),
            ..ProtocolDiagnostic::default()
        })
        .collect()
}

/// Shows the latest answer; activating a choice applies it, and Enter in the
/// input field submits the new name of a rename.
pub(crate) struct AssistView(pub(crate) Rc<Assist>);

impl ViewProvider for AssistView {
    fn content(&self, _shell: &Shell) -> ViewContent {
        let shown = self.0.shown.borrow();
        if let Some(preview) = &shown.preview {
            return ViewContent::EditPreview(preview.edit.preview());
        }
        let leaf = |id: String, label: String| TreeNode {
            status: None,
            kind: None,
            id,
            label,
            children: Vec::new(),
            is_folder: false,
            expanded: false,
        };
        let lines = (shown.lines.iter().enumerate())
            .map(|(index, line)| leaf(format!("line:{index}"), line.clone()));
        let choices = (shown.choices.iter().enumerate())
            .filter(|_| {
                shown
                    .asked
                    .as_ref()
                    .is_some_and(|asked| asked.action == Action::OrganizeImports)
            })
            .map(|(index, choice)| {
                let label = format!("{}  {}", choice.label, choice.detail);
                leaf(format!("choice:{index}"), label.trim_end().to_owned())
            });
        let roots = if shown.summary.is_empty() {
            Vec::new()
        } else {
            vec![TreeNode {
                status: None,
                kind: None,
                id: "summary".into(),
                label: shown.summary.clone(),
                children: lines.chain(choices).collect(),
                is_folder: true,
                expanded: true,
            }]
        };
        ViewContent::Tree(TreeModel {
            roots,
            selected: shown.selected.clone(),
            empty_hint: "Use the Code menu on a source file.".into(),
            input: shown.rename.is_some().then(|| InputModel {
                revision: 0,
                initial_text: String::new(),
                placeholder: "New name for Rename Symbol, then press Enter".into(),
                clear_on_submit: false,
                actions: Vec::new(),
                caption: None,
            }),
            ..TreeModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::Native(ref value) if let Some(event) = value.get::<SourceChoiceEvent>() => {
                self.0.source_choice_event(event.clone(), cx)
            }
            ViewEvent::Native(value) => match value.get::<PreviewDecision>() {
                Some(PreviewDecision::Apply) => self.0.confirm(cx),
                Some(PreviewDecision::Cancel) => {
                    self.0.idle().map_err(CommandError::failed)?;
                    self.0.cancel_preview(cx.shell);
                    Ok(())
                }
                None => Ok(()),
            },
            ViewEvent::TreeSelect(id) => {
                self.0.shown.borrow_mut().selected = Some(id);
                Ok(())
            }
            ViewEvent::TreeActivate(id) => {
                self.0.idle().map_err(CommandError::failed)?;
                self.0.shown.borrow_mut().selected = Some(id.clone());
                let organize = self
                    .0
                    .shown
                    .borrow()
                    .asked
                    .as_ref()
                    .is_some_and(|asked| asked.action == Action::OrganizeImports);
                match id
                    .strip_prefix("choice:")
                    .and_then(|index| index.parse().ok())
                {
                    Some(index) if organize => self.0.choose(index, cx),
                    _ => Ok(()),
                }
            }
            ViewEvent::InputSubmitted(name) => {
                self.0.idle().map_err(CommandError::failed)?;
                self.0.rename_to(&name, cx)
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ropey::Rope;
    use std::cell::Cell;

    #[test]
    fn code_actions_encode_matching_diagnostics_at_long_line_ends() {
        let length = 100_000;
        let long_line = "🦀".repeat(length);
        let at = |column| TextPoint::new(1, column);
        let diagnostic = |start, end| Diagnostic {
            start: at(start),
            end: at(end),
            severity: Severity::Error,
            message: "error".into(),
            source: "test".into(),
            details: Default::default(),
        };
        let diagnostics = [
            diagnostic(length - 1, length),
            diagnostic(length, length + 10),
        ];

        for terminator in ["\n", "\r\n", "\r"] {
            let text = Rope::from_str(&format!("{long_line}{terminator}next line"));
            for (encoding, units) in [(Encoding::Utf16, 2), (Encoding::Utf32, 1)] {
                let selection = at(1)..TextPoint::new(2, 1);
                let encoded = diagnostics_in(&diagnostics, selection, |point| {
                    text::position(&text, point, encoding)
                });
                let end = (length * units) as u32;
                let width = units as u32;
                assert_eq!(
                    encoded
                        .iter()
                        .map(|diagnostic| diagnostic.range)
                        .collect::<Vec<_>>(),
                    [
                        Range::new(
                            Position::new(0, end - 2 * width),
                            Position::new(0, end - width)
                        ),
                        Range::new(Position::new(0, end - width), Position::new(0, end)),
                    ],
                    "{encoding:?} with {terminator:?}",
                );
            }
        }
    }

    #[test]
    fn code_actions_encode_only_diagnostics_that_overlap() {
        let long_line = "é".repeat(100_000);
        let text = Rope::from_str(&format!("{long_line}\nselected text"));
        let diagnostic = |line, column| Diagnostic {
            start: TextPoint::new(line, column),
            end: TextPoint::new(line, column + 1),
            severity: Severity::Warning,
            message: "warning".into(),
            source: "test".into(),
            details: Default::default(),
        };
        let diagnostics = [diagnostic(1, 99_999), diagnostic(2, 2)];
        let selection = TextPoint::new(2, 1)..TextPoint::new(2, 9);
        let conversions = Cell::new(0);
        let included = diagnostics_in(&diagnostics, selection, |point| {
            assert_eq!(point.line, 2, "an unrelated endpoint reached the encoder");
            conversions.set(conversions.get() + 1);
            text::position(&text, point, Encoding::Utf16)
        });
        assert_eq!(conversions.get(), 2);
        assert_eq!(included.len(), 1);
        assert_eq!(
            included[0].range,
            Range::new(Position::new(1, 1), Position::new(1, 2))
        );
    }
}
