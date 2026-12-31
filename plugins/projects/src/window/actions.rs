//! Project action planning, task ownership and output.

use std::time::Instant;

use retrowork_host::{Stop, work::Told};
use retrowork_platform::counted;
use serde::{Deserialize, Serialize};

use super::covering::Covering;
use super::*;
use crate::{
    ActionDefinition, ActionId, BuildConfiguration, CompilerInputs, DebugTest, Diagnostic,
    Interpretation, Project, ProjectProvider, Request, RunConfiguration, Scope, SourceRunnable,
    Target, TargetKind, TestConfiguration, VerificationOutcome,
    configurations::Launched,
    run::{Found, RunTool, ShowDocumentation, ToolEnd, ToolEvent, Wanted},
    trial::scope_for_changes,
    window::{module_tests::BatchRun, source_tests::SourceItem, terminal::TerminalProgram},
};

/// How many units a label names before it only counts them.
const MAX_NAMES: usize = 3;
pub(super) const NOT_OPEN: &str = "Open the project of these changes first";

impl ProjectWorkspace {
    pub(super) fn describe(project: &Project, scope: &Scope) -> String {
        match scope {
            Scope::Project => project.name.clone(),
            Scope::Units(units) if units.len() > MAX_NAMES => counted(units.len(), "package"),
            Scope::Unit(_) | Scope::Units(_) => {
                let names = scope.units().iter().map(|id| {
                    let unit = project.unit(id);
                    unit.map_or(id.as_str(), |unit| unit.name.as_str())
                });
                names.collect::<Vec<_>>().join(", ")
            }
            Scope::Target { unit, target } => project
                .unit(unit)
                .and_then(|unit| unit.targets.iter().find(|item| &item.id == target))
                .map_or_else(|| target.clone(), Target::label),
        }
    }

    /// `scope` with its project, such as `bin app (workspace)`, and with its
    /// package when the project has several, such as `test checks (alpha,
    /// test-names)`; the project's name alone for the whole project.
    pub(super) fn scope_label(project: &Project, scope: &Scope) -> String {
        let name = Self::describe(project, scope);
        match scope {
            Scope::Project => name,
            Scope::Target { unit, .. } if project.units.len() > 1 => {
                let package = Self::describe(project, &Scope::Unit(unit.clone()));
                format!("{name} ({package}, {})", project.name)
            }
            _ => format!("{name} ({})", project.name),
        }
    }

    /// What `title`, Build, Run or Test, on the selection would start now, such as
    /// `Build bin app (app, workspace) with Debug`.
    pub(super) fn describe_selection_action(&self, title: &str) -> String {
        let state = self.state.borrow();
        let session = &state.active;
        let Some(current) = &session.current else {
            return title.to_owned();
        };
        let target = Self::scope_label(&current.project, &session.scope);
        match session.configured.active_build() {
            Some(build) => format!("{title} {target} with {}", build.name),
            None => format!("{title} {target}"),
        }
    }

    /// What Run would start now: the active run configuration and its target,
    /// such as `Run Slow greeting: bin slow (slow, workspace) with Debug`, or the
    /// selection.
    pub(super) fn describe_run(&self) -> String {
        let state = self.state.borrow();
        let session = &state.active;
        let configured = &session.configured;
        let Some(name) = configured.local.active_run.as_deref() else {
            return self.describe_selection_action("Run");
        };
        let launch = Self::configured_run(session, name);
        let (Some(current), Ok((action, launch))) = (&session.current, launch) else {
            return format!("Run {name}");
        };
        let title = if action == ActionId::TEST {
            "Test"
        } else {
            "Run"
        };
        let in_terminal =
            action == ActionId::RUN && launch.run.as_ref().is_some_and(|run| run.terminal);
        launch.describe_with(
            title,
            &current.project,
            launch.build_name(configured),
            in_terminal,
        )
    }

    /// What `title`, Test or Test with Coverage, would start now: the active test
    /// configuration, such as `Test Quick: lib core (core, workspace) with Release, 3
    /// tests`, or the selection.
    pub(super) fn describe_test(&self, title: &str) -> String {
        let state = self.state.borrow();
        let session = &state.active;
        let Some(name) = session.configured.local.active_test.as_deref() else {
            return self.describe_selection_action(title);
        };
        let launch = Self::configured_test(session, name);
        let (Some(current), Ok((_, launch))) = (&session.current, launch) else {
            return format!("{title} {name}");
        };
        let build = launch.build_name(&session.configured);
        let what = launch.describe_with(title, &current.project, build, false);
        match &launch.selected_tests {
            Some(chosen) => format!("{what}, {}", counted(chosen.names.len(), "test")),
            None => what,
        }
    }

    /// Explains why an action cannot run against the current selection.
    pub(super) fn action_available(&self, action: &ActionId) -> Result<(), String> {
        let scope = self.state.borrow().active.scope.clone();
        self.available_on(action, &scope)
    }

    /// Explains why `action` cannot run on `scope` of the active project.
    pub(super) fn available_on(&self, action: &ActionId, scope: &Scope) -> Result<(), String> {
        self.idle()?;
        Self::available_in(&self.state.borrow().active, action, scope)
    }

    pub(super) fn idle(&self) -> Result<(), String> {
        if self.preparing.borrow().is_some() {
            return Err("an action is waiting for files to save; stop it first".into());
        }
        if self.is_running() {
            return Err("a task is already running; stop it first".into());
        }
        if self.state.borrow().pending.is_some() {
            return Err("the project is still being opened".into());
        }
        Ok(())
    }

    fn available_in(session: &Session, action: &ActionId, scope: &Scope) -> Result<(), String> {
        Self::supported_in(session, action, scope)
    }

    /// Explains why `action` cannot run on `scope` of the session's project
    /// as the project is, whatever else is going on.
    pub(super) fn supported_in(
        session: &Session,
        action: &ActionId,
        scope: &Scope,
    ) -> Result<(), String> {
        let current = session
            .current
            .as_ref()
            .ok_or("no project is open; use File > Open Folder")?;
        let provider = current
            .provider
            .as_ref()
            .ok_or("this project has no build-tool provider")?;
        if !provider
            .actions()
            .iter()
            .any(|definition| definition.id == action.as_str())
        {
            return Err("the current provider does not support this action".into());
        }
        if !current.project.contains_scope(scope) {
            return Err("the requested project item no longer exists".into());
        }
        provider.availability(&current.project, action, scope)
    }

    /// Checks what a source has against the open project that owns it.
    pub(super) fn source_action_available(
        &self,
        root: &Path,
        action: &ActionId,
        scope: &Scope,
    ) -> Result<(), String> {
        self.source_session(root, action, scope).map(drop)
    }

    fn source_session(&self, root: &Path, action: &ActionId, scope: &Scope) -> Result<u64, String> {
        self.idle()?;
        let state = self.state.borrow();
        let session = std::iter::once(&state.active)
            .chain(state.others.values())
            .find(|session| {
                session
                    .current
                    .as_ref()
                    .is_some_and(|current| current.project.root == root)
            })
            .ok_or("open the project of this source first")?;
        Self::available_in(session, action, scope)?;
        Ok(session.id)
    }

    /// Starts what a source has through the project's regular save and task pipeline.
    /// Its explicit scope and arguments take precedence over tree selection.
    pub(super) fn launch_source(
        &self,
        item: SourceItem,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let action = item.action();
        if matches!(item.runnable, SourceRunnable::TestModule(_))
            && !matches!(item.scope, Scope::Target { .. })
        {
            return Err(CommandError::failed(
                "a test module requires one test target",
            ));
        }
        let id = self
            .source_session(&item.root, &action, &item.scope)
            .map_err(CommandError::failed)?;
        self.state.borrow_mut().activate(id)?;
        let source = match item.runnable {
            // The features and the run configuration count only for a test that was
            // chosen beside its line.
            SourceRunnable::Test(name, _) => SourceRunnable::Item(name),
            other => other,
        };
        let launch = Launch {
            base: item.arguments.clone(),
            arguments: item.arguments,
            source: Some(source),
            ..Launch::of(item.scope)
        };
        self.launch(&action, launch, cx)
    }

    /// Checks that the active run configuration can launch the pointed test.
    pub(super) fn source_test_available(
        &self,
        action: &ActionId,
        test: SourceItem,
    ) -> Result<(), String> {
        let id = self.source_session(&test.root, action, &test.scope)?;
        self.source_test_request(id, test).map(drop)
    }

    /// Runs or debugs one exact source test with the features that it needs, using the
    /// active run configuration of its owning project when it names the same target.
    pub(super) fn launch_source_test(
        &self,
        test: SourceItem,
        cx: &mut CommandContext<'_>,
        debugger: Option<impl Fn(DebugProgram, &mut CommandContext<'_>) + 'static>,
    ) -> Result<(), CommandError> {
        let action = if debugger.is_some() {
            ActionId::DEBUG_TEST
        } else {
            ActionId::TEST
        };
        let id = self
            .source_session(&test.root, &action, &test.scope)
            .map_err(CommandError::failed)?;
        self.state.borrow_mut().activate(id)?;
        let launch = self
            .source_test_request(id, test)
            .map_err(CommandError::failed)?;
        if let Some(ready) = debugger {
            self.build_debug(action, launch, cx, ready)
        } else {
            self.launch(&action, launch, cx)
        }
    }

    fn source_test_request(&self, id: u64, test: SourceItem) -> Result<Launch, String> {
        let SourceItem {
            runnable,
            scope,
            mut arguments,
            ..
        } = test;
        let state = self.state.borrow();
        let session = state.session(id).ok_or("the project of the test closed")?;
        let current = session
            .current
            .as_ref()
            .ok_or("the project of the test closed")?;
        let provider = current.provider.as_ref().ok_or("no build-tool provider")?;
        let run = session.configured.local.active_run.as_deref().map(|configured| {
            let run = session.configured.set.run(configured)
                .ok_or_else(|| format!("run configuration `{configured}` is missing"))?;
            session.configured.set.check_run(run, &current.project)?;
            if !matches!(&scope, Scope::Target { unit, target } if *unit == run.unit && *target == run.target) {
                return Err("Run configuration selects a different target".to_owned());
            }
            Ok(run.clone())
        }).transpose()?;
        if let Some(run) = &run {
            arguments = provider
                .source_test_arguments(&run.arguments, &scope, &arguments)
                .map_err(|reason| format!("run configuration `{}`: {reason}", run.name))?;
        }
        Ok(Launch {
            base: arguments.clone(),
            arguments,
            run,
            source: Some(runnable),
            ..Launch::of(scope)
        })
    }

    /// Explains why [`Self::rerun_last`] cannot start now.
    pub(super) fn rerun_last_available(&self) -> Result<(), String> {
        let state = self.state.borrow();
        let last = state.last_launch.as_ref();
        self.can_repeat(last.ok_or("nothing was built, run or tested yet")?)
    }

    /// Builds, runs or tests again what was last, with the configuration and the tests
    /// that it had.
    pub(super) fn rerun_last(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.rerun_last_available().map_err(CommandError::Failed)?;
        let last = self.state.borrow().last_launch.clone();
        self.repeat(last.expect("checked above"), None, cx)
    }

    /// What Rerun Last would start now, such as `Rerun Last: Test lib checks (checks,
    /// workspace) with Release, 3 tests`.
    pub(super) fn describe_rerun_last(&self) -> String {
        let state = self.state.borrow();
        let described = state.last_launch.as_ref().and_then(|last| {
            let current = state.session_for_root(&last.root)?.current.as_ref()?;
            let actions = current.provider.as_ref()?.actions();
            let action = (actions.iter()).find(|action| action.id == last.action.as_str())?;
            Some(last.describe(action.title, &current.project))
        });
        match described {
            Some(described) => format!("Rerun Last: {described}"),
            None => "Rerun Last".into(),
        }
    }

    /// Checks that nothing runs and that the project of `last` is open and has what it
    /// ran.
    fn can_repeat(&self, last: &LastLaunch) -> Result<(), String> {
        self.idle()?;
        let state = self.state.borrow();
        let session = state.session_for_root(&last.root).ok_or_else(|| {
            let root = last.root.display();
            format!("the project of the last action is not open: {root}")
        })?;
        Self::available_in(session, &last.action, &last.launch.scope)
    }

    /// Starts `last` again in its project, with the configuration that it had.
    fn repeat(
        &self,
        last: LastLaunch,
        debug: Option<DebugReady>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let not_open = || CommandError::failed("the project of the last action is not open");
        let requested = {
            let mut state = self.state.borrow_mut();
            let id = (state.session_for_root(&last.root))
                .ok_or_else(not_open)?
                .id;
            state.activate(id)?;
            let current = state.active.current.as_ref().ok_or_else(not_open)?;
            let provider = current.provider.as_ref().ok_or_else(not_open)?;
            RequestedAction {
                session: Some(id),
                settings: last.settings,
                frozen: true,
                debug,
                in_terminal: last.in_terminal,
                ..RequestedAction::plain(current, declared(provider.as_ref(), &last.action)?)?
            }
        };
        self.save_before_launch(last.action, last.launch, requested, cx)
    }

    /// Explains why `action` cannot run now on what changed below `root`.
    pub fn available_for_changes(&self, action: &ActionId, root: &Path) -> Result<(), String> {
        self.idle()?;
        let state = self.state.borrow();
        let session = state.session_near(root).ok_or(NOT_OPEN)?;
        Self::available_in(session, action, &Scope::Project)
    }

    /// Starts `action`, which runs tests, on the units whose tests can run the
    /// code in `files`. These are the changed files below `root`.
    pub fn start_for_changes(
        &self,
        action: &ActionId,
        root: &Path,
        files: &[PathBuf],
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let id = self.state.borrow().session_near(root).map(|near| near.id);
        let id = id.ok_or_else(|| CommandError::failed(NOT_OPEN))?;
        self.state.borrow_mut().activate(id)?;
        let scope = match &self.state.borrow().active.current {
            Some(open) => scope_for_changes(&open.project, open.provider.as_deref(), files),
            None => Err(NOT_OPEN.into()),
        };
        let scope = scope.map_err(CommandError::failed)?;
        self.start_on_scope(action, scope, Vec::new(), cx)
    }

    /// Starts `action` on the selected scope. The command's `arguments`
    /// argument, a list of strings, goes to the program or test harness. Test starts the
    /// active test configuration instead, unless it gets arguments or `selection` is true.
    pub(super) fn start(
        &self,
        action: &ActionId,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        #[derive(serde::Deserialize, Default)]
        #[serde(default, deny_unknown_fields)]
        struct Arguments {
            arguments: Vec<String>,
            selection: bool,
        }
        let Arguments {
            arguments,
            selection,
        } = match cx.args {
            Some(args) => serde_json::from_value(args.clone())
                .map_err(|error| CommandError::InvalidArguments(error.to_string()))?,
            None => Arguments::default(),
        };
        if *action == ActionId::TEST && arguments.is_empty() {
            let launch = self.test_request(selection).map_err(CommandError::Failed)?;
            return self.launch(action, launch, cx);
        }
        let scope = self.state.borrow().active.scope.clone();
        self.start_on_scope(action, scope, arguments, cx)
    }

    pub(super) fn start_on_scope(
        &self,
        action: &ActionId,
        scope: Scope,
        arguments: Vec<String>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let launch = Launch {
            base: arguments.clone(),
            arguments,
            ..Launch::of(scope)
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
    fn run_request(&self, selected: bool) -> Result<(ActionId, Launch), String> {
        let state = self.state.borrow();
        let session = &state.active;
        let Some(name) = session
            .configured
            .local
            .active_run
            .as_deref()
            .filter(|_| !selected)
        else {
            return Ok((ActionId::RUN, Launch::of(session.scope.clone())));
        };
        Self::configured_run(session, name)
    }

    /// What Test and Test with Coverage run: the active test configuration of the active
    /// project, or the tests of the selected scope without one.
    fn test_request(&self, selected: bool) -> Result<Launch, String> {
        let state = self.state.borrow();
        let session = &state.active;
        match session.configured.local.active_test.as_deref() {
            Some(name) if !selected => {
                Self::configured_test(session, name).map(|(_, launch)| launch)
            }
            _ => Ok(Launch::of(session.scope.clone())),
        }
    }

    /// Explains why `action`, Test or Test with Coverage, cannot start now.
    pub(super) fn test_available(&self, action: &ActionId, selected: bool) -> Result<(), String> {
        self.available_on(action, &self.test_request(selected)?.scope)
    }

    /// What the test configuration `name` starts. Fails when the project no longer has
    /// what it names.
    pub(super) fn configured_test(
        session: &Session,
        name: &str,
    ) -> Result<(ActionId, Launch), String> {
        let test = session.configured.set.test(name).ok_or_else(|| {
            format!("Test configuration `{name}` is missing. Choose a test configuration.")
        })?;
        let current = session.current.as_ref().ok_or("no project is open")?;
        if let Some(reason) = test.problem(&current.project) {
            return Err(reason);
        }
        let mut launch = Launch {
            arguments: test.arguments.clone(),
            base: test.arguments.clone(),
            test: Some(test.clone()),
            source: test.module.clone().map(SourceRunnable::TestModule),
            ..Launch::of(test.scope())
        };
        if !test.tests.is_empty() {
            let provider =
                (current.provider.as_ref()).ok_or("this project has no build-tool provider")?;
            let chosen = provider.select_tests(&test.arguments, &launch.scope, &test.tests);
            // One target can run in batches more tests than one invocation takes.
            let batched = chosen.is_err() && matches!(launch.scope, Scope::Target { .. });
            if !batched {
                launch.arguments = chosen?;
            }
            launch.selected_tests = Some(SelectedTests {
                names: test.tests.clone(),
                batched,
            });
        }
        Ok((ActionId::TEST, launch))
    }

    /// What the run configuration `name` starts: Test for a test target, Run
    /// otherwise. Fails when the project no longer has its target.
    pub(super) fn configured_run(
        session: &Session,
        name: &str,
    ) -> Result<(ActionId, Launch), String> {
        let run = session.configured.set.run(name).ok_or_else(|| {
            format!("Run configuration `{name}` is missing. Choose a run configuration.")
        })?;
        let project = &(session.current.as_ref())
            .ok_or("no project is open")?
            .project;
        let kind = (project.unit(&run.unit))
            .and_then(|unit| unit.targets.iter().find(|target| target.id == run.target))
            .map(|target| target.kind.clone())
            .ok_or_else(|| run.missing_target(project).unwrap_or_default())?;
        let action = if kind == TargetKind::Test {
            ActionId::TEST
        } else {
            ActionId::RUN
        };
        let launch = Launch {
            arguments: run.arguments.clone(),
            base: run.arguments.clone(),
            run: Some(run.clone()),
            ..Launch::of(Scope::Target {
                unit: run.unit.clone(),
                target: run.target.clone(),
            })
        };
        Ok((action, launch))
    }

    /// Explains why Run cannot start now.
    pub(super) fn run_available(&self, selected: bool) -> Result<(), String> {
        let (action, launch) = self.run_request(selected)?;
        self.available_on(&action, &launch.scope)
    }

    /// Shows programs that run in a terminal with `start` from now on.
    pub fn show_programs(&self, start: impl Fn(TerminalProgram, &mut Shell) + 'static) {
        let terminals = Caller::now();
        *self.terminal.borrow_mut() = Some(Rc::new(move |program, shell| {
            let _ = terminals.call(|| start(program, shell));
        }));
    }

    /// Explains why [`Self::run_in_terminal`] cannot start now.
    pub fn run_in_terminal_available(&self) -> Result<(), String> {
        let launch = self.terminal_request()?;
        self.available_on(&ActionId::RUN, &launch.scope)
    }

    /// Runs what Run would start, but in a terminal, where the program can read
    /// what the user types.
    pub fn run_in_terminal(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let launch = self.terminal_request().map_err(CommandError::Failed)?;
        self.available_on(&ActionId::RUN, &launch.scope)
            .map_err(CommandError::Failed)?;
        let mut requested = self.requested_action(&ActionId::RUN, &launch)?;
        requested.in_terminal = true;
        self.save_before_launch(ActionId::RUN, launch, requested, cx)
    }

    fn terminal_request(&self) -> Result<Launch, String> {
        let (action, launch) = self.run_request(false)?;
        if action != ActionId::RUN {
            return Err("tests do not run in the terminal".into());
        }
        Ok(launch)
    }

    /// Runs the active run configuration, or the selected target without one.
    pub(super) fn run(
        &self,
        selected: bool,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (action, launch) = self.run_request(selected).map_err(CommandError::Failed)?;
        self.launch(&action, launch, cx)
    }

    pub(super) fn test_with_coverage(
        &self,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let launch = self.test_request(false).map_err(CommandError::Failed)?;
        self.launch(&ActionId::COVERAGE, launch, cx)
    }

    fn debug_request(&self, selected: bool) -> Result<Launch, String> {
        let (action, mut launch) = self.run_request(selected)?;
        if action != ActionId::RUN {
            return Err("select a binary or example to debug".into());
        }
        let project = self.project().ok_or("no project is open")?;
        if !matches!(launch.scope, Scope::Target { .. }) {
            let mut choices = project
                .units
                .iter()
                .filter(|unit| {
                    let chosen = launch.scope.units();
                    chosen.is_empty() || chosen.contains(&unit.id)
                })
                .flat_map(|unit| unit.targets.iter().map(move |target| (unit, target)))
                .filter(|(_, target)| target.kind == TargetKind::Binary);
            let (unit, target) = choices
                .next()
                .ok_or("select a binary or example to debug")?;
            if choices.next().is_some() {
                return Err("select a binary or example to debug".into());
            }
            launch.scope = Scope::Target {
                unit: unit.id.clone(),
                target: target.id.clone(),
            };
        }
        Ok(launch)
    }

    /// Explains why a debug build cannot start now.
    pub fn debug_available(&self, selected: bool) -> Result<(), String> {
        let launch = self.debug_request(selected)?;
        self.available_on(&ActionId::DEBUG, &launch.scope)
    }

    /// Builds the Run selection after the shared workspace save checks.
    /// Delivers the executable and its runtime settings only on build success.
    pub fn debug(
        &self,
        selected: bool,
        cx: &mut CommandContext<'_>,
        ready: impl Fn(DebugProgram, &mut CommandContext<'_>) + 'static,
    ) -> Result<(), CommandError> {
        let launch = self.debug_request(selected).map_err(CommandError::failed)?;
        self.build_debug(ActionId::DEBUG, launch, cx, ready)
    }

    /// Explains why the selected test result cannot be debugged now.
    pub fn debug_test_available(&self) -> Result<(), String> {
        let launch = self.debug_test_request()?;
        self.available_on(&ActionId::DEBUG_TEST, &launch.scope)
    }

    fn debug_test_request(&self) -> Result<Launch, String> {
        let state = self.state.borrow();
        let run = state
            .active
            .tests
            .as_ref()
            .ok_or("run tests and select a result first")?;
        let provider = (state.active.current.as_ref())
            .and_then(|current| current.provider.as_ref())
            .ok_or("this project has no build-tool provider")?;
        let (scope, name) = run.chosen_test()?;
        let mut launch = Launch::debugging(provider.debug_test(scope, name)?);
        launch.run.clone_from(&run.launch.run);
        launch.test.clone_from(&run.launch.test);
        Ok(launch)
    }

    /// Builds and debugs the single result selected in Test Results.
    pub fn debug_test(
        &self,
        cx: &mut CommandContext<'_>,
        ready: impl Fn(DebugProgram, &mut CommandContext<'_>) + 'static,
    ) -> Result<(), CommandError> {
        let launch = self.debug_test_request().map_err(CommandError::failed)?;
        self.build_debug(ActionId::DEBUG_TEST, launch, cx, ready)
    }

    /// What debugs a test in a source, without a run configuration, and its session.
    pub(super) fn debug_source_request(&self, test: &SourceItem) -> Result<(u64, Launch), String> {
        let SourceRunnable::Test(name, _) = &test.runnable else {
            return Err("place the cursor inside a single test".into());
        };
        let id = self.source_session(&test.root, &ActionId::DEBUG_TEST, &test.scope)?;
        let state = self.state.borrow();
        let provider = (state.session(id))
            .and_then(|session| session.current.as_ref()?.provider.as_ref())
            .ok_or("no build-tool provider")?;
        let debugged = provider.debug_test(Some(&test.scope), name)?;
        Ok((id, Launch::debugging(debugged)))
    }

    /// Builds one test in a source and delivers it like [`Self::debug`].
    pub(super) fn debug_source(
        &self,
        test: &SourceItem,
        cx: &mut CommandContext<'_>,
        ready: impl Fn(DebugProgram, &mut CommandContext<'_>) + 'static,
    ) -> Result<(), CommandError> {
        let (id, launch) = (self.debug_source_request(test)).map_err(CommandError::Failed)?;
        self.state.borrow_mut().activate(id)?;
        self.build_debug(ActionId::DEBUG_TEST, launch, cx, ready)
    }

    /// Explains why [`Self::debug_again`] cannot start now.
    pub fn debug_again_available(&self) -> Result<(), String> {
        let state = self.state.borrow();
        self.can_repeat(
            state
                .last_debug
                .as_ref()
                .ok_or("nothing was debugged yet")?,
        )
    }

    /// Builds what was debugged last and delivers it like [`Self::debug`], with the
    /// configuration that it had.
    pub fn debug_again(
        &self,
        cx: &mut CommandContext<'_>,
        ready: impl Fn(DebugProgram, &mut CommandContext<'_>) + 'static,
    ) -> Result<(), CommandError> {
        self.debug_again_available().map_err(CommandError::Failed)?;
        let last = self.state.borrow().last_debug.clone();
        self.repeat(last.expect("checked above"), Some(debug_ready(ready)), cx)
    }

    fn build_debug(
        &self,
        action: ActionId,
        launch: Launch,
        cx: &mut CommandContext<'_>,
        ready: impl Fn(DebugProgram, &mut CommandContext<'_>) + 'static,
    ) -> Result<(), CommandError> {
        self.available_on(&action, &launch.scope)
            .map_err(CommandError::failed)?;
        let mut requested = self.requested_action(&action, &launch)?;
        requested.debug = Some(debug_ready(ready));
        self.save_before_launch(action, launch, requested, cx)
    }

    /// Saves the files of the project at `root` and then goes on with `covering`,
    /// for the tests in `scope`.
    pub(super) fn launch_covering(
        &self,
        root: &Path,
        scope: Scope,
        covering: Covering,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let action = ActionId::COVERAGE;
        let id = (self.source_session(root, &action, &scope)).map_err(CommandError::Failed)?;
        self.state.borrow_mut().activate(id)?;
        (self.available_on(&action, &scope)).map_err(CommandError::Failed)?;
        let launch = Launch::of(scope);
        let mut requested = self.requested_action(&action, &launch)?;
        requested.covering = Some(covering);
        self.save_before_launch(action, launch, requested, cx)
    }

    /// Runs tests of the project at `root`, which are given with their targets.
    pub fn run_target_tests(
        &self,
        root: &Path,
        tests: &[(Scope, String)],
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (target, _) =
            (tests.first()).ok_or_else(|| CommandError::failed("There are no tests to run"))?;
        let scope = if tests.iter().all(|(scope, _)| scope == target) {
            target.clone()
        } else {
            let units = tests.iter().flat_map(|(scope, _)| scope.units());
            let units: BTreeSet<_> = units.cloned().collect();
            Scope::Units(units.into_iter().collect())
        };
        let names: BTreeSet<_> = tests.iter().map(|(_, name)| name.clone()).collect();
        let names: Vec<_> = names.into_iter().collect();
        let action = ActionId::TEST;
        let id = (self.source_session(root, &action, &scope)).map_err(CommandError::Failed)?;
        self.state.borrow_mut().activate(id)?;
        let provider = (self.state.borrow().active.current.as_ref())
            .and_then(|session| session.provider.clone())
            .ok_or_else(|| CommandError::failed("this project has no build-tool provider"))?;
        let arguments = provider.select_tests(&[], &scope, &names);
        let launch = Launch {
            arguments: arguments.map_err(CommandError::Failed)?,
            selected_tests: Some(SelectedTests {
                names,
                batched: false,
            }),
            ..Launch::of(scope)
        };
        self.launch(&action, launch, cx)
    }

    /// What reruns the last test run of the active project: all of it, its
    /// failed tests, or the tests selected in Test Results, which is all of it
    /// when nothing is selected there. Chosen tests run in the narrowest scope that holds
    /// only them, with the arguments the run had before any such choice, so
    /// reruns of reruns do not pile up test names. A rerun keeps the run or test
    /// configuration of the run.
    pub(super) fn rerun_request(&self, which: Rerun) -> Result<Launch, String> {
        let state = self.state.borrow();
        let run = (state.active.tests.as_ref()).ok_or("no tests have run in this project yet")?;
        let launch = run.launch.clone();
        if which == Rerun::All {
            return Ok(launch);
        }
        let (scope, tests) = match run.rerun(which == Rerun::Failed)? {
            testing::Again::Run => return Ok(launch),
            testing::Again::Part(scope) => return Ok(Launch { scope, ..launch }),
            testing::Again::Tests(scope, tests) => (scope, tests),
        };
        let provider = (state.active.current.as_ref())
            .and_then(|session| session.provider.as_ref())
            .ok_or("this project has no build-tool provider")?;
        let batched = launch.batches_exact_tests();
        let arguments = if batched {
            launch.base.clone()
        } else {
            provider.select_tests(&launch.base, &scope, &tests)?
        };
        let source = launch.source.filter(|source| {
            matches!(source, SourceRunnable::Test(name, _)
                if tests.as_slice() == std::slice::from_ref(name) && scope == launch.scope)
        });
        Ok(Launch {
            scope,
            arguments,
            source,
            selected_tests: Some(SelectedTests {
                names: tests,
                batched,
            }),
            ..launch
        })
    }

    pub(super) fn rerun(
        &self,
        which: Rerun,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let launch = self.rerun_request(which).map_err(CommandError::Failed)?;
        self.launch(&ActionId::TEST, launch, cx)
    }

    /// The words of the button for `which` tests, such as `Rerun Failed (2)`.
    pub(super) fn describe_rerun(&self, which: Rerun) -> String {
        let state = self.state.borrow();
        let failed = (state.active.tests.as_ref()).map_or(0, testing::TestRun::failed_count);
        match which {
            Rerun::All => "Rerun All".into(),
            Rerun::Selected => "Rerun Tests".into(),
            Rerun::Failed if failed == 0 => "Rerun Failed".into(),
            Rerun::Failed => format!("Rerun Failed ({failed})"),
        }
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
        let definition = declared(provider.as_ref(), action)?;
        let configured = &session.configured;
        let launched = launch.launched();
        let build = match launched.and_then(|launched| launched.build) {
            Some(name) => Some(configured.set.build(name).ok_or_else(|| {
                CommandError::failed(format!(
                    "the build configuration `{name}` of this run no longer exists"
                ))
            })?),
            None => configured.active_build(),
        };
        let (run, test) = (launch.run.as_ref(), launch.test.as_ref());
        Ok(RequestedAction {
            session: Some(session.id),
            project: Arc::clone(&current.project),
            provider: Arc::clone(provider),
            definition,
            stored_run: run.and_then(|run| configured.set.run(&run.name).cloned()),
            stored_test: test.and_then(|test| configured.set.test(&test.name).cloned()),
            settings: Settings {
                build: build.map(|build| configured.effective_build(build)),
                directory: launched.and_then(|launched| {
                    configured.working_directory(launched, &current.project.root)
                }),
                environment: launched
                    .map(|launched| configured.environment(launched))
                    .unwrap_or_default(),
                local: configured.local_names(build.map(|build| build.name.as_str()), launched),
            },
            frozen: false,
            debug: None,
            covering: None,
            in_terminal: *action == ActionId::RUN && run.is_some_and(|run| run.terminal),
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
        if requested.in_terminal {
            return self.start_in_terminal(launch, requested, cx);
        }
        if let Some(covering) = &requested.covering {
            return self.start_covering(&launch.scope, covering, cx);
        }
        let planned = self.plan_or_record(action, launch, &requested)?;
        self.spawn_action(action, launch, requested, planned, cx)
    }

    /// Plans an action. Why it cannot run is recorded like a failed build.
    fn plan_or_record(
        &self,
        action: &ActionId,
        launch: &Launch,
        requested: &RequestedAction,
    ) -> Result<PreparedAction, CommandError> {
        self.plan_action(action, launch, requested)
            .inspect_err(|error| self.record_build_failure(action, launch, error.to_string()))
    }

    /// Builds what `launch` runs, which lists its problems, and then runs it in a
    /// terminal.
    fn start_in_terminal(
        &self,
        launch: &Launch,
        requested: RequestedAction,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if self.terminal.borrow().is_none() {
            return Err(CommandError::failed("this window has no terminal"));
        }
        let run = self.plan_or_record(&ActionId::RUN, launch, &requested)?;
        let build = Launch {
            arguments: Vec::new(),
            base: Vec::new(),
            ..launch.clone()
        };
        let mut building = requested.clone();
        building.definition = declared(requested.provider.as_ref(), &ActionId::BUILD)?;
        let mut planned = self.plan_or_record(&ActionId::BUILD, &build, &building)?;
        let folder = run.spec.cwd.clone();
        let place = (self.state.borrow().active).shell_place(Some(folder));
        let name = launch.run.as_ref().map(|run| run.name.clone());
        planned.program = Some(TerminalProgram {
            title: name.unwrap_or_else(|| launch.describe(&requested.project)),
            asked_at: Instant::now(),
            takes_keyboard: true,
            caret: terminal::caret(cx.shell),
            place,
            spec: run.spec,
        });
        planned.repeats = Some(LastLaunch::of(&ActionId::RUN, launch, &requested));
        self.spawn_action(&ActionId::BUILD, &build, building, planned, cx)
    }

    fn plan_action(
        &self,
        action: &ActionId,
        launch: &Launch,
        requested: &RequestedAction,
    ) -> Result<PreparedAction, CommandError> {
        let state = self.state.borrow();
        let configured = &state.active.configured;
        let RequestedAction {
            project,
            provider,
            settings:
                Settings {
                    build,
                    directory,
                    environment: run_environment,
                    ..
                },
            ..
        } = requested;
        if !requested.frozen {
            let run = launch.run.as_ref();
            run.map_or(Ok(()), |run| configured.set.check_run(run, project))
                .map_err(CommandError::Failed)?;
            let test = launch.test.as_ref();
            test.map_or(Ok(()), |test| configured.set.check_test(test, project))
                .map_err(CommandError::Failed)?;
        }
        if let Some(build) = build {
            configured
                .set
                .check_build(build, project, Some(provider.as_ref()), &configured.facts)
                .map_err(CommandError::failed)?;
        }
        let request = Request {
            action,
            scope: &launch.scope,
            arguments: if action.is_debug() {
                &[]
            } else {
                &launch.arguments
            },
            build: build.as_ref(),
            working_directory: directory.as_deref(),
            in_terminal: requested.in_terminal && *action == ActionId::RUN,
            facts: &configured.facts,
        };
        let mut spec = match launch.features() {
            [] => provider.plan(project, &request),
            features => provider.plan_source_test(project, &request, features),
        }
        .map_err(CommandError::Failed)?;
        let debug_environment = (action.is_debug()).then(|| {
            let mut environment = build
                .as_ref()
                .map(|build| build.environment.clone())
                .unwrap_or_default();
            environment.extend(run_environment.clone());
            environment
        });
        let provider_environment = std::mem::take(&mut spec.env);
        if let Some(build) = build {
            spec.env.clone_from(&build.environment);
        }
        spec.env.extend(run_environment.clone());
        spec.env.extend(provider_environment);
        Ok(PreparedAction {
            spec,
            warning: (configured.error.as_ref()).map(|error| error.message.clone()),
            debug_environment,
            program: None,
            manifest_edit: None,
            repeats: None,
        })
    }

    /// Starts an admitted action after its editor revisions are on disk. The session
    /// shows it once its tool runs, so one that cannot start leaves the last results in
    /// place.
    pub(super) fn spawn_action(
        &self,
        action: &ActionId,
        launch: &Launch,
        requested: RequestedAction,
        prepared: PreparedAction,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (tool, batches) = tools(action, launch, &requested, prepared.spec)?;
        let is_listing = tool.wanted.tests_in.is_some();
        let RequestedAction {
            project,
            definition,
            settings: Settings { build, local, .. },
            ..
        } = &requested;
        let target = launch.describe(project);
        let title = definition.title;
        let testing = *action == ActionId::TEST;
        let command = shown_command(&requested.provider.typed(&tool.spec), &project.root, local);
        let warning = prepared.warning.map(|warning| (warning, Tone::Warning));
        let configuration = configuration_label(build.as_ref(), launch.launched());
        let lines = (warning.into_iter())
            .chain(configuration.map(|configuration| (configuration, Tone::Muted)))
            .chain([(format!("> {command}"), Tone::Muted)]);
        let (event, phase) = match is_listing {
            true => ("task.listing-tests", "listing tests"),
            false => ("task.started", "running"),
        };

        let verification = self.begin_action_verification(&requested, &launch.scope);
        let mut state = self.state.borrow_mut();
        state.next_generation += 1;
        let generation = state.next_generation;
        let session = &mut state.active;
        session.generation = generation;
        session.measuring = (*action == ActionId::COVERAGE)
            .then(|| coverage::Measuring::new(measured_scope(launch, project, &target)));
        let debug = (prepared.debug_environment)
            .zip(requested.debug.clone())
            .map(|(environment, ready)| {
                let program = debug_program(action, launch, &requested, environment);
                (program, ready)
            });
        let can_repeat =
            [ActionId::BUILD, ActionId::RUN, ActionId::TEST].contains(action) || action.is_debug();
        let repeats = prepared
            .repeats
            .or_else(|| can_repeat.then(|| LastLaunch::of(action, launch, &requested)));
        let started = match &repeats {
            Some(last) if requested.frozen => {
                let title = declared(requested.provider.as_ref(), &last.action)?.title;
                last.describe(title, project)
            }
            _ => format!("{title} {target}"),
        };
        let beginning = Beginning {
            lines: lines
                .map(|(text, tone)| TextLine::new(text, tone))
                .collect(),
            tests: testing.then(|| {
                let title = format!("{title} {target}");
                testing::TestRun::new(
                    generation,
                    title,
                    launch.clone(),
                    requested.settings.clone(),
                )
            }),
            event: (event, format!("{title} {}", tool.spec.command_line())),
            status: format!("{started}: {phase}…"),
            repeats,
        };
        session.task = Some(RunningTask {
            tool: start_tool(generation, tool, cx),
            beginning: Some(beginning),
            since: Instant::now(),
            action: definition,
            build: (*action == ActionId::BUILD).then(|| launch.clone()),
            verification,
            batches,
            debug,
            program: prepared.program,
            manifest_edit: prepared.manifest_edit,
            stopped: false,
            target,
        });
        Ok(())
    }

    /// Takes in what the tool of a task tells.
    fn apply(
        &self,
        generation: u64,
        told: Told<ToolEvent, Result<ToolEnd, String>>,
        cx: &mut CommandContext<'_>,
    ) {
        let mut state = self.state.borrow_mut();
        let Some((session, is_active)) = state.session_of_task(generation) else {
            return;
        };
        match told {
            Told::Event(ToolEvent::Started) => {
                if let Some(last) = session.show_task(is_active, cx.shell) {
                    let is_debug = last.action.is_debug();
                    let kept = match is_debug {
                        true => &mut state.last_debug,
                        false => &mut state.last_launch,
                    };
                    *kept = Some(last);
                }
            }
            Told::Event(ToolEvent::Printed { lines, progress }) => {
                session.take_output(lines, progress);
            }
            Told::Ended(end) => {
                drop(state);
                self.end_task(generation, end, cx);
            }
        }
    }

    /// Ends a task with its tool, unless that was one of several batches of tests.
    fn end_task(&self, generation: u64, end: Result<ToolEnd, String>, cx: &mut CommandContext<'_>) {
        let mut state = self.state.borrow_mut();
        let Some((session, is_active)) = state.session_of_task(generation) else {
            return;
        };
        let Some(mut running) = session.task.take() else {
            return;
        };
        let has_started = running.beginning.is_none();
        let (mut outcome, mut duration, mut found, mut problem) = match end {
            Ok(end) => (end.outcome, end.duration, end.found, None),
            Err(reason) if !has_started => {
                session.forget_task(running, &reason);
                drop(state);
                return launch_save::report_blocked(CommandError::Failed(reason), cx);
            }
            Err(reason) => (
                TaskOutcome::Exited(1),
                running.since.elapsed(),
                Found::default(),
                Some(reason),
            ),
        };
        if let Some(mut batches) = running.batches.take() {
            let is_first = found.tests.is_some();
            let next = match problem.take() {
                None => batches.advance(outcome, duration, found.tests.take()),
                Some(reason) => Err(reason),
            };
            match next {
                Ok(Some(tool)) => {
                    session.show_batch(
                        &running,
                        &tool.spec,
                        batches.provider(),
                        is_first,
                        cx.shell,
                    );
                    if is_active {
                        let title = running.action.title;
                        (cx.shell).set_status(format!("{title} {}: running…", running.target));
                    }
                    running.tool = start_tool(generation, tool, cx);
                    running.batches = Some(batches);
                    session.task = Some(running);
                    return;
                }
                Ok(None) => (outcome, duration) = batches.result(),
                Err(reason) => {
                    (_, duration) = batches.result();
                    outcome = TaskOutcome::Exited(1);
                    problem = Some(reason);
                }
            }
        }
        if running.stopped && running.action.id == ActionId::COVERAGE.as_str() {
            outcome = TaskOutcome::Cancelled;
        }
        if let Some(measuring) = session.measuring.take()
            && outcome.succeeded()
        {
            let measured = (found.coverage.take())
                .unwrap_or_else(|| Err("Coverage report was not delivered".into()));
            match measured {
                Ok(measured) => {
                    let root = &session
                        .current
                        .as_ref()
                        .expect("coverage has a project")
                        .project
                        .root;
                    session.coverage = Some(measuring.complete(generation, measured, root));
                    cx.shell
                        .trace_mut()
                        .record("coverage.published", &running.target);
                    if is_active {
                        cx.shell.show_view(ViewId::literal(coverage::VIEW));
                    }
                }
                Err(reason) => {
                    outcome = TaskOutcome::Exited(1);
                    problem = Some(reason);
                }
            }
        }
        if let Some(reason) = &problem {
            session.output.push(TextLine::new(reason, Tone::Error));
        }
        let mut incomplete_test = false;
        let mut tests_ran = None;
        let mut has_tests = false;
        if let Some(run) = session.tests_of_task() {
            if let Some(reason) = &problem {
                run.set_error(reason.clone());
            }
            run.finish(outcome.clone(), duration);
            incomplete_test = outcome.succeeded() && run.is_incomplete();
            tests_ran = run.count_of_all();
            has_tests = run.has_tests();
        }
        if incomplete_test {
            session.output.push(TextLine::new(
                "The tool reports success, but not every test that was to run has a result.",
                Tone::Warning,
            ));
        }
        let verdict = running.verification.map(|token| {
            let verdict = match running.stopped {
                true => VerificationOutcome::Cancelled,
                false => found.output.verdict(&outcome, session.has_source_errors()),
            };
            session.end_verification(token, &verdict, found.inputs);
            verdict
        });
        let result = TaskResult {
            action: running.action,
            target: running.target,
            outcome,
            problem,
            verification: verdict.or(incomplete_test.then_some(VerificationOutcome::Incomplete)),
            duration,
        };
        let has_succeeded = result.outcome.succeeded() && !running.stopped;
        let header = result.header(&session.problems);
        let summary = header.text.clone();
        if has_succeeded && let Some(index) = found.documentation {
            session.output.push(TextLine::new(
                "Open the index from Run > Open Generated Documentation.",
                Tone::Info,
            ));
            session.documentation_index = Some(index);
        }
        if let Some(launch) = running.build
            && result.outcome != TaskOutcome::Cancelled
            && result.verification != Some(VerificationOutcome::Cancelled)
        {
            let succeeded = result.outcome.succeeded()
                && result
                    .verification
                    .as_ref()
                    .is_none_or(|verdict| matches!(verdict, VerificationOutcome::Passed));
            session.build_failure = (!succeeded).then(|| {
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
        let has_failed = header.tone == Tone::Error && !running.stopped;
        match header.tone {
            _ if !is_active => {}
            Tone::Error => (cx.shell).set_failure(summary, ViewId::literal(VIEW_OUTPUT)),
            _ => cx.shell.set_status(summary),
        }
        let has_errors = !result.outcome.succeeded()
            && !running.stopped
            && (session.problems.iter()).any(|problem| problem.severity == Severity::Error);
        let debug = running.debug.filter(|_| has_succeeded);
        let program = running.program.filter(|_| has_succeeded);
        let reload = running.manifest_edit.map(|lease| {
            drop(lease);
            session.manifest_revision += 1;
            session.id
        });
        session.last = Some(header);
        // Nothing else was started since then.
        if let Some(count) = tests_ran
            && let Some(last) = &mut state.last_launch
        {
            last.tests.get_or_insert(count);
        }
        drop(state);
        if is_active && has_failed {
            cx.shell.show_failure(&ViewId::literal(VIEW_OUTPUT));
            // These tell more, and come in front of the output.
            if has_errors {
                cx.shell.show_failure(&ViewId::literal(VIEW_PROBLEMS));
            } else if has_tests {
                cx.shell.show_failure(&ViewId::literal(VIEW_TESTS));
            }
        }
        if let Some(id) = reload {
            self.reload_project(Some(id)).ok();
        }
        if let Some(mut program) = program {
            program.takes_keyboard = program.caret == terminal::caret(cx.shell);
            let start = self.terminal.borrow().clone();
            if let Some(start) = start {
                start(program, cx.shell);
            }
        }
        if let Some((mut program, ready)) = debug {
            let mut built = found.programs.into_iter();
            match (built.next(), built.next()) {
                (Some(executable), None) => {
                    program.executable = executable;
                    ready(program, cx);
                }
                (first, _) => {
                    let count = first.map_or("no executable", |_| "multiple executables");
                    let reason = format!("The build reported {count} for the selected target");
                    cx.shell.trace_mut().record("debug.failed", &reason);
                    cx.shell.report_failure(reason);
                }
            }
        }
    }

    /// Stops the running task, the discovery of a project or a launch that still
    /// waits for files to be saved.
    pub fn stop(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let Some(pending) = self.preparing.borrow_mut().take() {
            self.cancel_preparation(&pending);
            cx.shell
                .trace_mut()
                .record("launch.cancelled", pending.preparation_stage());
            cx.shell
                .set_status("Launch cancelled. Writes already requested will finish.");
            return Ok(());
        }
        if self.stop_discovery(cx) {
            return Ok(());
        }
        let mut state = self.state.borrow_mut();
        let State { active, others, .. } = &mut *state;
        let running = active
            .task
            .as_mut()
            .or_else(|| {
                others
                    .values_mut()
                    .find_map(|session| session.task.as_mut())
            })
            .ok_or_else(|| CommandError::failed("nothing is running"))?;
        if let Some(batches) = &mut running.batches {
            batches.stopped = true;
        }
        running.stopped = true;
        running.tool.send(Stop);
        cx.shell
            .trace_mut()
            .record("task.cancel", running.action.title);
        cx.shell.set_status(format!(
            "Stopping {} {}…",
            running.action.title, running.target
        ));
        Ok(())
    }

    /// Returns the index reported by the active project's last successful task.
    pub(super) fn documentation_index(&self) -> Result<PathBuf, String> {
        self.state
            .borrow()
            .active
            .documentation_index
            .clone()
            .ok_or_else(|| "build documentation for this project first".into())
    }

    pub(super) fn open_documentation(
        &self,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let index = self.documentation_index().map_err(CommandError::failed)?;
        let show = ShowDocumentation(index.clone());
        let shown = cx.services.host().ask(show, |found, cx| match found {
            Ok(()) => (cx.shell).ask_desktop(retrowork_platform::DesktopRequest::Open(index)),
            Err(reason) => cx.shell.report_failure(reason),
        });
        shown.detach();
        Ok(())
    }
}

/// Starts the tool of the task with this generation.
fn start_tool(generation: u64, tool: RunTool, cx: &CommandContext<'_>) -> Running<Stop> {
    cx.services.host().start(tool, move |told, cx| {
        if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
            workspace.apply(generation, told, cx);
        }
    })
}

/// The first tool that `launch` starts, which `spec` describes, and the batches of tests
/// that follow it.
fn tools(
    action: &ActionId,
    launch: &Launch,
    requested: &RequestedAction,
    spec: task::ProcessSpec,
) -> Result<(RunTool, Option<BatchRun>), CommandError> {
    let RequestedAction {
        project,
        provider,
        settings: Settings {
            build, directory, ..
        },
        ..
    } = requested;
    let wanted = Wanted {
        tests_in: None,
        program: (action.is_debug()).then(|| (action.clone(), launch.scope.clone())),
        documentation: (provider.produces_documentation(action)).then(|| launch.scope.clone()),
        coverage: *action == ActionId::COVERAGE,
        build: build.clone(),
        verdict: verification::cargo_action(&project.provider, action.as_str()).is_some(),
    };
    let has_records = wanted.verdict
        || wanted.program.is_some()
        || wanted.documentation.is_some()
        || *action == ActionId::TEST && provider.tests_print_records();
    let tool = RunTool {
        spec,
        stdout_limit: match has_records {
            true => task::MAX_STDOUT_RECORD_BYTES,
            false => task::MAX_LINE_BYTES,
        },
        project: Arc::clone(project),
        needs: directory.as_ref().map(|directory| {
            let of = launch.launched().map_or_else(String::new, |launched| {
                let kind = launched.kind.key();
                format!("{kind} configuration `{}`: ", launched.name)
            });
            let reason = format!(
                "{of}working directory {} does not exist",
                directory.display()
            );
            (directory.clone(), reason)
        }),
        wanted,
    };
    if let Some(SourceRunnable::TestModule(path)) = &launch.source {
        let spec = provider.plan_test_module(&tool.spec);
        let mut listing = tool.clone();
        listing.spec = spec.map_err(CommandError::failed)?;
        listing.stdout_limit = task::MAX_LINE_BYTES;
        listing.wanted.tests_in = Some(path.clone());
        listing.wanted.coverage = false;
        return Ok((listing, Some(BatchRun::new(Arc::clone(provider), tool))));
    }
    match &launch.selected_tests {
        Some(selection) if selection.batched => {
            let mut batches = BatchRun::new(Arc::clone(provider), tool);
            (batches.queue(&selection.names)).map_err(CommandError::failed)?;
            let first = batches
                .next()
                .ok_or_else(|| CommandError::failed("the selection lists no exact test batches"))?;
            Ok((first, Some(batches)))
        }
        _ => Ok((tool, None)),
    }
}

/// What a coverage run measures, for the summary of its report.
fn measured_scope(launch: &Launch, project: &Project, target: &str) -> String {
    let scope = match &launch.scope {
        Scope::Project => format!("Workspace {}", project.name),
        Scope::Unit(_) => format!("Package {target}"),
        Scope::Units(_) => target.to_owned(),
        Scope::Target { unit, .. } => format!("{unit} · {target}"),
    };
    match &launch.test {
        Some(test) => format!("Test configuration {} · {scope}", test.name),
        None => scope,
    }
}

/// Calls `ready` for the module that debugs now.
fn debug_ready(ready: impl Fn(DebugProgram, &mut CommandContext<'_>) + 'static) -> DebugReady {
    let debugger = Caller::now();
    Rc::new(move |program, cx| {
        let _ = debugger.call_with(cx, |cx| ready(program, cx));
    })
}

/// How a debugger runs the program of a launch, whose file the tool has yet to build.
fn debug_program(
    action: &ActionId,
    launch: &Launch,
    requested: &RequestedAction,
    environment: BTreeMap<String, String>,
) -> DebugProgram {
    let project = &requested.project;
    let directory = requested.settings.directory.as_deref().unwrap_or_else(|| {
        let unit = match &launch.scope {
            Scope::Target { unit, .. } if *action == ActionId::DEBUG_TEST => project.unit(unit),
            _ => None,
        };
        unit.and_then(|unit| unit.manifest.parent())
            .unwrap_or(&project.root)
    });
    DebugProgram {
        root: project.root.clone(),
        executable: PathBuf::new(),
        arguments: launch.arguments.clone(),
        directory: directory.to_owned(),
        environment,
    }
}

/// What a session shows of a task from when its tool runs.
pub(super) struct Beginning {
    /// The first lines of the output.
    lines: Vec<TextLine>,
    /// The results of a test run, which has none yet.
    tests: Option<testing::TestRun>,
    /// What the trace gets: a kind and its detail.
    event: (&'static str, String),
    status: String,
    repeats: Option<LastLaunch>,
}

impl State {
    /// The session whose task has this generation, and whether it is the active one.
    fn session_of_task(&mut self, generation: u64) -> Option<(&mut Session, bool)> {
        let is_active = self.active.generation == generation;
        let mut sessions = std::iter::once(&mut self.active).chain(self.others.values_mut());
        let session = sessions.find(|session| session.generation == generation)?;
        Some((session, is_active))
    }
}

impl Session {
    /// Shows a task whose tool runs now in the place of the one before. Returns what
    /// can be started again from now on.
    fn show_task(&mut self, is_active: bool, shell: &mut Shell) -> Option<LastLaunch> {
        let beginning = self.task.as_mut()?.beginning.take()?;
        let (event, detail) = beginning.event;
        shell.trace_mut().record(event, detail);
        if is_active {
            shell.set_status(beginning.status);
            shell.show_view(ViewId::literal(match &beginning.tests {
                Some(_) => VIEW_TESTS,
                None => VIEW_OUTPUT,
            }));
        }
        self.output.clear();
        self.output.extend(beginning.lines);
        self.documentation_index = None;
        self.problems.clear();
        self.chosen_problem.start_again();
        if let Some(mut run) = beginning.tests {
            run.follow(self.tests.take());
            self.tests = Some(run);
        }
        beginning.repeats
    }

    /// Shows the command of the next batch of tests.
    fn show_batch(
        &mut self,
        running: &RunningTask,
        spec: &task::ProcessSpec,
        provider: &dyn ProjectProvider,
        is_first: bool,
        shell: &mut Shell,
    ) {
        let command = format!("> {}", provider.typed(spec).command_line());
        self.output.push(TextLine::new(command, Tone::Muted));
        let event = match is_first {
            true => "task.started",
            false => "task.test-batch",
        };
        let command = format!("{} {}", running.action.title, spec.command_line());
        shell.trace_mut().record(event, command);
    }

    /// The results that belong to the current task, which are not those of a run
    /// before it.
    fn tests_of_task(&mut self) -> Option<&mut testing::TestRun> {
        let generation = self.generation;
        (self.tests.as_mut()).filter(|run| run.generation == generation)
    }

    /// Takes in what the tool of the task printed.
    fn take_output(&mut self, lines: Vec<Vec<Interpretation>>, progress: Option<String>) {
        let verification = self.task.as_ref().and_then(|task| task.verification);
        if let Some((token, progress)) = verification.zip(progress) {
            self.verification.progress(token, progress);
        }
        for line in lines {
            for item in line {
                match item {
                    Interpretation::Line(line) => self.output.push(line),
                    Interpretation::Diagnostic(diagnostic) => {
                        if let Some(token) = verification {
                            self.verification.source_error(token, &diagnostic);
                        }
                        self.problems.push(diagnostic);
                    }
                    Interpretation::Test(event) => {
                        if let Some(run) = self.tests_of_task() {
                            run.apply(event);
                        }
                    }
                }
            }
        }
    }

    /// Whether the tool found something wrong in a file.
    fn has_source_errors(&self) -> bool {
        (self.problems.iter())
            .any(|problem| problem.severity == Severity::Error && problem.location.is_some())
    }

    /// Publishes what the task tells about the sources.
    fn end_verification(
        &mut self,
        token: VerificationRun,
        verdict: &VerificationOutcome,
        inputs: CompilerInputs,
    ) {
        if *verdict == VerificationOutcome::Incomplete {
            self.output.push(TextLine::new(
                "Cargo did not report a complete result for this invocation.",
                Tone::Warning,
            ));
        }
        let explanation = match verdict {
            VerificationOutcome::SourceErrors => {
                Some(verification::Explanation::problems("Cargo", &self.problems))
            }
            VerificationOutcome::Passed
            | VerificationOutcome::Incomplete
            | VerificationOutcome::Cancelled => {
                Some(verification::Explanation::Output(self.output.clone()))
            }
            _ => None,
        };
        (self.verification).finish(token, verdict.clone(), explanation, inputs);
    }

    /// Lets go of a task whose tool did not start.
    fn forget_task(&mut self, running: RunningTask, reason: &str) {
        self.measuring = None;
        if let Some(launch) = running.build {
            self.build_failure = Some((launch, reason.to_owned()));
        }
        if let Some(token) = running.verification {
            let verdict = VerificationOutcome::LaunchFailed(reason.to_owned());
            (self.verification).finish(token, verdict, None, CompilerInputs::default());
        }
    }
}

/// The build and run settings of a launch, with the values of this computer.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Settings {
    pub(super) build: Option<BuildConfiguration>,
    pub(super) directory: Option<PathBuf>,
    pub(super) environment: BTreeMap<String, String>,
    /// The variables whose values are not shown.
    local: BTreeSet<String>,
}

/// The workspace and configuration captured before any save or refresh.
#[derive(Clone)]
pub(super) struct RequestedAction {
    pub(super) session: Option<u64>,
    pub(super) project: Arc<Project>,
    pub(super) provider: Arc<dyn ProjectProvider>,
    pub(super) definition: &'static ActionDefinition,
    /// The saved definition when preparing the launch, including arguments.
    stored_run: Option<RunConfiguration>,
    stored_test: Option<TestConfiguration>,
    pub(super) settings: Settings,
    /// Whether the settings are those of an earlier launch, whatever is chosen now.
    pub(super) frozen: bool,
    debug: Option<DebugReady>,
    /// Asks which tests run which lines instead of measuring the coverage of all.
    covering: Option<Covering>,
    /// Whether the program runs in a terminal after it is built.
    in_terminal: bool,
}

impl RequestedAction {
    /// A provider action that does not use a build or run configuration.
    pub(super) fn plain(
        current: &ProjectSession,
        definition: &'static ActionDefinition,
    ) -> Result<Self, CommandError> {
        Ok(Self {
            session: None,
            project: current.project.clone(),
            provider: current
                .provider
                .clone()
                .ok_or_else(|| CommandError::failed("Project provider unavailable"))?,
            definition,
            stored_run: None,
            stored_test: None,
            settings: Settings::default(),
            frozen: false,
            debug: None,
            covering: None,
            in_terminal: false,
        })
    }

    /// Reports whether the effective build or run settings changed while waiting.
    pub(super) fn same_configuration(&self, other: &Self) -> bool {
        (&self.stored_run, &self.stored_test) == (&other.stored_run, &other.stored_test)
            && self.settings == other.settings
    }
}

/// The process and warning prepared for a launch.
pub(super) struct PreparedAction {
    spec: task::ProcessSpec,
    warning: Option<String>,
    debug_environment: Option<BTreeMap<String, String>>,
    /// What runs in a terminal when the process of `spec` has succeeded.
    program: Option<TerminalProgram>,
    manifest_edit: Option<Arc<()>>,
    /// What can be started again, if that is not the action itself.
    repeats: Option<LastLaunch>,
}

impl PreparedAction {
    /// Retains editor ownership until the manifest command finishes.
    pub(super) fn manifest_edit(spec: task::ProcessSpec, lease: Arc<()>) -> Self {
        Self {
            spec,
            warning: None,
            debug_environment: None,
            program: None,
            manifest_edit: Some(lease),
            repeats: None,
        }
    }
}

/// An action that started, with all it takes to start it again, also after a restart.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct LastLaunch {
    /// The folder of its project.
    root: PathBuf,
    action: ActionId,
    launch: Launch,
    settings: Settings,
    in_terminal: bool,
    /// How many tests it runs, once that is known.
    tests: Option<usize>,
}

impl LastLaunch {
    fn of(action: &ActionId, launch: &Launch, requested: &RequestedAction) -> Self {
        let chosen = launch.selected_tests.as_ref();
        Self {
            root: requested.project.root.clone(),
            action: action.clone(),
            launch: launch.clone(),
            settings: requested.settings.clone(),
            in_terminal: requested.in_terminal,
            tests: chosen.map(|chosen| chosen.names.len()),
        }
    }

    /// What it does in `project`, such as `Test lib checks (checks, workspace) with
    /// Release, 3 tests`. The provider calls the action `title`.
    fn describe(&self, title: &str, project: &Project) -> String {
        let build = self.settings.build.as_ref();
        let build = build.map(|build| build.name.as_str());
        let what = (self.launch).describe_with(title, project, build, self.in_terminal);
        match self.tests {
            Some(count) => format!("{what}, {}", counted(count, "test")),
            None => what,
        }
    }
}

/// Which tests of the last run to run again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rerun {
    All,
    /// What is selected in Test Results.
    Selected,
    Failed,
}

/// What `provider` says about its action with this identifier.
fn declared(
    provider: &dyn ProjectProvider,
    action: &ActionId,
) -> Result<&'static ActionDefinition, CommandError> {
    (provider.actions().iter())
        .find(|definition| definition.id == action.as_str())
        .ok_or_else(|| CommandError::failed("the build tool of this project lacks this action"))
}

fn configuration_label(
    build: Option<&BuildConfiguration>,
    launched: Option<Launched<'_>>,
) -> Option<String> {
    let build = build.map(|build| build.name.as_str());
    let own = launched.map(|launched| (launched.kind.key(), launched.name));
    match (build, own) {
        (Some(build), Some((kind, name))) => Some(format!(
            "Configuration: {build} ({kind} configuration {name})"
        )),
        (Some(build), None) => Some(format!("Configuration: {build}")),
        (None, Some((kind, name))) => Some(format!("Configuration: {name} ({kind})")),
        (None, None) => None,
    }
}

/// What a launch runs: its scope, arguments and run or test configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Launch {
    pub(crate) scope: Scope,
    /// Program arguments for Run, arguments of the tests for Test.
    pub(crate) arguments: Vec<String>,
    /// The arguments before single tests were chosen for a rerun.
    pub(crate) base: Vec<String>,
    /// The run configuration it came from, if any.
    pub(crate) run: Option<RunConfiguration>,
    /// The test configuration it came from, if any.
    #[serde(default)]
    pub(crate) test: Option<TestConfiguration>,
    /// The runnable item named by the source adapter.
    pub(crate) source: Option<SourceRunnable>,
    /// Tests explicitly selected for a rerun, displayed separately from the target scope.
    pub(super) selected_tests: Option<SelectedTests>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct SelectedTests {
    pub(super) names: Vec<String>,
    /// Each name runs exactly once within the resolved target.
    batched: bool,
}

impl Launch {
    /// Runs `scope` without arguments and without a configuration of its own.
    pub(crate) fn of(scope: Scope) -> Self {
        Self {
            scope,
            arguments: Vec::new(),
            base: Vec::new(),
            run: None,
            test: None,
            source: None,
            selected_tests: None,
        }
    }

    /// Debugs a test as its provider says.
    fn debugging(test: DebugTest) -> Self {
        Self {
            arguments: test.arguments,
            ..Self::of(test.scope)
        }
    }

    /// The run or test configuration it came from.
    pub(super) fn launched(&self) -> Option<Launched<'_>> {
        let run = self.run.as_ref().map(RunConfiguration::launched);
        run.or_else(|| Some(self.test.as_ref()?.launched()))
    }

    /// The build configuration that it uses now.
    fn build_name<'a>(&'a self, configured: &'a configured::Configured) -> Option<&'a str> {
        (self.launched().and_then(|launched| launched.build))
            .or_else(|| Some(configured.active_build()?.name.as_str()))
    }

    /// The features that its tests need besides those of the build configuration.
    pub(super) fn features(&self) -> &[String] {
        match (&self.source, &self.test) {
            (Some(SourceRunnable::Test(_, features)), _) => features,
            (_, Some(test)) => &test.features,
            _ => &[],
        }
    }

    /// Whether the run invokes exact, disjoint batches in a single target.
    pub(super) fn batches_exact_tests(&self) -> bool {
        matches!(self.source, Some(SourceRunnable::TestModule(_)))
            || self
                .selected_tests
                .as_ref()
                .is_some_and(|selection| selection.batched)
    }

    fn describe(&self, project: &Project) -> String {
        self.with_source(ProjectWorkspace::describe(project, &self.scope))
    }

    /// What the action called `title` does with it, such as `Run Slow greeting: bin
    /// slow (slow, workspace) with Debug in the terminal`.
    pub(super) fn describe_with(
        &self,
        title: &str,
        project: &Project,
        build: Option<&str>,
        in_terminal: bool,
    ) -> String {
        let name =
            (self.launched()).map_or_else(String::new, |launched| format!("{}: ", launched.name));
        let target = self.with_source(ProjectWorkspace::scope_label(project, &self.scope));
        let build = build.map_or_else(String::new, |build| format!(" with {build}"));
        let place = if in_terminal { " in the terminal" } else { "" };
        format!("{title} {name}{target}{build}{place}")
    }

    /// `target` with the item in the source that is run.
    fn with_source(&self, target: String) -> String {
        match &self.source {
            Some(
                SourceRunnable::Item(source)
                | SourceRunnable::Test(source, _)
                | SourceRunnable::TestModule(source),
            ) => {
                format!("{target} · {source}")
            }
            None => target,
        }
    }
}

/// The command line of `spec` as Build in Output shows it: the working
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

impl TaskResult {
    pub(super) fn header(&self, problems: &[Diagnostic]) -> TextLine {
        let tone = match &self.verification {
            Some(VerificationOutcome::Passed) => Tone::Info,
            Some(VerificationOutcome::Incomplete | VerificationOutcome::Cancelled) => Tone::Warning,
            Some(_) => Tone::Error,
            None => match self.outcome {
                TaskOutcome::Exited(0) => Tone::Info,
                TaskOutcome::Cancelled => Tone::Warning,
                _ => Tone::Error,
            },
        };
        TextLine::new(summary(self, problems), tone)
    }
}

/// Describes how a task ended and includes its diagnostic counts.
pub(super) fn summary(result: &TaskResult, problems: &[Diagnostic]) -> String {
    let state = match (&result.verification, &result.outcome) {
        (Some(VerificationOutcome::Incomplete), _) => "incomplete".to_owned(),
        (Some(VerificationOutcome::Cancelled), _) | (_, TaskOutcome::Cancelled) => {
            "cancelled".to_owned()
        }
        (Some(VerificationOutcome::SourceErrors), TaskOutcome::Exited(0)) => {
            "failed (source errors)".to_owned()
        }
        (_, TaskOutcome::Exited(0)) => "succeeded".to_owned(),
        _ if result.problem.is_some() => {
            format!("failed ({})", result.problem.as_deref().unwrap_or_default())
        }
        (_, TaskOutcome::Exited(code)) => format!("failed (exit code {code})"),
        (_, TaskOutcome::Signalled(signal)) => format!("failed (signal {signal})"),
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
    if errors + warnings > 0 {
        text.push_str(&format!(
            "; {}, {}",
            counted(errors, "error"),
            counted(warnings, "warning")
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
