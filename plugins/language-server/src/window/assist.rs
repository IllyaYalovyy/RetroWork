//! Language assistance on request: completion, rename, replacing and code
//! actions.
//!
//! These actions run from commands on the active document. The import
//! probe only determines whether the Organize Imports command can be offered.
//! Changes to the text still require a user command.
//! Edits to multiple files or closed files require confirmation. Undo Language
//! Edit takes a change back across all its files. This also holds for what a server
//! changes while it runs the command of a code action.

mod command;
mod completion;
mod moved;
mod rename;
pub(crate) mod replace;

use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    fmt::Display,
    ops,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use lsp_types::{
    CodeActionContext, CodeActionKind, CodeActionParams, CodeActionTriggerKind,
    Diagnostic as ProtocolDiagnostic, DiagnosticSeverity, Position, Range, RenameParams,
    TextDocumentIdentifier, TextDocumentPositionParams, TextEdit,
    request::{CodeActionRequest, CodeActionResolveRequest, Completion, Rename, Request as _},
};
use retrowork_platform::{
    CommandContext, CommandError, DocumentId, DocumentObserver as _, FocusTarget, InputModel,
    ModuleResource, Severity, Shell, SourceChoice, SourceChoiceEvent, SourceChoices, TextPoint,
    TreeModel, TreeNode, ViewContent, ViewEvent, ViewId, ViewProvider, counted,
    document_session::{Diagnostic, DocumentSession},
    workspace_edit::{Finished, How, PreviewDecision, WorkspaceEdit},
};
use serde_json::Value;

use command::{Next, Running};
use rename::question;

use crate::{
    LanguageServers, RequestError, RequestHandle, VIEW_ASSIST,
    baseline::Looked,
    edit_error::EditError,
    text::{self, Encoding},
    window::{
        answers::{self, Abilities, Choice, Choices},
        baseline::Baseline,
        edits::{self, FileEdit, Known, Operation},
        navigation::{active_session, available, served},
        servers::{Answered, OrganizeImports, file_name},
    },
};

/// What the user asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Complete,
    Rename,
    /// Renames files together with the code that refers to them.
    RenameFiles,
    /// Replaces all code of one form with another.
    Replace,
    CodeActions,
    OrganizeImports,
}

impl Action {
    /// The command's title, for menus and messages.
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Complete => "Complete",
            Self::Rename => "Rename Symbol",
            Self::RenameFiles => "Rename File",
            Self::Replace => "Replace Structurally",
            Self::CodeActions => "Code Actions",
            Self::OrganizeImports => "Organize Imports",
        }
    }

    fn method(self) -> &'static str {
        match self {
            Self::Complete => Completion::METHOD,
            Self::Rename => Rename::METHOD,
            Self::RenameFiles => moved::METHOD,
            Self::Replace => replace::METHOD,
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
            Self::Rename => serde_json::to_value(RenameParams {
                text_document_position: at,
                new_name: name.to_owned(),
                work_done_progress_params: Default::default(),
            }),
            Self::RenameFiles => serde_json::to_value(moved::params(&spot.moves)),
            Self::Replace => Ok(replace::params(name, &document, &text, spot)),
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
            Self::Rename | Self::RenameFiles => return format!("Renamed{}", subject("")),
            Self::Replace => return format!("Replaced{}", subject("")),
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

/// Where the user asked in a document at a particular revision.
#[derive(Clone, Debug)]
struct Spot {
    document: DocumentId,
    path: PathBuf,
    revision: u64,
    point: TextPoint,
    selection: Option<ops::Range<usize>>,
    encoding: Encoding,
    /// The old and new paths of files that are to be renamed.
    moves: Arc<[(PathBuf, PathBuf)]>,
}

impl Spot {
    fn active(shell: &Shell) -> Result<(Self, DocumentSession), CommandError> {
        let (document, session) = active_session(shell)?;
        Ok((Self::of(document, &session), session))
    }

    /// The caret of a document.
    fn of(document: DocumentId, session: &DocumentSession) -> Self {
        Self {
            document,
            path: session.path(),
            revision: session.revision(),
            point: session.cursor(),
            selection: session.selection(),
            encoding: Encoding::default(),
            moves: Arc::default(),
        }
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
    /// How the closed files were, unless the request changes none.
    baseline: Option<Rc<Baseline>>,
    generation: u64,
    synchronized: BTreeSet<PathBuf>,
    /// The word at the cursor or the code to replace, for messages.
    word: String,
    /// The code that a replacement leaves alone.
    done: replace::Done,
}

/// The files that a rename changes, and what to say if none of them would.
type Renames = (Vec<Operation>, Option<String>);

/// The answer to a rename, while the files are read that it is about.
struct Renaming {
    /// The new name if closed files may be among them, whose texts the server gets for a
    /// second answer.
    name: Option<String>,
    /// How many files refer to what gets another name.
    referring: usize,
    /// What to say if nothing would change.
    nothing: Option<String>,
}

/// What the Refactoring view shows.
#[derive(Default)]
struct Shown {
    /// One line describing what is listed; empty before the first request.
    summary: String,
    choices: Vec<Choice>,
    selected: Option<String>,
    /// Where choices were asked for, so that picking one can be checked.
    asked: Option<Asked>,
    input: Option<Input>,
    /// What helps the user to type it.
    notes: &'static [&'static str],
    preview: Option<Preview>,
}

impl Shown {
    /// Asks the user whether to make `edit`.
    fn preview(edit: WorkspaceEdit, applied_summary: String) -> Self {
        Self {
            summary: format!("Review changes to {}", counted(edit.len(), "file")),
            preview: Some(Preview {
                edit,
                applied_summary,
                created: None,
                in_tree: false,
                next: None,
            }),
            ..Self::default()
        }
    }
}

/// The input field of the view, which waits for a rule.
#[derive(Clone)]
struct Input {
    spot: Spot,
    /// What the field has at first.
    text: String,
    /// Another number empties the field.
    revision: u64,
}

struct Preview {
    edit: WorkspaceEdit,
    applied_summary: String,
    created: Option<Created>,
    /// Whether the user asked for it at a file in a navigation view.
    in_tree: bool,
    /// What follows once it is made for the first time.
    next: Option<Next>,
}

impl Preview {
    /// Leaves the highlight of a navigation view at the row that the edit is about,
    /// or else at the current editor.
    fn highlight(&self, shell: &mut Shell) {
        if !self.in_tree {
            follow_editor(shell);
        }
    }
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

/// The assistance of the application and the edit that can be undone. Other
/// modules rename files with it.
pub struct Assist {
    servers: Rc<LanguageServers>,
    pending: RefCell<Option<RequestHandle>>,
    /// The command that the server runs for a code action.
    command: RefCell<Option<Running>>,
    completion: RefCell<completion::CompletionState>,
    presentation: Cell<u64>,
    /// Renames the files that a request is about without the code.
    alone: RefCell<Option<moved::Alone>>,
    imports: Rc<RefCell<Option<(ImportTarget, ImportProbe)>>>,
    shown: RefCell<Shown>,
    last_edit: RefCell<Option<Preview>>,
    /// The last rule, which the user may want to correct.
    rule: RefCell<String>,
    /// Reads files for the request under way.
    reading: RefCell<Option<Rc<Baseline>>>,
    /// Whether an edit is being made or taken back.
    is_editing: Cell<bool>,
}

impl Assist {
    pub(crate) fn new(servers: Rc<LanguageServers>) -> Self {
        Self {
            servers,
            pending: RefCell::default(),
            command: RefCell::default(),
            completion: RefCell::default(),
            presentation: Cell::default(),
            alone: RefCell::default(),
            imports: Rc::default(),
            shown: RefCell::default(),
            last_edit: RefCell::default(),
            rule: RefCell::default(),
            reading: RefCell::default(),
            is_editing: Cell::default(),
        }
    }

    /// Why assistance cannot be asked for now, for command availability.
    pub(crate) fn available(&self, shell: &Shell, action: Action) -> Result<(), String> {
        self.idle()?;
        if active_session(shell).is_ok_and(|(_, session)| session.is_read_only()) {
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

    /// Whether `action` could work in the active document once its server is ready.
    pub(crate) fn is_served(&self, shell: &Shell, action: Action) -> bool {
        active_session(shell).is_ok_and(|(_, session)| !session.is_read_only())
            && served(&self.servers, shell, action.method()).is_ok()
    }

    fn idle(&self) -> Result<(), String> {
        if self.is_editing.get() {
            Err("A language edit is still running".into())
        } else {
            Ok(())
        }
    }

    /// Runs `action` in the active document. Rename first asks for the new name
    /// in a dialog, which runs it again, and Replace for the rule in the view.
    pub(crate) fn run(
        self: &Rc<Self>,
        action: Action,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (spot, session) = Spot::active(cx.shell)?;
        if session.is_read_only() {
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
        if action == Action::OrganizeImports {
            return self.ask(action, spot, "", cx);
        }
        if action == Action::Replace {
            let given = cx.args.and_then(|args| args.get("rule")?.as_str());
            let rule = given.map_or_else(|| self.rule.borrow().clone(), str::to_owned);
            self.ask_for_rule(spot, rule, cx.shell);
            return Ok(());
        }
        match cx.args.and_then(|args| args.get("name")?.as_str()) {
            Some(name) => self.rename_to(name, spot, cx),
            None => self.ask_for_name(&spot, &session, cx),
        }
    }

    /// Withdraws the request still waiting for an answer, and the command that runs.
    fn withdraw(&self) {
        self.cancel_requests();
        self.cancel_command();
        self.alone.take();
        let mut shown = self.shown.borrow_mut();
        shown.preview = None;
        shown.asked = None;
    }

    fn cancel_requests(&self) {
        if let Some(baseline) = self.reading.take() {
            baseline.forget();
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
            Action::Rename
                | Action::RenameFiles
                | Action::Replace
                | Action::CodeActions
                | Action::OrganizeImports
        ) && let Some(root) = self.servers.root(spot.document)
        {
            let name = name.to_owned();
            let status = format!("{}: reading the workspace…", action.title());
            let baseline = Baseline::note(self.servers.host(), root, move |noted, cx| {
                let Some(assist) = cx.services.get::<Self>() else {
                    return;
                };
                let baseline = assist.reading.take();
                let sent = noted.and_then(|_| {
                    (assist.send(action, spot.clone(), &name, baseline, cx))
                        .map_err(|error| error.to_string())
                });
                if let Err(error) = sent {
                    if action == Action::CodeActions {
                        cx.shell.set_source_choices(None);
                    }
                    assist.fail(action, &error, cx);
                    assist.return_name(action, &spot, &name, &error, cx.shell);
                }
            });
            *self.reading.borrow_mut() = Some(Rc::new(baseline));
            cx.shell.set_status(status);
            return Ok(());
        }
        (self.send(action, spot, name, None, cx))
            .map_err(|error| CommandError::failed(error.to_string()))
    }

    fn send(
        self: &Rc<Self>,
        action: Action,
        spot: Spot,
        name: &str,
        baseline: Option<Rc<Baseline>>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), RequestError> {
        let asked = self.capture(action, spot, baseline, cx.shell)?;
        if action == Action::Replace {
            return self.find_replaced(asked, name, cx);
        }
        let (this, first, new_name) = (Rc::clone(self), asked.clone(), name.to_owned());
        let reply = move |result, cx: &mut CommandContext<'_>| match action {
            Action::Rename | Action::RenameFiles => {
                this.rename_reply(first, Some(&new_name), result, cx);
            }
            _ => this.reply(action, first, result, cx),
        };
        self.request(&asked, name, reply, cx)
    }

    /// Sends the request of `asked` with `name`, a new name or a rule.
    fn request(
        &self,
        asked: &Asked,
        name: &str,
        reply: impl FnOnce(Result<Answered, RequestError>, &mut CommandContext<'_>) + 'static,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), RequestError> {
        let (action, spot) = (asked.action, &asked.spot);
        let session = spot.session(cx.shell).ok_or(RequestError::Outdated)?;
        let handle = self.servers.request_synced(
            cx.shell,
            spot.document,
            action.method(),
            |identifier| action.params(identifier, spot, &session, name),
            reply,
        )?;
        *self.pending.borrow_mut() = Some(handle);
        let title = action.title();
        (cx.shell).set_status(format!("{title}: asking about `{}`…", asked.word));
        Ok(())
    }

    /// Synchronizes the open buffers and records the server's edit baseline.
    fn capture(
        &self,
        action: Action,
        mut spot: Spot,
        baseline: Option<Rc<Baseline>>,
        shell: &Shell,
    ) -> Result<Asked, RequestError> {
        let session = spot.session(shell).ok_or(RequestError::Outdated)?;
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
            baseline,
            generation: self.servers.generation(spot.document).unwrap_or_default(),
            synchronized: BTreeSet::new(),
            word: match spot.moves.first() {
                Some((path, _)) => file_name(path),
                None => text::word_at(&text, word_point),
            },
            done: replace::Done::default(),
            spot,
        };
        Ok(asked)
    }

    /// Finds out how the files are now that `operations` are about, and gives both to
    /// `then`. Each file in a folder that gets another path has an operation of its own
    /// there. An error of `then` is reported if it comes later.
    fn look(
        self: &Rc<Self>,
        asked: Asked,
        operations: Vec<Operation>,
        cx: &mut CommandContext<'_>,
        then: impl FnOnce(
            &Rc<Self>,
            Asked,
            Result<(Vec<Operation>, Looked), String>,
            &mut CommandContext<'_>,
        ) -> Result<(), CommandError>
        + 'static,
    ) -> Result<(), CommandError> {
        let concerned = edits::concerned(cx.shell, &operations);
        let baseline = (asked.baseline.clone()).filter(|_| !concerned.files.is_empty());
        let Some(baseline) = baseline else {
            return then(self, asked, Ok((operations, Looked::default())), cx);
        };
        *self.reading.borrow_mut() = Some(Rc::clone(&baseline));
        baseline.look(concerned, cx, move |looked, cx| {
            let Some(assist) = cx.services.get::<Self>() else {
                return;
            };
            assist.reading.take();
            let found = looked.map(|looked| (edits::one_by_one(operations, &looked), looked));
            let action = asked.action;
            if let Err(error) = then(&assist, asked, found, cx) {
                report(cx.shell, action, &error);
            }
        });
        Ok(())
    }

    /// Uses the first answer only to find closed targets. The second answer
    /// supplies the edit, while the exact target text is open on the same server.
    fn retry(
        self: &Rc<Self>,
        mut asked: Asked,
        name: &str,
        choice: Option<Choice>,
        (files, looked): (&[Operation], &Looked),
        cx: &mut CommandContext<'_>,
    ) -> Result<bool, CommandError> {
        let action = asked.action;
        let fail = |error: &dyn Display| CommandError::failed(error.to_string());
        if self.servers.generation(asked.spot.document) != Some(asked.generation) {
            return Err(fail(&RequestError::Outdated));
        }
        let overlay = edits::overlays(cx.shell, looked, files).map_err(|error| fail(&error))?;
        if overlay.is_empty() {
            return Ok(false);
        }
        let deferred = choice.as_ref().and_then(|choice| choice.deferred.clone());
        if let Some(choice) = &choice
            && deferred.is_none()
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
        let abilities = self.servers.abilities(asked.spot.document);
        // An action whose change is computed on demand is known without asking for the list.
        let is_deferred = deferred.is_some();
        let method = if is_deferred {
            CodeActionResolveRequest::METHOD
        } else {
            action.method()
        };
        let handle = self
            .servers
            .request_with_overlay(
                cx.shell,
                (asked.spot.document, method),
                Some((asked.generation, overlay)),
                |identifier| {
                    deferred
                        .unwrap_or_else(|| action.params(identifier, &request_spot, &session, name))
                },
                move |result, cx| {
                    this.pending.take();
                    if let Some(choice) = choice {
                        follow_editor(cx.shell);
                        let shown = result
                            .map_err(|error| error.to_string())
                            .and_then(|answer| {
                                if is_deferred {
                                    computed(answer, &choice, &abilities)
                                } else {
                                    answers::retried_code_action(answer.value, &choice, &abilities)
                                }
                            })
                            .map_err(CommandError::failed)
                            .and_then(|found| this.look_and_offer(asked, found, cx));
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
        name: Option<&str>,
        result: Result<Answered, RequestError>,
        cx: &mut CommandContext<'_>,
    ) {
        self.pending.take();
        let name = name.map(str::to_owned);
        let (files, nothing) = match self.files_to_rename(&asked, result, cx) {
            Ok(Some(found)) => found,
            Ok(None) => return,
            Err(error) => return self.fail_rename(&asked, name.as_deref(), &error, cx),
        };
        let renaming = Renaming {
            name,
            referring: files.len(),
            nothing,
        };
        let moves = asked.spot.moves.iter().cloned();
        let moves = moves.map(|(from, to)| Operation::Rename(from, to));
        let files = files.into_iter().chain(moves).collect();
        let looking = self.look(asked, files, cx, move |assist, asked, found, cx| {
            let shown = found.and_then(|found| assist.offer_rename(&asked, &renaming, &found, cx));
            match shown {
                Ok(Some(shown)) => assist.show(shown, cx.shell),
                Ok(None) => {}
                Err(error) => assist.fail_rename(&asked, renaming.name.as_deref(), &error, cx),
            }
            Ok(())
        });
        looking.expect("the failure of a rename is shown");
    }

    /// What the server wants to change for a new name, and what to say if that is
    /// nothing. Returns `None` when the rename goes on in another way.
    fn files_to_rename(
        self: &Rc<Self>,
        asked: &Asked,
        result: Result<Answered, RequestError>,
        cx: &mut CommandContext<'_>,
    ) -> Result<Option<Renames>, String> {
        let action = asked.action;
        let answer = result.map_err(|error| error.to_string())?;
        let is_loading = answer.loading.is_some();
        let loading = answer.loading.map(RequestError::Loading);
        let nothing = match loading {
            Some(error) => Some(error.to_string()),
            None => (action == Action::Replace).then(|| "no other code has this form".to_owned()),
        };
        let found = answers::rename(answer.value)?;
        let found = found.filter(|files| action != Action::RenameFiles || !files.is_empty());
        if action == Action::RenameFiles
            && found.is_none()
            && !is_loading
            && let Some(alone) = self.alone.take()
        {
            return alone(cx).map(|()| None).map_err(|error| error.to_string());
        }
        let Some(mut files) = found else {
            return Err(nothing.unwrap_or_else(|| "there is nothing to rename here".into()));
        };
        if action == Action::Rename
            && let Some(moves) = moved::only_moves(&files)
            && (self.servers.check(asked.spot.document, moved::METHOD)).is_ok()
        {
            let spot = Spot {
                moves: moves.into(),
                ..asked.spot.clone()
            };
            let asking = self.ask(Action::RenameFiles, spot, "", cx);
            return asking.map(|()| None).map_err(|error| error.to_string());
        }
        asked.done.leave_out(&mut files);
        Ok(Some((files, nothing)))
    }

    /// Makes the changes of a rename or lets the user check them. Returns `None` when the
    /// server is asked once more, with the texts of closed files.
    fn offer_rename(
        self: &Rc<Self>,
        asked: &Asked,
        renaming: &Renaming,
        (files, looked): &(Vec<Operation>, Looked),
        cx: &mut CommandContext<'_>,
    ) -> Result<Option<Shown>, String> {
        let action = asked.action;
        if let Some(name) = &renaming.name
            && (self.retry(asked.clone(), name, None, (files, looked), cx))
                .map_err(|error| error.to_string())?
        {
            return Ok(None);
        }
        let plan = (self.plan(asked, files, looked, cx.shell)).map_err(|e| e.to_string())?;
        if plan.is_empty()
            && let Some(message) = &renaming.nothing
        {
            return Err(message.clone());
        }
        let word = &asked.word;
        let summary = match plan.len() {
            0 => format!("Renaming `{word}` changed nothing"),
            _ if action == Action::RenameFiles => format!(
                "Renamed `{word}` and changed what refers to it in {}",
                counted(renaming.referring, "file")
            ),
            changed => format!(
                "{} in {}",
                action.summary(0, word),
                counted(changed, "file")
            ),
        };
        // A rule can find more than the user thinks of.
        if action == Action::Replace {
            return Ok(Some(Shown::preview(plan, summary)));
        }
        let in_tree = self.alone.take().is_some();
        let mut shown = (self.offer(plan, summary, cx.shell)).map_err(|e| e.to_string())?;
        if let Some(preview) = &mut shown.preview {
            preview.in_tree = in_tree;
        }
        Ok(Some(shown))
    }

    /// Tells why a rename came to nothing. The user can correct the `name`, if this was
    /// the first try.
    fn fail_rename(
        &self,
        asked: &Asked,
        name: Option<&str>,
        error: &str,
        cx: &mut CommandContext<'_>,
    ) {
        self.fail(asked.action, &error, cx);
        if let Some(name) = name {
            self.return_name(asked.action, &asked.spot, name, &error, cx.shell);
        }
    }

    /// Lets the user change a new `name` for the symbol at `spot` that was refused,
    /// unless they went on elsewhere.
    fn return_name(
        &self,
        action: Action,
        spot: &Spot,
        name: &str,
        error: &dyn Display,
        shell: &mut Shell,
    ) {
        if action == Action::Rename
            && let Ok((here, session)) = Spot::active(shell)
            && (here.document, here.revision, here.point)
                == (spot.document, spot.revision, spot.point)
        {
            let word = text::word_at(&session.text(), spot.point);
            shell.ask_name(question(&word, name.to_owned(), Some(error.to_string())));
        }
    }

    fn reply(
        self: &Rc<Self>,
        action: Action,
        asked: Asked,
        result: Result<Answered, RequestError>,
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
                    .map(|choice| SourceChoice {
                        label: choice.label.clone(),
                        detail: choice.disabled.clone().unwrap_or_default(),
                        unavailable: choice.disabled.is_some(),
                        ..SourceChoice::default()
                    })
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
        rows: Vec<SourceChoice>,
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
            start: None,
            presentation,
            rows,
            empty_hint: String::new(),
            selected,
            description: Rc::default(),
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
            SourceChoiceEvent::Move(rows) => {
                if let Some(index) = list.selected {
                    let mut list = cx.shell.take_source_choices().expect("choices are shown");
                    let last = list.rows.len() - 1;
                    list.selected = Some(index.saturating_add_signed(rows).min(last));
                    cx.shell.set_source_choices(Some(list));
                    if completion {
                        self.describe_completion(cx);
                    }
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
                    if let Some(choice) = self.shown.borrow().choices.get(row)
                        && let Some(reason) = &choice.disabled
                    {
                        // The others can still be chosen.
                        (cx.shell).set_status(format!("`{}`: {reason}", choice.label));
                        return Ok(());
                    }
                    cx.shell.set_source_choices(None);
                    return self.choose(row, cx);
                }
            }
        }
        Ok(())
    }

    /// Says in the status bar what was found or done. The pane comes to the front
    /// only with something to choose or to check.
    fn show(&self, shown: Shown, shell: &mut Shell) {
        shell.set_status(&shown.summary);
        let view = ViewId::literal(VIEW_ASSIST);
        if shown.preview.is_some() {
            shell.show_view(view.clone());
            shell.request_focus(FocusTarget::ViewText(view));
        } else if !shown.choices.is_empty() {
            shell.show_view(view);
        }
        *self.shown.borrow_mut() = shown;
    }

    /// The proposed actions to show.
    fn present(
        &self,
        action: Action,
        asked: Asked,
        answer: Answered,
        shell: &mut Shell,
    ) -> Result<Shown, String> {
        let Answered { value, loading } = answer;
        let spot = &asked.spot;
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
        let Choices {
            mut choices,
            hidden,
        } = answers::code_actions(value, &self.servers.abilities(spot.document), |kind| {
            action != Action::OrganizeImports || is_organize_imports(kind)
        })?;
        if action == Action::CodeActions
            && let Some(session) = spot.session(shell)
        {
            choices.splice(..0, suggested_fixes(&session, spot));
        }
        if choices.is_empty()
            && let Some(name) = loading
        {
            return Err(RequestError::Loading(name).to_string());
        }
        let disabled = (choices.iter().filter(|choice| choice.disabled.is_some())).count();
        let mut summary = action.summary(choices.len() - disabled, &asked.word);
        if disabled > 0 {
            summary.push_str(&format!(" ({disabled} not available here)"));
        }
        if hidden > 0 {
            summary.push_str(&format!(" ({hidden} more require unsupported operations)"));
        }
        Ok(Shown {
            summary,
            choices,
            asked: Some(asked),
            ..Shown::default()
        })
    }

    fn plan(
        &self,
        asked: &Asked,
        operations: &[Operation],
        looked: &Looked,
        shell: &Shell,
    ) -> Result<WorkspaceEdit, EditError> {
        crate::window::edits::plan(
            shell,
            &asked.known,
            looked,
            &asked.synchronized,
            asked.spot.encoding,
            operations,
        )
    }

    /// Applies an edit of the open document in front, which one undo takes
    /// back. Shows any other for confirmation.
    fn offer(
        &self,
        mut edit: WorkspaceEdit,
        applied_summary: String,
        shell: &mut Shell,
    ) -> Result<Shown, EditError> {
        if edit.needs_preview() {
            return Ok(Shown::preview(edit, applied_summary));
        }
        if !edit.is_empty() {
            edit.apply(shell)?;
            *self.last_edit.borrow_mut() = Some(Preview {
                edit,
                applied_summary: applied_summary.clone(),
                created: None,
                in_tree: false,
                next: None,
            });
        }
        Ok(Shown {
            summary: applied_summary,
            ..Shown::default()
        })
    }

    fn confirm(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.idle().map_err(CommandError::failed)?;
        let preview = self.shown.borrow_mut().preview.take();
        if let Some(preview) = preview {
            self.carry_out(preview, true, cx);
        }
        Ok(())
    }

    /// Makes the edit of `preview` or takes it back, and tells how that went.
    fn carry_out(&self, preview: Preview, forward: bool, cx: &mut CommandContext<'_>) {
        self.cancel_requests();
        self.is_editing.set(true);
        cx.shell.set_status(if forward {
            "Applying language edit…"
        } else {
            "Undoing language edit…"
        });
        let Preview {
            edit,
            applied_summary,
            created,
            in_tree,
            next,
        } = preview;
        let in_front = Rc::new(Cell::new(None));
        let was_in_front = Rc::clone(&in_front);
        let how = How {
            undo: !forward,
            is_wanted: Some(Box::new(move |cx| {
                in_front.set(cx.shell.active_document().map(|document| document.id));
                Ok(())
            })),
            ..How::default()
        };
        edit.carry_out(how, cx, move |finished, cx| {
            let Some(assist) = cx.services.get::<Self>() else {
                return;
            };
            assist.is_editing.set(false);
            let Finished { edit, result, .. } = finished;
            let preview = Preview {
                edit,
                applied_summary,
                created,
                in_tree,
                next,
            };
            assist.finish(preview, forward, result, was_in_front.get(), cx.shell);
        });
    }

    /// Takes over an edit that has ended. `was_in_front` had the user's attention when
    /// it became final. Where that document was closed, the one that the edit was asked
    /// for in comes to the front.
    fn finish(
        self: &Rc<Self>,
        preview: Preview,
        forward: bool,
        result: Result<usize, retrowork_platform::workspace_edit::EditError>,
        was_in_front: Option<DocumentId>,
        shell: &mut Shell,
    ) {
        if let Some(Created { origin, .. }) = &preview.created
            && was_in_front.is_some_and(|id| shell.document(id).is_none())
        {
            shell.activate_open_document(*origin);
            shell.request_focus(FocusTarget::DocumentEditor);
        }
        preview.highlight(shell);
        match result {
            Ok(_) if forward => self.record_applied(preview, shell),
            Ok(changed) => self.record_undone(changed, &preview.applied_summary, shell),
            Err(error) => {
                let action = if forward { "apply" } else { "undo" };
                shell.report_failure(format!("Cannot {action} the language edit: {error}"));
                // It can be tried again.
                if forward {
                    self.shown.borrow_mut().preview = Some(preview);
                } else {
                    *self.last_edit.borrow_mut() = Some(preview);
                }
            }
        }
    }

    fn record_applied(self: &Rc<Self>, mut preview: Preview, shell: &mut Shell) {
        let next = preview.next.take();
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
        if let Some(next) = next {
            self.go_on(next, shell);
        }
    }

    fn record_undone(&self, changed: usize, applied_summary: &str, shell: &mut Shell) {
        let message = format!("Undid the language edit in {}", counted(changed, "file"));
        let mut shown = self.shown.borrow_mut();
        if shown.summary == applied_summary {
            shown.summary.clone_from(&message);
        }
        shell.set_status(message);
    }

    fn cancel_preview(&self, shell: &mut Shell) {
        let mut shown = self.shown.borrow_mut();
        if let Some(mut preview) = shown.preview.take() {
            preview.next = None;
            self.cancel_command();
            shown.summary = "Language edit cancelled".into();
            shell.set_status(&shown.summary);
            preview.highlight(shell);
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
        let not_applied = |reason: &dyn Display| not_applied(&choice.label, reason);
        follow_editor(cx.shell);
        if cx.shell.active_document().map(|document| document.id) != Some(asked.spot.document) {
            return Err(not_applied(&format!(
                "it was offered for {}; ask again in this document",
                file_name(&asked.spot.path)
            )));
        }
        if let Some(reason) = &choice.disabled {
            return Err(not_applied(reason));
        }
        self.cancel_requests();
        if let Some(sent) = choice.deferred.clone() {
            return self.resolve(asked, choice, sent, cx);
        }
        self.perform(asked, choice, cx)
    }

    /// Whether the document and the server are still those that `asked` is about.
    fn is_current(&self, asked: &Asked, shell: &Shell) -> bool {
        shell.active_document().map(|document| document.id) == Some(asked.spot.document)
            && asked.spot.session(shell).is_some()
            && self.servers.generation(asked.spot.document) == Some(asked.generation)
    }

    /// Asks the server what the chosen action changes, which it has `sent` without that.
    fn resolve(
        self: &Rc<Self>,
        asked: Asked,
        choice: Choice,
        sent: Value,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if !self.is_current(&asked, cx.shell) {
            return Err(not_applied(&choice.label, &RequestError::Outdated));
        }
        let label = choice.label.clone();
        let abilities = self.servers.abilities(asked.spot.document);
        let this = Rc::clone(self);
        let handle = self.servers.request_with_loading(
            cx.shell,
            asked.spot.document,
            CodeActionResolveRequest::METHOD,
            |_| sent,
            move |result, cx| {
                this.pending.take();
                let action = asked.action;
                let done = result
                    .map_err(|error| error.to_string())
                    .and_then(|answer| computed(answer, &choice, &abilities))
                    .map_err(|error| not_applied(&choice.label, &error))
                    .and_then(|choice| this.perform(asked, choice, cx));
                if let Err(error) = done {
                    report(cx.shell, action, &error);
                }
            },
        );
        let handle = handle.map_err(|error| not_applied(&label, &error))?;
        *self.pending.borrow_mut() = Some(handle);
        cx.shell
            .set_status(format!("Code Actions: asking about `{label}`…"));
        Ok(())
    }

    /// Makes the change of an action, and has the server run its command.
    fn perform(
        self: &Rc<Self>,
        asked: Asked,
        choice: Choice,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if choice.files.is_empty()
            && let Some(command) = choice.command
        {
            if !self.is_current(&asked, cx.shell) {
                return Err(not_applied(&choice.label, &RequestError::Outdated));
            }
            self.run_command(choice.label, command, asked.spot, cx.shell);
            return Ok(());
        }
        if matches!(choice.files.as_slice(), [Operation::Edit(file)] if file.path == asked.spot.path)
        {
            return self.offer_choice(&asked, &choice, &Looked::default(), cx);
        }
        let files = choice.files.clone();
        self.look(asked, files, cx, move |assist, asked, found, cx| {
            let (files, looked) = found.map_err(CommandError::failed)?;
            let retried = Some(choice.clone());
            if assist.retry(asked.clone(), "", retried, (&files, &looked), cx)? {
                return Ok(());
            }
            assist.offer_choice(&asked, &Choice { files, ..choice }, &looked, cx)
        })
    }

    /// Offers a choice once the files are read that it is about.
    fn look_and_offer(
        self: &Rc<Self>,
        asked: Asked,
        choice: Choice,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let files = choice.files.clone();
        self.look(asked, files, cx, move |assist, asked, found, cx| {
            let (files, looked) = found.map_err(CommandError::failed)?;
            assist.offer_choice(&asked, &Choice { files, ..choice }, &looked, cx)
        })
    }

    fn offer_choice(
        self: &Rc<Self>,
        asked: &Asked,
        choice: &Choice,
        looked: &Looked,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if !self.is_current(asked, cx.shell) {
            return Err(not_applied(&choice.label, &RequestError::Outdated));
        }
        let mut shown = self
            .offer_files(asked, &choice.label, &choice.files, looked, cx.shell)
            .map_err(|error| not_applied(&choice.label, &error))?;
        let next = choice.command.clone().map(|command| Next::Run {
            label: choice.label.clone(),
            command,
            document: asked.spot.document,
        });
        cx.shell.set_status(&shown.summary);
        if let Some(preview) = &mut shown.preview {
            preview.next = next;
            self.show(shown, cx.shell);
            return Ok(());
        }
        cx.shell.request_focus(FocusTarget::DocumentEditor);
        if let Some(next) = next {
            self.go_on(next, cx.shell);
            return Ok(());
        }
        // The server made up a name for what it extracted and put the caret there.
        if choice.detail == CodeActionKind::REFACTOR_EXTRACT.as_str()
            && let (_, session) = active_session(cx.shell)?
            && let Some(caret) = session.replacement_cursor()
        {
            let name = text::word_at(&session.text(), caret);
            if !name.is_empty() {
                cx.shell.ask_name(question(&name, name.clone(), None));
            }
        }
        Ok(())
    }

    /// Applies the changes of the action `label` to `files`, or prepares them for the
    /// user to check.
    fn offer_files(
        &self,
        asked: &Asked,
        label: &str,
        files: &[Operation],
        looked: &Looked,
        shell: &mut Shell,
    ) -> Result<Shown, EditError> {
        let plan = self.plan(asked, files, looked, shell)?;
        let summary = if plan.is_empty() {
            format!("`{label}` changed nothing")
        } else {
            format!("Applied `{label}` in {}", counted(plan.len(), "file"))
        };
        let mut shown = self.offer(plan, summary, shell)?;
        if let Some(preview) = &mut shown.preview {
            preview.created = self.created_source(files).map(|path| Created {
                path,
                origin: asked.spot.document,
            });
        }
        Ok(shown)
    }

    /// The source file that `files` create, unless another file is new too.
    fn created_source(&self, files: &[Operation]) -> Option<PathBuf> {
        let mut new = files
            .iter()
            .filter(|operation| matches!(operation, Operation::Create(_) | Operation::Rename(..)));
        match (new.next(), new.next()) {
            (Some(Operation::Create(path)), None)
                if self.servers.spec_for(path, &ropey::Rope::new()).is_some() =>
            {
                Some(path.clone())
            }
            _ => None,
        }
    }

    /// Asks the server to rename the symbol at `spot`.
    fn rename_to(
        self: &Rc<Self>,
        name: &str,
        spot: Spot,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let name = name.trim();
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err(CommandError::failed("Enter a name of one word"));
        }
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
        let Some(applied) = applied else {
            return Err(CommandError::failed("No language edit to undo"));
        };
        self.carry_out(applied, false, cx);
        Ok(())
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
        let abilities = self.servers.abilities(spot.document);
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
                    Ok(answer) => match answers::code_actions(answer.value, &abilities, is_organize_imports) {
                        Ok(choices)
                            if choices.choices.iter().any(|choice| {
                                let is_edit = |file: &Operation| matches!(file, Operation::Edit(edit) if !edit.edits.is_empty());
                                choice.deferred.is_some()
                                    || choice.command.is_some()
                                    || choice.files.iter().any(is_edit)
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
}

/// Makes the navigation views follow the current editor again. Whatever comes
/// of a language edit, a row that the user clicked before it no longer stays.
fn follow_editor(shell: &mut Shell) {
    if let Some(current) = shell.active_document().map(|document| document.id) {
        shell.activate_open_document(current);
    }
}

/// The `chosen` action with the change that the server computed for it. A server that reads
/// the project again can answer with an empty action.
fn computed(answer: Answered, chosen: &Choice, abilities: &Abilities) -> Result<Choice, String> {
    let Answered { value, loading } = answer;
    answers::resolved_code_action(value, chosen, abilities)
        .map_err(|error| loading.map_or(error, |name| RequestError::Loading(name).to_string()))
}

fn not_applied(label: &str, reason: &dyn Display) -> CommandError {
    CommandError::failed(format!("`{label}` was not applied: {reason}"))
}

fn report(shell: &mut Shell, action: Action, error: &dyn Display) {
    let message = format!("{}: {error}", action.title());
    shell
        .output()
        .append(&message, retrowork_platform::Tone::Warning);
    shell.set_status(message);
}

/// What the compiler suggests for the problems on the lines of `spot`, as
/// actions that can be picked like those of the server.
fn suggested_fixes(session: &DocumentSession, spot: &Spot) -> Vec<Choice> {
    let text = session.text();
    let line = |byte: usize| text::point_at(&text, byte.min(text.len())).line;
    let lines = match &spot.selection {
        Some(bytes) if !bytes.is_empty() => line(bytes.start)..=line(bytes.end),
        _ => spot.point.line..=spot.point.line,
    };
    let position = |point| text::position(&text, point, spot.encoding);
    (session.diagnostics().iter())
        .filter(|problem| problem.start.line <= *lines.end() && problem.end.line >= *lines.start())
        .flat_map(|problem| session.fixes(&problem.details))
        .map(|fix| {
            let edits = fix.parts.into_iter().map(|part| {
                TextEdit::new(
                    Range::new(position(part.start), position(part.end)),
                    part.text,
                )
            });
            Choice {
                label: fix.title,
                detail: CodeActionKind::QUICKFIX.as_str().to_owned(),
                files: vec![Operation::Edit(FileEdit {
                    path: spot.path.clone(),
                    version: None,
                    edits: edits.collect(),
                    blanks: Vec::new(),
                })],
                ..Choice::default()
            }
        })
        .collect()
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
/// input field submits the rule.
pub(crate) struct AssistView(pub(crate) Rc<Assist>);

impl ViewProvider for AssistView {
    fn content(&self, _shell: &Shell) -> ViewContent {
        let shown = self.0.shown.borrow();
        if let Some(preview) = &shown.preview {
            return ViewContent::EditPreview(preview.edit.preview());
        }
        let choices = (shown.choices.iter().enumerate())
            .filter(|_| {
                shown
                    .asked
                    .as_ref()
                    .is_some_and(|asked| asked.action == Action::OrganizeImports)
            })
            .map(|(index, choice)| {
                let detail = choice.disabled.as_ref().unwrap_or(&choice.detail);
                let label = format!("{}  {detail}", choice.label);
                TreeNode::leaf(format!("choice:{index}"), label.trim_end())
            });
        let notes = (shown.notes.iter().enumerate())
            .map(|(index, note)| TreeNode::leaf(format!("note:{index}"), *note));
        let roots = if shown.summary.is_empty() {
            Vec::new()
        } else {
            vec![TreeNode::folder(
                "summary",
                shown.summary.clone(),
                true,
                choices.chain(notes).collect(),
            )]
        };
        ViewContent::Tree(TreeModel {
            roots,
            selected: shown.selected.clone(),
            empty_hint: "Use the Code menu on a source file.".into(),
            input: shown.input.as_ref().map(|input| InputModel {
                initial_text: input.text.clone(),
                revision: input.revision,
                placeholder: "Old code ==>> new code, then press Enter".into(),
                ..InputModel::default()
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
            ViewEvent::InputSubmitted(rule) => {
                self.0.idle().map_err(CommandError::failed)?;
                let input = self.0.shown.borrow().input.clone();
                match input {
                    Some(input) => self.0.replace_with(&rule, input.spot, cx),
                    None => Err(CommandError::failed("Run Replace Structurally first")),
                }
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
