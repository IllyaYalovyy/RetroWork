//! Language assistance on request: completion, signature help,
//! documentation, rename and code actions.
//!
//! Each starts only when the user runs its command for the cursor of the
//! active document, and the answer is shown in the Assistance view. Nothing
//! appears while typing and nothing is inserted into the text unasked.
//! Choosing a completion or code action, or submitting a new name, applies
//! the server's edit to the open documents through [`crate::edits`]: either
//! every file changes or none does, and **Undo Language Edit** takes the
//! whole change back.

use std::{cell::RefCell, path::PathBuf, rc::Rc};

use lsp_types::{
    CodeActionContext, CodeActionParams, CodeActionTriggerKind, CompletionContext,
    CompletionParams, CompletionTriggerKind, Diagnostic as ProtocolDiagnostic, DiagnosticSeverity,
    HoverParams, Position, Range, RenameParams, SignatureHelpContext, SignatureHelpParams,
    SignatureHelpTriggerKind, TextDocumentIdentifier, TextDocumentPositionParams,
    request::{
        CodeActionRequest, Completion, HoverRequest, Rename, Request as _, SignatureHelpRequest,
    },
};
use retrowork_platform::{
    CommandContext, CommandError, DocumentId, DocumentObserver as _, FocusTarget, InputModel,
    Severity, Shell, TextPoint, TreeModel, TreeNode, ViewContent, ViewEvent, ViewId, ViewProvider,
    document_session::DocumentSession,
};
use ropey::Rope;
use serde_json::Value;

use crate::{
    LanguageServers, RequestError, RequestHandle, VIEW_ASSIST, answers,
    answers::{Choice, Choices},
    edits::{Applied, EditError, FileEdit, Known},
    found::file_name,
    navigation::{active_session, available},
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
        }
    }

    fn method(self) -> &'static str {
        match self {
            Self::Complete => Completion::METHOD,
            Self::Signature => SignatureHelpRequest::METHOD,
            Self::Documentation => HoverRequest::METHOD,
            Self::Rename => Rename::METHOD,
            Self::CodeActions => CodeActionRequest::METHOD,
        }
    }

    /// The parameters of the request for `spot`. `name` is the new name of
    /// a rename and `diagnostics` the problems at the cursor.
    fn params(
        self,
        document: TextDocumentIdentifier,
        position: Position,
        name: &str,
        diagnostics: Vec<ProtocolDiagnostic>,
    ) -> Value {
        let at = TextDocumentPositionParams {
            text_document: document.clone(),
            position,
        };
        let value = match self {
            Self::Complete => serde_json::to_value(CompletionParams {
                text_document_position: at,
                context: Some(CompletionContext {
                    trigger_kind: CompletionTriggerKind::INVOKED,
                    trigger_character: None,
                }),
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            }),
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
            Self::CodeActions => serde_json::to_value(CodeActionParams {
                text_document: document,
                range: Range::new(position, position),
                context: CodeActionContext {
                    diagnostics,
                    only: None,
                    trigger_kind: Some(CodeActionTriggerKind::INVOKED),
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            }),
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

/// `what` and `subject`, or that there is no `what`.
fn found_or_none(lines: usize, what: &str, subject: &str) -> String {
    match lines {
        0 => format!("No {}{subject}", what.to_lowercase()),
        _ => format!("{what}{subject}"),
    }
}

/// Where the user asked: the cursor of a document at a revision.
#[derive(Clone, Debug)]
struct Spot {
    document: DocumentId,
    path: PathBuf,
    revision: u64,
    point: TextPoint,
    encoding: Encoding,
}

impl Spot {
    /// The cursor of the active document.
    fn of_cursor(
        servers: &LanguageServers,
        shell: &Shell,
    ) -> Result<(Self, DocumentSession), CommandError> {
        let (document, session) = active_session(shell)?;
        let spot = Self {
            document,
            path: session.path(),
            revision: session.revision(),
            point: session.cursor(),
            encoding: servers.encoding(document),
        };
        Ok((spot, session))
    }
}

/// A request that was sent, and what the server had when it was sent.
#[derive(Clone)]
struct Asked {
    spot: Spot,
    known: Known,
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
}

/// The assistance of the application and the edit that can be undone.
pub(crate) struct Assist {
    servers: Rc<LanguageServers>,
    pending: RefCell<Option<RequestHandle>>,
    shown: RefCell<Shown>,
    last_edit: RefCell<Option<Applied>>,
}

impl Assist {
    pub(crate) fn new(servers: Rc<LanguageServers>) -> Self {
        Self {
            servers,
            pending: RefCell::default(),
            shown: RefCell::default(),
            last_edit: RefCell::default(),
        }
    }

    /// Why assistance cannot be asked for now, for command availability.
    pub(crate) fn available(&self, shell: &Shell, action: Action) -> Result<(), String> {
        available(&self.servers, shell, action.method())
    }

    /// Runs `action` for the cursor of the active document. Rename first
    /// asks for the new name in the view.
    pub(crate) fn run(
        self: &Rc<Self>,
        action: Action,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (spot, session) = Spot::of_cursor(&self.servers, cx.shell)?;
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
        let title = action.title();
        let session = (cx.shell.document(spot.document))
            .and_then(|document| document.provider.session())
            .filter(|session| session.revision() == spot.revision && session.path() == spot.path)
            .ok_or_else(|| CommandError::failed(format!("{title}: the text changed; ask again")))?;
        let text = session.text();
        let position = text::position(&text, spot.point, spot.encoding);
        let diagnostics = match action {
            Action::CodeActions => diagnostics_at(&session, &text, &spot),
            _ => Vec::new(),
        };
        self.withdraw();
        // Bring the server up to date first, so what it knows is what is recorded.
        self.servers.documents_changed(cx.shell);
        let asked = Asked {
            known: self.servers.known(cx.shell, spot.document),
            word: text::word_at(&text, spot.point),
            spot,
        };
        let status = format!("{title}: asking about `{}`…", asked.word);
        let this = Rc::clone(self);
        let handle = (self.servers)
            .request_synced(
                cx.shell,
                asked.spot.document,
                action.method(),
                |identifier| action.params(identifier, position, name, diagnostics),
                move |result, cx| this.reply(action, asked, result, cx),
            )
            .map_err(|error| CommandError::failed(format!("{title}: {error}")))?;
        *self.pending.borrow_mut() = Some(handle);
        cx.shell.set_status(status);
        Ok(())
    }

    /// Shows an answer, or applies it if it is a rename.
    fn reply(
        &self,
        action: Action,
        asked: Asked,
        result: Result<crate::servers::Answered, RequestError>,
        cx: &mut CommandContext<'_>,
    ) {
        self.pending.take();
        let shown = result
            .map_err(|error| error.to_string())
            .and_then(|answer| self.present(action, asked, answer, cx.shell));
        match shown {
            Ok(shown) => {
                cx.shell.set_status(&shown.summary);
                *self.shown.borrow_mut() = shown;
                cx.shell.show_view(ViewId::literal(VIEW_ASSIST));
            }
            Err(error) => {
                let message = format!("{}: {error}", action.title());
                cx.shell
                    .output()
                    .append(&message, retrowork_platform::Tone::Warning);
                cx.shell.set_status(message);
            }
        }
    }

    /// What to show for an answer. A rename changes the documents here.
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
            Action::Complete | Action::CodeActions => {
                let text = session_text(shell, spot).ok_or(RequestError::Outdated.to_string())?;
                let Choices { choices, hidden } = if action == Action::Complete {
                    answers::completions(value, &spot.path, &text, spot.point, spot.encoding)?
                } else {
                    answers::code_actions(value)?
                };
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
                        .push_str(&format!(" ({hidden} more cannot be applied as text edits)"));
                }
                shown.asked = Some(asked);
                return Ok(shown);
            }
            Action::Rename => {
                let files = answers::rename(value)?.ok_or_else(|| {
                    incomplete().unwrap_or_else(|| "there is nothing to rename here".into())
                })?;
                let changed = self
                    .apply(&asked, &files, shell)
                    .map_err(|error| error.to_string())?;
                if changed == 0
                    && let Some(message) = incomplete()
                {
                    return Err(message);
                }
                shown.summary = match changed {
                    0 => format!("Renaming `{word}` changed nothing"),
                    changed => format!("{} in {}", action.summary(0, &word), files_text(changed)),
                };
                return Ok(shown);
            }
        };
        if count == 0
            && let Some(message) = incomplete()
        {
            return Err(message);
        }
        shown.summary = action.summary(count, &word);
        Ok(shown)
    }

    /// Applies `files` if every check passes, and remembers how to undo it.
    /// Returns how many documents changed; an edit that changes none leaves
    /// the earlier edit's undo in place.
    fn apply(
        &self,
        asked: &Asked,
        files: &[FileEdit],
        shell: &mut Shell,
    ) -> Result<usize, EditError> {
        let plan = crate::edits::plan(shell, &asked.known, asked.spot.encoding, files)?;
        let changed = plan.len();
        if changed > 0 {
            *self.last_edit.borrow_mut() = Some(plan.apply());
        }
        Ok(changed)
    }

    /// Applies the choice `index` of the listed ones, if the document it was
    /// offered for is still the active one: typing continues in the document
    /// that was changed.
    fn choose(&self, index: usize, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (choice, asked) = {
            let shown = self.shown.borrow();
            (shown.choices.get(index).cloned(), shown.asked.clone())
        };
        let (Some(choice), Some(asked)) = (choice, asked) else {
            return Ok(());
        };
        let not_applied = |reason: &dyn std::fmt::Display| {
            CommandError::failed(format!("`{}` was not applied: {reason}", choice.label))
        };
        if cx.shell.active_document().map(|document| document.id) != Some(asked.spot.document) {
            return Err(not_applied(&format!(
                "it was offered for {}; ask again in this document",
                file_name(&asked.spot.path)
            )));
        }
        let changed = (self.apply(&asked, &choice.files, cx.shell)).map_err(|e| not_applied(&e))?;
        if changed == 0 {
            cx.shell
                .set_status(format!("`{}` changed nothing", choice.label));
            return Ok(());
        }
        // The user picked from the view; typing continues in the text.
        cx.shell.request_focus(FocusTarget::DocumentEditor);
        cx.shell.set_status(format!(
            "Applied `{}` in {}",
            choice.label,
            files_text(changed)
        ));
        Ok(())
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
        match *self.last_edit.borrow() {
            Some(_) => Ok(()),
            None => Err("No language edit to undo".into()),
        }
    }

    /// Takes the last edit back in every document, or in none.
    pub(crate) fn undo(&self, shell: &mut Shell) -> Result<(), CommandError> {
        let applied = self.last_edit.borrow_mut().take();
        let Some(applied) = applied else {
            return Err(CommandError::failed("No language edit to undo"));
        };
        match applied.undo(shell) {
            Ok(changed) => {
                shell.set_status(format!(
                    "Undid the language edit in {}",
                    files_text(changed)
                ));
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

fn files_text(count: usize) -> String {
    match count {
        1 => "1 file".into(),
        count => format!("{count} files"),
    }
}

/// The current text of the document asked about, if it is still the one.
fn session_text(shell: &Shell, spot: &Spot) -> Option<Rope> {
    let session = shell.document(spot.document)?.provider.session()?;
    (session.revision() == spot.revision && session.path() == spot.path).then(|| session.text())
}

/// The session's diagnostics that cover the cursor, for code actions.
fn diagnostics_at(session: &DocumentSession, text: &Rope, spot: &Spot) -> Vec<ProtocolDiagnostic> {
    let position = |point| text::position(text, point, spot.encoding);
    (session.diagnostics().iter())
        .filter(|diagnostic| diagnostic.start <= spot.point && spot.point <= diagnostic.end)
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
        let leaf = |id: String, label: String| TreeNode {
            id,
            label,
            children: Vec::new(),
            is_folder: false,
            expanded: false,
        };
        let lines = (shown.lines.iter().enumerate())
            .map(|(index, line)| leaf(format!("line:{index}"), line.clone()));
        let choices = (shown.choices.iter().enumerate()).map(|(index, choice)| {
            let label = format!("{}  {}", choice.label, choice.detail);
            leaf(format!("choice:{index}"), label.trim_end().to_owned())
        });
        let roots = if shown.summary.is_empty() {
            Vec::new()
        } else {
            vec![TreeNode {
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
            empty_hint: "Use the Code menu on a source file. Double-click or press Enter on a completion or code action to apply it.".into(),
            input: Some(InputModel {
                initial_text: String::new(),
                placeholder: "New name for Rename Symbol, then press Enter".into(),
                clear_on_submit: false,
            }),
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::TreeSelect(id) => {
                self.0.shown.borrow_mut().selected = Some(id);
                Ok(())
            }
            ViewEvent::TreeActivate(id) => {
                self.0.shown.borrow_mut().selected = Some(id.clone());
                match id
                    .strip_prefix("choice:")
                    .and_then(|index| index.parse().ok())
                {
                    Some(index) => self.0.choose(index, cx),
                    None => Ok(()),
                }
            }
            ViewEvent::InputSubmitted(name) => self.0.rename_to(&name, cx),
            _ => Ok(()),
        }
    }
}
