//! Cargo verification belongs to the session, configuration and saved sources it ran on.

use retrowork_host::task::OutputLine;
use retrowork_platform::{
    NativeValue, Severity, StatusAction, StatusLabel, StatusPart, StatusProgress,
};
use serde::{Deserialize, Serialize};

use super::*;

const CHECK: &str = "cargo.check";

/// A Cargo result follows the run that produced it, even across project switches.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct VerificationRun {
    session: u64,
    sequence: u64,
}

/// The evidence needed to interpret Cargo's exit status.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CargoOutput {
    complete: Option<bool>,
    error: Option<String>,
}

impl CargoOutput {
    /// Records Cargo's final JSON marker and returns any reported progress.
    pub fn observe(&mut self, line: &OutputLine) -> Option<String> {
        let text = line.text.trim();
        if line.stream == task::Stream::Stdout {
            if !line.truncated
                && text.starts_with('{')
                && text.contains("\"build-finished\"")
                && let Ok(record) = serde_json::from_str::<serde_json::Value>(text)
                && record["reason"] == "build-finished"
            {
                self.complete = record["success"].as_bool();
            }
        } else {
            if text.starts_with("error:") {
                self.error = Some(short(text));
            }
            return [
                "Checking ",
                "Compiling ",
                "Building [",
                "Downloading ",
                "Updating ",
            ]
            .iter()
            .any(|prefix| text.starts_with(prefix))
            .then(|| short(text));
        }
        None
    }

    /// Combines the process outcome, compiler diagnostics and Cargo's final record.
    pub fn verdict(&self, outcome: &TaskOutcome, source_errors: bool) -> VerificationOutcome {
        match outcome {
            TaskOutcome::Cancelled => VerificationOutcome::Cancelled,
            TaskOutcome::Signalled(signal) => {
                VerificationOutcome::Failed(format!("Cargo stopped with signal {signal}"))
            }
            TaskOutcome::Exited(_) if source_errors => VerificationOutcome::SourceErrors,
            TaskOutcome::Exited(0) if self.complete == Some(true) => VerificationOutcome::Passed,
            TaskOutcome::Exited(0) => VerificationOutcome::Incomplete,
            TaskOutcome::Exited(code) => VerificationOutcome::Failed(
                self.error
                    .clone()
                    .unwrap_or_else(|| format!("Cargo exited with status {code}")),
            ),
        }
    }
}

/// The result of one check or build, independent of the Problems table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VerificationOutcome {
    /// Cargo finished without errors.
    Passed,
    /// Compiler diagnostics were found; they are in Problems.
    SourceErrors,
    /// Cargo failed; holds the error it reported or its exit status.
    Failed(String),
    /// Cargo could not be started; holds the reason.
    LaunchFailed(String),
    /// The user stopped the run.
    Cancelled,
    /// Cargo exited successfully but did not report that it finished all work.
    Incomplete,
}

impl VerificationOutcome {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::SourceErrors => "source errors",
            Self::Failed(_) => "failed",
            Self::LaunchFailed(_) => "could not start",
            Self::Cancelled => "cancelled",
            Self::Incomplete => "incomplete",
        }
    }

    fn reason(&self) -> Option<&str> {
        match self {
            Self::Failed(reason) | Self::LaunchFailed(reason) => Some(reason),
            _ => None,
        }
    }
}

struct Run {
    command: &'static str,
    scope: Scope,
    coverage: String,
    build: Option<BuildConfiguration>,
    source_revision: u64,
    automatic: bool,
    awaiting_sources: bool,
    progress: Option<String>,
    invocation: Option<TextLine>,
    source_error: Option<Diagnostic>,
}

struct Completed {
    sequence: u64,
    run: Run,
    outcome: VerificationOutcome,
    explanation: Option<Explanation>,
    inputs: CompilerInputs,
}

impl Completed {
    fn header(&self) -> TextLine {
        self.run.header(&self.outcome)
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ResultContext(u64);

/// Evidence from one completed Cargo invocation or a launch that stopped before Cargo.
pub(super) enum Explanation {
    Output(TextLog),
    Problems {
        source: &'static str,
        diagnostics: Vec<Diagnostic>,
    },
}

enum SelectedRun {
    Running(u64),
    Completed(Rc<Completed>),
}

impl Explanation {
    pub(super) fn problems<'a>(
        source: &'static str,
        diagnostics: impl IntoIterator<Item = &'a Diagnostic>,
    ) -> Self {
        const MAX_RETAINED_PROBLEMS: usize = 1_000;
        let diagnostics = diagnostics
            .into_iter()
            .filter(|diagnostic| diagnostic.severity == Severity::Error)
            .take(MAX_RETAINED_PROBLEMS)
            .cloned()
            .collect();
        Self::Problems {
            source,
            diagnostics,
        }
    }
}

/// Keeps at most one foreground and one save check, and the last two relevant verdicts.
#[derive(Default)]
pub(super) struct Verification {
    next: u64,
    /// Orders source events when the editor reports them.
    pub(super) source_revision: u64,
    /// Latest event confirmed to affect this workspace.
    pub(super) changed_source_revision: u64,
    running: BTreeMap<u64, Run>,
    latest: Option<Rc<Completed>>,
    success: Option<Rc<Completed>>,
    automatic_inputs: Option<CompilerInputs>,
    automatic_diagnostics: Arc<BTreeSet<PathBuf>>,
    shown: Option<SelectedRun>,
}

impl Session {
    pub(super) fn shows_verification(&self, shell: &Shell, view: &str) -> bool {
        shell.view_context::<ResultContext>(view) == Some(&ResultContext(self.id))
    }

    /// The context that makes a view show this project's displayed check or
    /// build result.
    pub(super) fn result_context(&self) -> NativeValue {
        NativeValue::new(ResultContext(self.id))
    }

    fn begin_verification(&mut self, mut run: Run) -> VerificationRun {
        self.verification.next += 1;
        run.source_revision = self.verification.source_revision;
        let sequence = self.verification.next;
        self.verification.running.insert(sequence, run);
        VerificationRun {
            session: self.id,
            sequence,
        }
    }
}

impl Run {
    fn new(
        project: &Project,
        scope: Scope,
        command: &'static str,
        build: Option<BuildConfiguration>,
        automatic: bool,
    ) -> Self {
        let coverage = match &scope {
            Scope::Project if automatic => format!("{} workspace, all targets", project.name),
            Scope::Project if command == "cargo build" => {
                format!("{} workspace defaults", project.name)
            }
            Scope::Project => format!("{} workspace", project.name),
            Scope::Unit(_) => format!("package {}", ProjectWorkspace::describe(project, &scope)),
            Scope::Units(_) => ProjectWorkspace::describe(project, &scope),
            Scope::Target { unit, .. } => {
                format!("{unit} · {}", ProjectWorkspace::describe(project, &scope))
            }
        };
        Self {
            command,
            scope,
            coverage,
            build,
            source_revision: 0,
            automatic,
            awaiting_sources: false,
            progress: None,
            invocation: None,
            source_error: None,
        }
    }

    fn scope_and_configuration(&self) -> String {
        match &self.build {
            Some(build) => match build
                .settings
                .get("target")
                .and_then(serde_json::Value::as_str)
            {
                Some(target) => format!("{} · {} · {target}", self.coverage, build.name),
                None => format!("{} · {}", self.coverage, build.name),
            },
            None => self.coverage.clone(),
        }
    }

    fn activity(&self) -> &'static str {
        if self.awaiting_sources {
            return "Check awaiting source ownership";
        }
        match self.command {
            "cargo build" => "Building",
            "cargo clippy" => "Checking with Clippy",
            _ => "Checking",
        }
    }

    fn output(&self) -> TextLog {
        let progress = self.progress.clone();
        (self.invocation.clone().into_iter())
            .chain(progress.map(|progress| TextLine::new(progress, Tone::Info)))
            .collect()
    }

    fn header(&self, outcome: &VerificationOutcome) -> TextLine {
        let text = format!(
            "{} {} · {}",
            self.operation(),
            outcome.label(),
            self.scope_and_configuration()
        );
        let tone = match outcome {
            VerificationOutcome::Passed => Tone::Info,
            _ => Tone::Warning,
        };
        TextLine::new(text, tone)
    }

    fn operation(&self) -> &'static str {
        match self.command {
            "cargo build" => "Build",
            "cargo clippy" => "Clippy",
            _ => "Check",
        }
    }
}

pub(super) fn cargo_action(provider: &str, action: &str) -> Option<&'static str> {
    if provider != "cargo" {
        return None;
    }
    match action {
        "build" => Some("cargo build"),
        CHECK => Some("cargo check"),
        _ => None,
    }
}

/// Whether an edited file can affect Cargo verification.
pub(super) fn is_cargo_input(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "rs")
        || path.file_name().is_some_and(|name| {
            matches!(
                name.to_str(),
                Some("Cargo.toml" | "Cargo.lock" | "rust-toolchain" | "rust-toolchain.toml")
            )
        })
        || path.ends_with(".cargo/config.toml")
        || path.ends_with(".cargo/config")
}

/// The originally requested scope, before any manifest or source save.
pub(super) struct VerificationRequest {
    session: u64,
    run: Run,
}

impl actions::RequestedAction {
    pub(super) fn verification(&self, scope: &Scope) -> Option<VerificationRequest> {
        Some(VerificationRequest {
            session: self.session?,
            run: Run::new(
                &self.project,
                scope.clone(),
                cargo_action(&self.project.provider, self.definition.id)?,
                self.build.clone(),
                false,
            ),
        })
    }
}

impl ProjectWorkspace {
    /// Associates a background Cargo check with the currently open session for this root.
    pub fn begin_save_check(
        &self,
        root: &Path,
        command: &'static str,
        build: Option<BuildConfiguration>,
    ) -> Option<VerificationRun> {
        let mut state = self.state.borrow_mut();
        let session = state.session_for_root_mut(root)?;
        let project = &session.current.as_ref()?.project;
        let run = Run::new(project, Scope::Project, command, build, true);
        Some(session.begin_verification(run))
    }

    /// Clears diagnostics from obsolete save-check settings. Known paths remain useful,
    /// but the old configuration cannot rule out additional inputs to the next check.
    pub fn invalidate_save_check(&self, root: &Path) {
        if let Some(session) = self.state.borrow_mut().session_for_root_mut(root) {
            session.background_problems = None;
            if let Some(inputs) = &mut session.verification.automatic_inputs {
                inputs.complete = false;
            }
        }
    }

    pub(super) fn begin_action_verification(
        &self,
        request: &actions::RequestedAction,
        scope: &Scope,
    ) -> Option<VerificationRun> {
        let request = request.verification(scope)?;
        let mut state = self.state.borrow_mut();
        Some(
            state
                .session_mut(request.session)?
                .begin_verification(request.run),
        )
    }

    pub(super) fn record_verification(
        &self,
        request: Option<VerificationRequest>,
        outcome: VerificationOutcome,
        explanation: Option<Explanation>,
    ) {
        if let Some(request) = request
            && let Some(session) = self.state.borrow_mut().session_mut(request.session)
        {
            let token = session.begin_verification(request.run);
            session
                .verification
                .finish(token, outcome, explanation, CompilerInputs::default());
        }
    }

    pub(super) fn cancel_preparation(&self, pending: &launch_save::PendingLaunch) {
        let text = format!(
            "Launch stopped while {}. Cargo never started.",
            pending.preparation_stage()
        );
        let log = TextLog::from_iter([TextLine::new(text, Tone::Warning)]);
        self.record_verification(
            pending.verification(),
            VerificationOutcome::Cancelled,
            Some(Explanation::Output(log)),
        );
    }

    /// Updates the named work still owned by this run.
    pub fn verification_progress(&self, token: VerificationRun, progress: String) {
        if let Some(session) = self.state.borrow_mut().session_mut(token.session) {
            session.verification.progress(token, progress);
        }
    }

    /// Records the first located compiler error as soon as this check reports it.
    pub fn verification_source_error(&self, token: VerificationRun, diagnostic: Diagnostic) {
        if let Some(session) = self.state.borrow_mut().session_mut(token.session) {
            session.verification.source_error(token, &diagnostic);
        }
    }

    /// Shows how a check was started, as the user would type it, with its output.
    pub fn record_save_check_command(&self, token: VerificationRun, process: &task::ProcessSpec) {
        let mut state = self.state.borrow_mut();
        let Some(session) = state.session_mut(token.session) else {
            return;
        };
        let provider = session.current.as_ref().and_then(|it| it.provider.clone());
        if let Some(run) = session.verification.running.get_mut(&token.sequence) {
            let typed = provider.map_or_else(|| process.clone(), |it| it.typed(process));
            let command = format!("> {}", typed.command_line());
            run.invocation = Some(TextLine::new(command, Tone::Muted));
        }
    }

    /// Discards superseded work. A later exit cannot publish a verdict for it.
    pub fn discard_verification(&self, token: VerificationRun) {
        if let Some(session) = self.state.borrow_mut().session_mut(token.session) {
            session.verification.running.remove(&token.sequence);
            if matches!(session.verification.shown, Some(SelectedRun::Running(sequence)) if sequence == token.sequence)
            {
                session.verification.shown = None;
            }
        }
    }

    /// Whether an outstanding automatic check already covers this saved revision.
    pub fn save_check_covers(&self, root: &Path, revision: u64) -> bool {
        self.state
            .borrow()
            .session_for_root(root)
            .is_some_and(|session| {
                session
                    .verification
                    .running
                    .values()
                    .any(|run| run.automatic && run.source_revision >= revision)
            })
    }

    /// Holds a finished check until pending saves can be compared to its starting revision.
    pub fn await_save_ownership(&self, token: VerificationRun) -> bool {
        let mut state = self.state.borrow_mut();
        let Some(session) = state.session_mut(token.session) else {
            return false;
        };
        let Some(run) = session.verification.running.get_mut(&token.sequence) else {
            return false;
        };
        run.awaiting_sources = session
            .refresh
            .cargo_sources
            .values()
            .any(|change| change.save_revision != 0);
        run.awaiting_sources
    }

    /// Publishes a save-check verdict and its explanation while its run still exists.
    pub fn finish_verification<'a>(
        &self,
        token: VerificationRun,
        outcome: VerificationOutcome,
        diagnostics: impl IntoIterator<Item = &'a Diagnostic>,
        inputs: CompilerInputs,
    ) -> bool {
        let mut state = self.state.borrow_mut();
        let Some(session) = state.session_mut(token.session) else {
            return false;
        };
        let Some(run) = session.verification.running.get(&token.sequence) else {
            return false;
        };
        let explanation = match outcome {
            VerificationOutcome::SourceErrors => {
                Some(Explanation::problems(run.command, diagnostics))
            }
            VerificationOutcome::Passed
            | VerificationOutcome::Incomplete
            | VerificationOutcome::Cancelled => Some(Explanation::Output(run.output())),
            _ => None,
        };
        let saw_all = matches!(
            outcome,
            VerificationOutcome::Passed | VerificationOutcome::SourceErrors
        );
        let finished = session
            .verification
            .finish(token, outcome, explanation, inputs);
        if finished && saw_all && session.task.is_none() {
            // What the last task found may be fixed since.
            session.problems.clear();
        }
        finished
    }
}

impl Verification {
    pub(super) fn progress(&mut self, token: VerificationRun, progress: String) {
        if let Some(run) = self.running.get_mut(&token.sequence) {
            run.progress = Some(progress);
        }
    }

    pub(super) fn source_error(&mut self, token: VerificationRun, diagnostic: &Diagnostic) {
        if let Some(run) = self.running.get_mut(&token.sequence)
            && run.source_error.is_none()
            && diagnostic.severity == Severity::Error
            && diagnostic.location.is_some()
        {
            run.source_error = Some(diagnostic.clone());
        }
    }

    pub(super) fn finish(
        &mut self,
        token: VerificationRun,
        outcome: VerificationOutcome,
        explanation: Option<Explanation>,
        mut inputs: CompilerInputs,
    ) -> bool {
        let Some(run) = self.running.remove(&token.sequence) else {
            return false;
        };
        if let Some(Explanation::Problems { diagnostics, .. }) = &explanation {
            // An unsuccessful compile can still identify inputs outside the package roots.
            Arc::make_mut(&mut inputs.paths).extend(diagnostics.iter().filter_map(|diagnostic| {
                diagnostic
                    .location
                    .as_ref()
                    .map(|location| location.file.clone())
            }));
        }
        let completed = Rc::new(Completed {
            sequence: token.sequence,
            run,
            outcome,
            explanation,
            inputs,
        });
        if completed.run.automatic {
            if completed.outcome == VerificationOutcome::Passed {
                self.automatic_inputs = Some(completed.inputs.clone());
                if completed.inputs.complete {
                    self.automatic_diagnostics = Arc::default();
                }
            } else {
                self.automatic_inputs
                    .get_or_insert_with(CompilerInputs::default)
                    .complete = false;
                if !completed.inputs.paths.is_empty() {
                    self.automatic_diagnostics = Arc::clone(&completed.inputs.paths);
                }
            }
        }
        if matches!(self.shown, Some(SelectedRun::Running(sequence)) if sequence == token.sequence)
        {
            self.shown = Some(SelectedRun::Completed(Rc::clone(&completed)));
        }
        let destination = if completed.outcome == VerificationOutcome::Passed {
            &mut self.success
        } else {
            &mut self.latest
        };
        if destination
            .as_ref()
            .is_none_or(|old| old.sequence < token.sequence)
        {
            *destination = Some(completed);
        }
        true
    }

    pub(super) fn contains_input(&self, path: &Path) -> bool {
        self.automatic_inputs
            .as_ref()
            .is_some_and(|inputs| inputs.paths.contains(path))
            || self.automatic_diagnostics.contains(path)
            || self
                .success
                .as_ref()
                .is_some_and(|success| success.inputs.paths.contains(path))
            || self
                .latest
                .as_ref()
                .is_some_and(|failed| failed.inputs.paths.contains(path))
            || self.running.values().any(|run| {
                run.source_error
                    .as_ref()
                    .and_then(|error| error.location.as_ref())
                    .is_some_and(|location| location.file == path)
            })
    }

    pub(super) fn inputs_may_be_missing(&self) -> bool {
        !self.running.is_empty()
            || self
                .automatic_inputs
                .as_ref()
                .is_some_and(|inputs| !inputs.complete)
            || self
                .success
                .as_ref()
                .is_none_or(|pass| !pass.inputs.complete)
            || self
                .failure()
                .is_some_and(|failure| !failure.inputs.complete)
    }

    fn failure(&self) -> Option<&Rc<Completed>> {
        self.latest.as_ref().filter(|failure| {
            self.success
                .as_ref()
                .is_none_or(|success| success.sequence < failure.sequence)
        })
    }

    fn result(&self) -> Option<&Rc<Completed>> {
        self.failure().or(self.success.as_ref())
    }

    fn running_with_source_errors(&self) -> Option<(&u64, &Run)> {
        self.running
            .iter()
            .rev()
            .find(|(_, run)| run.source_error.is_some())
    }

    fn show_result(&mut self) -> &'static str {
        self.shown = None;
        if let Some((&sequence, _)) = self.running_with_source_errors() {
            self.shown = Some(SelectedRun::Running(sequence));
            return VIEW_PROBLEMS;
        }
        if let Some(failure) = self.failure()
            && matches!(failure.explanation, Some(Explanation::Problems { .. }))
        {
            self.shown = Some(SelectedRun::Completed(Rc::clone(failure)));
            return VIEW_PROBLEMS;
        }
        if let Some((&sequence, run)) = self.running.last_key_value() {
            if run.automatic && self.running.values().all(|running| running.automatic) {
                self.shown = Some(SelectedRun::Running(sequence));
            }
            return VIEW_OUTPUT;
        }
        match self.result() {
            Some(completed) if completed.explanation.is_some() => {
                self.shown = Some(SelectedRun::Completed(Rc::clone(completed)));
                VIEW_OUTPUT
            }
            Some(completed) if completed.outcome.reason().is_some() => VIEW_HEALTH,
            _ => VIEW_OUTPUT,
        }
    }

    fn shown_result(&self) -> Option<&Completed> {
        match &self.shown {
            Some(SelectedRun::Completed(completed)) => Some(completed),
            _ => None,
        }
    }

    fn shown_running(&self) -> Option<&Run> {
        let Some(SelectedRun::Running(sequence)) = self.shown else {
            return None;
        };
        self.running.get(&sequence)
    }

    pub(super) fn shown_problems(&self) -> Option<(String, &'static str, &[Diagnostic])> {
        if let Some(run) = self.shown_running() {
            let diagnostic = run.source_error.as_ref()?;
            let source = if run.automatic { run.command } else { "Cargo" };
            return Some((
                run.header(&VerificationOutcome::SourceErrors).text,
                source,
                std::slice::from_ref(diagnostic),
            ));
        }
        let run = self.shown_result()?;
        let Some(Explanation::Problems {
            source,
            diagnostics,
        }) = &run.explanation
        else {
            return None;
        };
        Some((run.header().text, source, diagnostics))
    }

    pub(super) fn shown_output(&self) -> Option<(TextLine, TextLog)> {
        if let Some(run) = self.shown_running() {
            let text = format!("{} · {}", run.activity(), run.scope_and_configuration());
            return Some((TextLine::new(text, Tone::Info), run.output()));
        }
        let run = self.shown_result()?;
        let log = match &run.explanation {
            Some(Explanation::Output(log)) => log.clone(),
            Some(Explanation::Problems { diagnostics, .. }) => {
                let mut log = run.run.output();
                log.extend(diagnostics.iter().map(|diagnostic| {
                    TextLine::new(diagnostic.message.as_str(), diagnostic.severity.tone())
                }));
                log
            }
            None => {
                let mut log = run.run.output();
                if let Some(reason) = run.outcome.reason() {
                    log.push(TextLine::new(reason, Tone::Error));
                }
                log
            }
        };
        Some((run.header(), log))
    }

    /// The Cargo status. The status bar shows only the verdict or the work in
    /// progress; what that covers and what changed since is in words, and the
    /// scope, configuration and Cargo's own progress lines are detail.
    fn label(&self, session: &Session, shell: &Shell) -> StatusLabel {
        let failure = self.failure();
        let mut label = StatusLabel::new("");
        let mut shown = None;
        let mut parts = Vec::new();
        let mut details = Vec::new();
        if let Some((_, run)) = self.running_with_source_errors() {
            shown = Some(StatusPart::text(format!(
                "{} found errors",
                run.operation()
            )));
            parts.push(format!("{} source errors", run.operation()));
            label.mark(Severity::Error);
        }
        if let Some(failure) = failure {
            let verdict = format!("{} {}", failure.run.operation(), failure.outcome.label());
            shown.get_or_insert_with(|| match failure.outcome {
                VerificationOutcome::SourceErrors => {
                    StatusPart::text(format!("{} found errors", failure.run.operation()))
                }
                _ => StatusPart::text(&verdict),
            });
            if !parts.contains(&verdict) {
                parts.push(verdict);
            }
            match failure.outcome {
                VerificationOutcome::Passed | VerificationOutcome::Cancelled => {}
                VerificationOutcome::Incomplete => label.mark(Severity::Warning),
                _ => label.mark(Severity::Error),
            }
            details.push(failure.header().text);
            if let Some(reason) = failure.outcome.reason() {
                details.push(reason.to_owned());
            }
        }
        for run in self.running.values().rev() {
            shown.get_or_insert_with(|| StatusPart::text(run.activity()));
            parts.push(run.activity().to_owned());
            details.push(format!("{} · {}", run.activity(), run.coverage));
            if run.awaiting_sources {
                details.push(format!(
                    "{} finished. Resolving which saved files belong to this workspace.",
                    run.command
                ));
            } else {
                details.push(format!(
                    "{} · {}",
                    run.command,
                    run.scope_and_configuration()
                ));
                details.extend(run.progress.clone());
            }
            label
                .progress
                .get_or_insert_with(|| build_progress(run.progress.as_deref()));
        }
        if let Some(success) = self.success.as_ref() {
            let run = &success.run;
            let verdict = format!("{} {}", run.operation(), success.outcome.label());
            let mut last = verdict.clone();
            let dirty = shell.documents().iter().any(|tab| {
                tab.provider.session().is_some_and(|doc| {
                    let status = doc.status();
                    status.dirty || status.saving || status.external.is_some()
                }) && tab
                    .backing_file()
                    .into_iter()
                    .chain(tab.opened_paths())
                    .any(|path| session.owns_cargo_input(path))
            });
            if dirty {
                last.push_str(" · unsaved changes");
            }
            if self.changed_source_revision > run.source_revision {
                last.push_str(" · saved sources changed");
            }
            if session.refresh.cargo_inputs_error.is_none()
                && session
                    .refresh
                    .cargo_sources
                    .values()
                    .any(|change| change.revision != 0)
            {
                last.push_str(" · source ownership pending");
            }
            let build = session
                .configured
                .active_build()
                .map(|build| session.configured.effective_build(build));
            if run.build != build {
                last.push_str(" · configuration changed");
            }
            if run.scope != session.scope && !run.automatic {
                last.push_str(" · selection changed");
            }
            shown.get_or_insert_with(|| {
                if last == verdict {
                    StatusPart::icon("circle-check", verdict, Tone::Success)
                } else {
                    let outdated = format!("{} outdated", run.operation());
                    StatusPart::icon("circle-dashed", outdated, Tone::Muted)
                }
            });
            if failure.is_some() || !self.running.is_empty() {
                last.insert_str(0, "Last ");
            }
            details.push(format!("{last} · {}", run.scope_and_configuration()));
            parts.push(last);
            if !success.inputs.complete {
                details.push("Cargo's input list is incomplete. Edits in this workspace may affect the result.".into());
            }
        }
        if parts.is_empty() {
            parts.push("Unchecked".into());
            details.push("Cargo has not verified the saved sources in this workspace.".into());
        }
        if let Some(reason) = &session.refresh.cargo_inputs_error {
            shown = Some(StatusPart::text("Sources unknown"));
            parts.insert(0, "Source ownership lookup failed".into());
            details.insert(0, reason.clone());
            label.mark(Severity::Error);
        }
        label.text = format!("Cargo: {}", parts.join(" · "));
        label.parts = vec![
            shown.unwrap_or_else(|| StatusPart::icon("circle-dashed", "Not checked", Tone::Muted)),
        ];
        label.detail = Some(details.join("\n"));
        label
    }

    pub(super) fn integration_failure(&self) -> Option<(&str, &str, &Scope, bool)> {
        let failed = self.failure()?;
        let reason = failed.outcome.reason()?;
        let run = &failed.run;
        Some((run.command, reason, &run.scope, run.automatic))
    }
}

/// The share of a build done, from Cargo's `Building [=>  ] 3/10: …` line.
/// Other lines give no share.
fn build_progress(line: Option<&str>) -> StatusProgress {
    let count = line
        .and_then(|line| line.strip_prefix("Building ["))
        .and_then(|line| line.split_once(']'))
        .and_then(|(_, count)| count.trim().split(':').next())
        .and_then(|count| count.split_once('/'));
    match count
        .and_then(|(done, total)| Some((done.parse::<f32>().ok()?, total.parse::<f32>().ok()?)))
    {
        Some((done, total)) if total > 0. => StatusProgress::Known(done / total),
        _ => StatusProgress::Unknown,
    }
}

fn short(text: &str) -> String {
    text.chars().take(240).collect()
}

fn folder(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// What the status bar says about the open projects: which one is active when
/// there are several, a search for projects that is going on, and trouble with
/// finding or reading them. Nothing while one project is open and well.
fn workspace_label(state: &State) -> Option<StatusLabel> {
    let session = &state.active;
    let active = session.current.as_ref().map(|open| &open.project);
    let mut label = StatusLabel::new("");
    let mut notes = Vec::new();
    if let Some(discovery) = &state.pending {
        notes.push(format!("Discovering {}", folder(&discovery.directory)));
        label.detail = Some(discovery.directory.display().to_string());
        label.progress = Some(StatusProgress::Unknown);
    } else if let Some(failure) = state.discovery_failures.last() {
        notes.push(format!("Discovery failed: {}", failure.name()));
        label.mark(Severity::Error);
    }
    if session.refresh.error.is_some() {
        notes.push("Reload failed".to_owned());
        label.mark(Severity::Error);
    }
    if notes.is_empty() && state.others.is_empty() {
        return None;
    }
    if let Some(project) = active {
        label.text = format!("Workspace: {}", project.name);
        label.parts = vec![StatusPart::icon("folder", &project.name, Tone::Muted)];
        let root = || project.root.display().to_string();
        label.detail.get_or_insert_with(root);
    }
    for note in notes {
        if !label.text.is_empty() {
            label.text.push_str(" · ");
        }
        label.text.push_str(&note);
        label.parts.push(StatusPart::text(note));
    }
    (!label.text.is_empty()).then_some(label)
}

pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    workspace: &Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    let health = CommandId::literal("projects.show-health");
    let shown = Rc::clone(workspace);
    cx.status_indicator(
        "status.workspace",
        0,
        Some(StatusAction::Command(health)),
        move |_| workspace_label(&shown.state.borrow()),
    );
    let command = CommandId::literal("projects.show-cargo-status");
    let shown = Rc::clone(workspace);
    cx.command(command.clone(), "Show Cargo Status", move |cx| {
        let mut state = shown.state.borrow_mut();
        let session = &mut state.active;
        let view =
            if session.refresh.error.is_some() || session.refresh.cargo_inputs_error.is_some() {
                VIEW_HEALTH
            } else {
                session.verification.show_result()
            };
        if view != VIEW_HEALTH && session.verification.shown.is_some() {
            cx.shell
                .show_view_with_context(ViewId::literal(view), session.result_context());
        } else {
            cx.shell.show_view(ViewId::literal(view));
        }
        Ok(())
    })?;
    let menu = MenuId::literal(MENU_CARGO);
    cx.popup_menu(menu.clone(), "Cargo")?;
    cx.menu_item(
        menu.clone(),
        "result",
        "Show Last Result",
        command,
        None,
        10,
    )?;
    let shown = Rc::clone(workspace);
    cx.status_menu("status.cargo", 30, menu, move |shell| {
        let state = shown.state.borrow();
        let session = &state.active;
        let project = &session.current.as_ref()?.project;
        if project.provider != "cargo" {
            return None;
        }
        let mut label = session.verification.label(session, shell);
        if session.refresh.error.is_some() {
            label
                .text
                .insert_str("Cargo: ".len(), "Manifest or project reload failed · ");
            label.mark(Severity::Error);
        }
        if let Some(launch) = shown.preparing.borrow().as_ref()
            && let Some(owner) = launch.origin().and_then(|id| state.session(id))
            && let Some(open) = &owner.current
            && let Some(command) = cargo_action(&open.project.provider, launch.action.as_str())
        {
            let activity = if owner.id == session.id {
                format!("Preparing {command}")
            } else {
                format!("{}: Preparing {command}", open.project.name)
            };
            if owner.id == session.id
                && session.refresh.cargo_inputs_error.is_none()
                && session.refresh.error.is_none()
                && session.verification.failure().is_none()
                && session.verification.running_with_source_errors().is_none()
            {
                label
                    .text
                    .insert_str("Cargo: ".len(), &format!("{activity} · "));
                label.parts = vec![StatusPart::text(activity)];
            } else {
                label.text.push_str(" | ");
                label.text.push_str(&activity);
            }
            if let Some(detail) = &mut label.detail {
                detail.push_str(&format!("\nPreparing {command} for {}", open.project.name));
            }
            label.progress.get_or_insert(StatusProgress::Unknown);
        }
        Some(label)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_counted_build_line_is_known_progress() {
        assert_eq!(
            build_progress(Some("Building [=====>      ] 3/12: verify-alpha")),
            StatusProgress::Known(0.25)
        );
        assert_eq!(
            build_progress(Some(
                "Compiling verify-alpha v0.1.0 (/projects/verify-alpha)"
            )),
            StatusProgress::Unknown
        );
        assert_eq!(build_progress(None), StatusProgress::Unknown);
    }

    #[test]
    fn exit_zero_requires_a_complete_cargo_result() {
        let mut output = CargoOutput::default();
        assert!(matches!(
            output.verdict(&TaskOutcome::Exited(0), false),
            VerificationOutcome::Incomplete
        ));
        output.observe(&OutputLine {
            stream: task::Stream::Stdout,
            text: r#"{"reason":"build-finished","success":true}"#.into(),
            styles: Vec::new(),
            truncated: false,
        });
        assert!(matches!(
            output.verdict(&TaskOutcome::Exited(0), false),
            VerificationOutcome::Passed
        ));
        assert!(matches!(
            output.verdict(&TaskOutcome::Cancelled, false),
            VerificationOutcome::Cancelled
        ));
        assert!(matches!(
            output.verdict(&TaskOutcome::Exited(101), true),
            VerificationOutcome::SourceErrors
        ));
        output.observe(&OutputLine {
            stream: task::Stream::Stdout,
            text: r#"{"reason":"compiler-artifact""#.into(),
            styles: Vec::new(),
            truncated: true,
        });
        assert!(matches!(
            output.verdict(&TaskOutcome::Exited(0), false),
            VerificationOutcome::Passed
        ));
    }

    fn check(automatic: bool) -> Run {
        Run {
            command: "cargo check",
            scope: Scope::Project,
            coverage: "workspace".into(),
            build: None,
            source_revision: 0,
            automatic,
            awaiting_sources: false,
            progress: None,
            invocation: None,
            source_error: None,
        }
    }

    #[test]
    fn incomplete_foreground_inputs_remain_unknown_after_a_complete_automatic_check() {
        let mut session = Session::default();
        for automatic in [true, false] {
            let token = session.begin_verification(check(automatic));
            let inputs = CompilerInputs {
                paths: Arc::new(BTreeSet::from([PathBuf::from("src/main.rs")])),
                complete: automatic,
            };
            session
                .verification
                .finish(token, VerificationOutcome::Passed, None, inputs);
            assert_eq!(session.verification.inputs_may_be_missing(), !automatic);
        }
    }

    #[test]
    fn an_older_completion_cannot_clear_a_newer_failure() {
        let mut session = Session::default();
        let old = session.begin_verification(check(false));
        let newer = session.begin_verification(check(false));
        session.verification.finish(
            newer,
            VerificationOutcome::Failed("invalid manifest".into()),
            None,
            CompilerInputs::default(),
        );
        session.verification.finish(
            old,
            VerificationOutcome::Passed,
            None,
            CompilerInputs::default(),
        );
        assert_eq!(session.verification.show_result(), VIEW_HEALTH);
        let retry = session.begin_verification(check(false));
        assert!(session.verification.failure().is_some());
        session.verification.finish(
            retry,
            VerificationOutcome::Passed,
            None,
            CompilerInputs::default(),
        );
        assert!(session.verification.failure().is_none());
        assert!(!session.verification.finish(
            old,
            VerificationOutcome::Incomplete,
            None,
            CompilerInputs::default()
        ));
    }
}
