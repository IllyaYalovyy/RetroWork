//! Project action planning, task ownership and output.

use super::*;

impl ProjectWorkspace {
    pub(super) fn describe(project: &Project, scope: &Scope) -> String {
        match scope {
            Scope::Project => project.name.clone(),
            Scope::Unit(unit) => project
                .unit(unit)
                .map_or_else(|| unit.clone(), |unit| unit.name.clone()),
            Scope::Target { unit, target } => project
                .unit(unit)
                .and_then(|unit| unit.targets.iter().find(|item| &item.id == target))
                .map_or_else(
                    || target.clone(),
                    |target| format!("{} {}", target.kind.label(), target.name),
                ),
        }
    }

    /// Explains why an action cannot run against the current selection.
    pub(super) fn action_available(&self, action: &ActionId) -> Result<(), String> {
        let scope = self.state.borrow().active.scope.clone();
        self.available_on(action, &scope)
    }

    /// Explains why `action` cannot run on `scope` of the active project.
    pub(super) fn available_on(&self, action: &ActionId, scope: &Scope) -> Result<(), String> {
        if self.preparing.borrow().is_some() {
            return Err("an action is waiting for files to save; stop it first".into());
        }
        if self.is_running() {
            return Err("a task is already running; stop it first".into());
        }
        let state = self.state.borrow();
        if state.pending.is_some() {
            return Err("the project is still being opened".into());
        }
        match &state.active.current {
            Some(ProjectSession { project, provider }) => {
                let provider = provider
                    .as_ref()
                    .ok_or("this project has no build-tool provider")?;
                if !provider
                    .actions()
                    .iter()
                    .any(|definition| definition.id == action.as_str())
                {
                    return Err("the current provider does not support this action".into());
                }
                if !project.contains_scope(scope) {
                    return Err("the requested project item no longer exists".into());
                }
                provider.availability(project, action, scope)
            }
            _ => Err("no project is open; use File > Open Project".into()),
        }
    }

    /// Starts `action` on the selected scope. The command's `arguments`
    /// argument, a list of strings, goes to the program or test harness.
    pub(super) fn start(
        &self,
        action: &ActionId,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        #[derive(serde::Deserialize, Default)]
        #[serde(default, deny_unknown_fields)]
        struct Arguments {
            arguments: Vec<String>,
        }
        let Arguments { arguments } = match cx.args {
            Some(args) => serde_json::from_value(args.clone())
                .map_err(|error| CommandError::InvalidArguments(error.to_string()))?,
            None => Arguments::default(),
        };
        let scope = self.state.borrow().active.scope.clone();
        let launch = Launch {
            scope,
            base: arguments.clone(),
            arguments,
            run: None,
        };
        self.launch(action, launch, cx)
    }

    /// Runs a build on the saved scope using the configuration in effect now.
    pub(super) fn build(
        &self,
        launch: Launch,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.launch(&ActionId::BUILD, launch, cx)
    }

    /// The action and launch that Run starts: the active run configuration
    /// of the active project, or Run on the selected scope without one.
    fn run_request(&self) -> Result<(ActionId, Launch), String> {
        let state = self.state.borrow();
        let session = &state.active;
        let Some(run) = session.configured.active_run() else {
            let launch = Launch {
                scope: session.scope.clone(),
                arguments: Vec::new(),
                base: Vec::new(),
                run: None,
            };
            return Ok((ActionId::RUN, launch));
        };
        let project = &(session.current.as_ref())
            .ok_or("no project is open")?
            .project;
        let kind = (project.unit(&run.unit))
            .and_then(|unit| unit.targets.iter().find(|target| target.id == run.target))
            .map(|target| target.kind.clone())
            .ok_or_else(|| {
                format!(
                    "run configuration `{}`: the project has no target `{}` in `{}`",
                    run.name, run.target, run.unit
                )
            })?;
        let action = if kind == TargetKind::Test {
            ActionId::TEST
        } else {
            ActionId::RUN
        };
        let launch = Launch {
            scope: Scope::Target {
                unit: run.unit.clone(),
                target: run.target.clone(),
            },
            arguments: run.arguments.clone(),
            base: run.arguments.clone(),
            run: Some(run.clone()),
        };
        Ok((action, launch))
    }

    /// Explains why Run cannot start now.
    pub(super) fn run_available(&self) -> Result<(), String> {
        let (action, launch) = self.run_request()?;
        self.available_on(&action, &launch.scope)
    }

    /// Runs the active run configuration, or the selected target without one.
    pub(super) fn run(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (action, launch) = self.run_request().map_err(CommandError::Failed)?;
        self.launch(&action, launch, cx)
    }

    /// What reruns the last test run of the active project: its failed
    /// tests, the tests selected in Test Results, or all of it when nothing
    /// is selected there. Chosen tests run in the narrowest scope that holds
    /// only them, with the arguments the run had before any such choice, so
    /// reruns of reruns do not pile up test names. A rerun keeps the run
    /// configuration of the run.
    pub(super) fn rerun_request(&self, failed: bool) -> Result<Launch, String> {
        let state = self.state.borrow();
        let run = (state.active.tests.as_ref()).ok_or("no tests have run in this project yet")?;
        let Some(selection) = run.rerun(failed)? else {
            return Ok(run.launch.clone());
        };
        let provider = (state.active.current.as_ref())
            .and_then(|session| session.provider.as_ref())
            .ok_or("this project has no build-tool provider")?;
        let arguments =
            provider.select_tests(&run.launch.base, &selection.scope, &selection.tests)?;
        Ok(Launch {
            scope: selection.scope,
            arguments,
            base: run.launch.base.clone(),
            run: run.launch.run.clone(),
        })
    }

    pub(super) fn rerun(
        &self,
        failed: bool,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let launch = self.rerun_request(failed).map_err(CommandError::Failed)?;
        self.launch(&ActionId::TEST, launch, cx)
    }

    /// Plans `action` for `launch` with the build configuration in effect
    /// and starts it. Every action starts here, so all of them use the
    /// active build configuration the same way.
    fn launch(
        &self,
        action: &ActionId,
        launch: Launch,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.reload(cx);
        self.available_on(action, &launch.scope)
            .map_err(CommandError::Failed)?;
        let requested = self.requested_action(action, &launch)?;
        self.save_before_launch(action.clone(), launch, requested, cx)
    }

    /// Keeps the failed request for Project Health without replacing task results.
    fn record_build_failure(&self, action: &ActionId, launch: &Launch, reason: String) {
        if *action == ActionId::BUILD {
            self.state.borrow_mut().active.build_failure = Some((launch.clone(), reason));
        }
    }

    /// Captures selections without requiring the current manifest to validate them.
    pub(super) fn requested_action(
        &self,
        action: &ActionId,
        launch: &Launch,
    ) -> Result<RequestedAction, CommandError> {
        let state = self.state.borrow();
        let session = &state.active;
        let current = session
            .current
            .as_ref()
            .ok_or_else(|| CommandError::failed("no project is open"))?;
        let provider = current
            .provider
            .as_ref()
            .ok_or_else(|| CommandError::failed("this project has no build-tool provider"))?;
        let definition = provider
            .actions()
            .iter()
            .find(|definition| definition.id == action.as_str())
            .ok_or_else(|| CommandError::failed("provider does not declare this action"))?;
        let configured = &session.configured;
        let run = launch.run.as_ref();
        let build = match run.and_then(|run| run.build.as_deref()) {
            Some(name) => Some(configured.set.build(name).ok_or_else(|| {
                CommandError::failed(format!(
                    "the build configuration `{name}` of this run no longer exists"
                ))
            })?),
            None => configured.active_build(),
        };
        Ok(RequestedAction {
            project: Arc::clone(&current.project),
            provider: Arc::clone(provider),
            definition,
            build: build.map(|build| configured.effective_build(build)),
            directory: run.and_then(|run| configured.working_directory(run, &current.project.root)),
            environment: run
                .map(|run| configured.run_environment(run))
                .unwrap_or_default(),
        })
    }

    /// Checks and starts the request against the current project and provider facts.
    pub(super) fn start_requested(
        &self,
        action: &ActionId,
        launch: &Launch,
        requested: RequestedAction,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let planned = self
            .plan_action(action, launch, requested)
            .inspect_err(|error| {
                self.record_build_failure(action, launch, error.to_string());
            })?;
        self.spawn_action(action, launch, planned, cx)
    }

    fn plan_action(
        &self,
        action: &ActionId,
        launch: &Launch,
        requested: RequestedAction,
    ) -> Result<PreparedAction, CommandError> {
        let state = self.state.borrow();
        let configured = &state.active.configured;
        let RequestedAction {
            project,
            provider,
            definition,
            build,
            directory,
            mut environment,
        } = requested;
        let run = launch.run.as_ref();
        if let Some(run) = run {
            configured
                .set
                .check_run(run, &project)
                .map_err(CommandError::failed)?;
        }
        if let Some(build) = &build {
            configured
                .set
                .check_build(build, &project, Some(provider.as_ref()), &configured.facts)
                .map_err(CommandError::failed)?;
        }
        if let Some(directory) = &directory
            && !directory.is_dir()
        {
            return Err(CommandError::Failed(format!(
                "run configuration `{}`: working directory {} does not exist",
                run.map_or("", |run| run.name.as_str()),
                directory.display()
            )));
        }
        let request = Request {
            action,
            scope: &launch.scope,
            arguments: &launch.arguments,
            build: build.as_ref(),
            working_directory: directory.as_deref(),
            facts: &configured.facts,
        };
        let mut spec = provider
            .plan(&project, &request)
            .map_err(CommandError::Failed)?;
        let local = configured.local_names(
            build.as_ref().map(|build| build.name.as_str()),
            run.map(|run| run.name.as_str()),
        );
        if let Some(build) = &build {
            let mut variables = build.environment.clone();
            variables.append(&mut environment);
            environment = variables;
        }
        spec.env.extend(environment);
        Ok(PreparedAction {
            project,
            provider,
            definition,
            spec,
            build,
            local,
            warning: configured.error.clone(),
        })
    }

    /// Starts an admitted action after its editor revisions are on disk.
    fn spawn_action(
        &self,
        action: &ActionId,
        launch: &Launch,
        prepared: PreparedAction,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let PreparedAction {
            project,
            provider,
            definition,
            spec,
            build,
            local,
            warning,
        } = prepared;
        let target = Self::describe(&project, &launch.scope);
        let testing = *action == ActionId::TEST;
        let build_launch = (*action == ActionId::BUILD).then(|| launch.clone());

        let generation = {
            let mut state = self.state.borrow_mut();
            state.next_generation += 1;
            state.next_generation
        };
        let inbox = cx.services.inbox();
        let command_line = spec.command_line();
        let shown = shown_command(&spec, &project.root, &local);
        let handle = task::spawn(&spec, move |event| {
            // Interpreting happens here, off the UI thread.
            let update = match event {
                TaskEvent::Output(batch) => {
                    let lines = (batch.lines.iter())
                        .map(|line| provider.interpret(&project, line))
                        .collect();
                    Update::Output { lines, batch }
                }
                TaskEvent::Finished { outcome, duration } => Update::Finished { outcome, duration },
            };
            let _ = inbox.post_blocking(Box::new(move |cx| {
                if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
                    workspace.apply(generation, update, cx);
                }
            }));
        })
        .map_err(|reason| {
            self.record_build_failure(action, launch, reason.clone());
            CommandError::Failed(reason)
        })?;

        // The session changes only once the process runs, so a tool that
        // cannot start leaves the last results in place. Its events arrive
        // through the inbox after this returns.
        {
            let mut state = self.state.borrow_mut();
            let session = &mut state.active;
            session.generation = generation;
            session.output.clear();
            if let Some(warning) = warning {
                session.output.push(warning, Tone::Warning);
            }
            let configuration = match (&build, &launch.run) {
                (Some(build), Some(run)) => format!(
                    "Configuration: {} (run configuration {})",
                    build.name, run.name
                ),
                (Some(build), None) => format!("Configuration: {}", build.name),
                (None, Some(run)) => format!("Run configuration: {}", run.name),
                (None, None) => String::new(),
            };
            if !configuration.is_empty() {
                session.output.push(configuration, Tone::Muted);
            }
            session.output.push(format!("> {shown}"), Tone::Muted);
            session.problems.clear();
            session.selected_problem = None;
            if testing {
                session.tests = Some(testing::TestRun::new(
                    generation,
                    format!("{} {target}", definition.title),
                    command_line.clone(),
                    launch.clone(),
                ));
            }
        }
        let message = format!("{} {target}: running…", definition.title);
        cx.shell.trace_mut().record(
            "task.started",
            format!("{} {command_line}", definition.title),
        );
        cx.shell.set_status(message);
        cx.shell.show_view(ViewId::literal(if testing {
            VIEW_TESTS
        } else {
            VIEW_OUTPUT
        }));
        self.state.borrow_mut().active.task = Some(RunningTask {
            handle,
            action: definition,
            target,
            build: build_launch,
        });
        Ok(())
    }

    pub(super) fn apply(&self, generation: u64, update: Update, cx: &mut CommandContext<'_>) {
        let mut state = self.state.borrow_mut();
        let is_active = state.active.generation == generation;
        let session = if is_active {
            &mut state.active
        } else {
            let Some(session) = state
                .others
                .values_mut()
                .find(|session| session.generation == generation)
            else {
                return;
            };
            session
        };
        // Test events and captured lines belong only to the test run this task started.
        let mut tests = (session.tests.as_mut()).filter(|run| run.generation == generation);
        match update {
            Update::Output { lines, batch } => {
                for line in lines {
                    if let Some(run) = tests.as_mut() {
                        run.read(&line);
                    }
                    for item in line {
                        match item {
                            Interpretation::Line { text, tone } => session.output.push(text, tone),
                            Interpretation::Diagnostic(diagnostic) => {
                                session.problems.push(diagnostic);
                            }
                            Interpretation::Test(_) => {}
                        }
                    }
                }
                // Releases the runner to deliver the next batch.
                drop(batch);
            }
            Update::Finished { outcome, duration } => {
                let Some(running) = session.task.take() else {
                    return;
                };
                if let Some(run) = tests {
                    run.finish(outcome.clone());
                }
                let result = TaskResult {
                    action: running.action,
                    target: running.target,
                    outcome,
                    duration,
                };
                let summary = summary(&result, &session.problems);
                if let Some(launch) = running.build
                    && result.outcome != TaskOutcome::Cancelled
                {
                    session.build_failure = (!result.outcome.succeeded()).then(|| {
                        let mut reason = summary.clone();
                        if let Some(error) = session
                            .problems
                            .iter()
                            .find(|p| p.severity == Severity::Error)
                        {
                            reason.push_str(" · ");
                            reason.extend(error.message.chars().take(512));
                        }
                        (launch, reason)
                    });
                }
                cx.shell.trace_mut().record("task.finished", &summary);
                if is_active {
                    cx.shell.set_status(summary);
                }
                session.last = Some(result);
            }
        }
    }

    pub(super) fn stop(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if self.preparing.borrow_mut().take().is_some() {
            cx.shell
                .trace_mut()
                .record("launch.cancelled", "waiting for saves");
            cx.shell
                .set_status("Launch cancelled. Writes already requested will finish.");
            return Ok(());
        }
        let state = self.state.borrow();
        if let Some(discovery) = &state.pending {
            if !discovery.cancel() {
                cx.shell.set_status("Finishing project import");
                return Ok(());
            }
            cx.shell.set_status("Stopping project discovery…");
            return Ok(());
        }
        let running = state
            .active
            .task
            .as_ref()
            .or_else(|| {
                state
                    .others
                    .values()
                    .find_map(|session| session.task.as_ref())
            })
            .ok_or_else(|| CommandError::failed("nothing is running"))?;
        running.handle.cancel();
        cx.shell
            .trace_mut()
            .record("task.cancel", running.action.title);
        cx.shell.set_status(format!(
            "Stopping {} {}…",
            running.action.title, running.target
        ));
        Ok(())
    }

    pub(super) fn header(&self) -> TextLine {
        let state = self.state.borrow();
        let mut line = if let Some(running) = &state.active.task {
            TextLine {
                text: format!("{} {}: running", running.action.title, running.target),
                tone: Tone::Info,
            }
        } else if let Some(last) = &state.active.last {
            let tone = match last.outcome {
                TaskOutcome::Exited(0) => Tone::Info,
                TaskOutcome::Cancelled => Tone::Warning,
                _ => Tone::Error,
            };
            TextLine {
                text: summary(last, &state.active.problems),
                tone,
            }
        } else {
            TextLine {
                text: "No task has run yet.".to_owned(),
                tone: Tone::Muted,
            }
        };
        if state.active.output.dropped > 0 {
            line.text.push_str(&format!(
                " ({} earlier lines not kept)",
                state.active.output.dropped
            ));
        }
        line
    }
}

/// The workspace and configuration captured before any save or refresh.
pub(super) struct RequestedAction {
    pub(super) project: Arc<Project>,
    pub(super) provider: Arc<dyn ProjectProvider>,
    pub(super) definition: &'static ActionDefinition,
    build: Option<BuildConfiguration>,
    directory: Option<PathBuf>,
    environment: BTreeMap<String, String>,
}

impl RequestedAction {
    /// Reports whether the effective build or run settings changed while waiting.
    pub(super) fn same_configuration(&self, other: &Self) -> bool {
        self.build == other.build
            && self.directory == other.directory
            && self.environment == other.environment
    }
}

/// The process and reporting context for the scope and configuration the user requested.
struct PreparedAction {
    pub(super) project: Arc<Project>,
    pub(super) provider: Arc<dyn ProjectProvider>,
    pub(super) definition: &'static ActionDefinition,
    spec: task::ProcessSpec,
    pub(super) build: Option<BuildConfiguration>,
    local: BTreeSet<String>,
    warning: Option<String>,
}

/// What a launch runs: its scope, arguments and run configuration.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Launch {
    pub(crate) scope: Scope,
    /// Program arguments for Run, test harness arguments for Test.
    pub(crate) arguments: Vec<String>,
    /// The arguments before single tests were chosen for a rerun.
    pub(crate) base: Vec<String>,
    /// The run configuration it came from, if any.
    pub(crate) run: Option<RunConfiguration>,
}

/// The command line of `spec` as Build Output shows it: the working
/// directory when it is not the project root, the variables it sets, and
/// the program with its arguments. Values of the variables named in
/// `local` stay on this machine and are not shown.
pub(super) fn shown_command(
    spec: &task::ProcessSpec,
    root: &Path,
    local: &BTreeSet<String>,
) -> String {
    let mut parts = Vec::new();
    if spec.cwd != root {
        parts.push(format!(
            "cd {} &&",
            task::shell_word(&spec.cwd.to_string_lossy())
        ));
    }
    for (name, value) in &spec.env {
        if local.contains(name) {
            parts.push(format!("{name}=<value on this machine>"));
        } else {
            parts.push(format!("{name}={}", task::shell_word(value)));
        }
    }
    parts.push(spec.command_line());
    parts.join(" ")
}

/// One line describing how a task ended, e.g.
/// `Build app: failed (exit code 101) after 1.2 s; 2 errors, 1 warning`.
pub(super) fn summary(result: &TaskResult, problems: &[Diagnostic]) -> String {
    let state = match &result.outcome {
        TaskOutcome::Exited(0) => "succeeded".to_owned(),
        TaskOutcome::Exited(code) => format!("failed (exit code {code})"),
        TaskOutcome::Signalled(signal) => format!("failed (signal {signal})"),
        TaskOutcome::Cancelled => "cancelled".to_owned(),
    };
    let mut text = format!(
        "{} {}: {state} after {:.1} s",
        result.action.title,
        result.target,
        result.duration.as_secs_f64()
    );
    let count = |severity| {
        problems
            .iter()
            .filter(|problem| problem.severity == severity)
            .count()
    };
    let (errors, warnings) = (count(Severity::Error), count(Severity::Warning));
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    if errors + warnings > 0 {
        text.push_str(&format!(
            "; {}, {}",
            plural(errors, "error"),
            plural(warnings, "warning")
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shown_command_splits_back_and_hides_values_of_this_machine() {
        let mut spec = task::ProcessSpec::new("cargo", "/work/my data")
            .args(["run", "--", "$HOME", "it's", "*"]);
        spec.env.insert("GREETING".into(), "two words".into());
        spec.env.insert("TOKEN".into(), "secret".into());
        let local = BTreeSet::from(["TOKEN".to_owned()]);
        let shown = shown_command(&spec, Path::new("/work"), &local);
        assert!(!shown.contains("secret"), "{shown}");
        assert_eq!(
            shlex::split(&shown).unwrap(),
            [
                "cd",
                "/work/my data",
                "&&",
                "GREETING=two words",
                "TOKEN=<value",
                "on",
                "this",
                "machine>",
                "cargo",
                "run",
                "--",
                "$HOME",
                "it's",
                "*"
            ]
        );
        // In the project root no directory is shown.
        let spec = task::ProcessSpec::new("cargo", "/work").args(["build"]);
        assert_eq!(
            shown_command(&spec, Path::new("/work"), &local),
            "cargo build"
        );
    }
}
