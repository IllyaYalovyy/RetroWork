//! Cargo actions for Rust source declarations supplied by rust-analyzer.

use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::BTreeMap,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use lsp_types::{LocationLink, Position, Uri};
use retrowork_language_server::{LanguageServers, RequestError, RequestHandle};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    DocumentId, DocumentObserver, GutterClick, GutterMark, GutterShape, MenuContext, MenuId, Shell,
    Tone,
};
use retrowork_projects::{
    ActionId, MENU_RUN, ProjectWorkspace, Scope, SourceRunnable, TargetKind, TestOutcome,
};
use serde::Deserialize;
use serde_json::{Value, json};

const TEST_MARK: &str = "rust-test";
const METHOD: &str = "experimental/runnables";
const RUN_AT_CURSOR: &str = "rust.run-at-cursor";

/// The open document and server analysis that produced the cached ranges.
#[derive(Clone, PartialEq, Eq)]
struct Revision {
    document: DocumentId,
    path: PathBuf,
    text: u64,
    analysis: (u64, u64),
}

enum Probe {
    Waiting(RequestHandle),
    Found(Vec<Runnable>),
    Unavailable(String, Instant),
    Unsupported(String),
}

struct Runnables {
    servers: Rc<LanguageServers>,
    projects: Rc<ProjectWorkspace>,
    probe: Rc<RefCell<Option<(Revision, Probe)>>>,
    /// What the marks were made of: the text, and which test results.
    marked: RefCell<Option<(Revision, u64)>>,
}

impl Runnables {
    fn revision(&self, shell: &Shell) -> Result<Revision, String> {
        let document = shell.active_document().ok_or("open a Rust source file")?;
        let path = document
            .backing_file()
            .filter(|path| path.extension().is_some_and(|extension| extension == "rs"))
            .ok_or("open a saved Rust source file")?;
        let session = document
            .provider
            .session()
            .ok_or("open a Rust source file")?;
        let analysis = self
            .servers
            .analysis_epoch(document.id, METHOD)
            .map_err(|error| error.to_string())?;
        Ok(Revision {
            document: document.id,
            path: path.to_owned(),
            text: session.revision(),
            analysis,
        })
    }

    /// Resolves only containing source ranges, preferring the innermost item.
    fn at_cursor(&self, shell: &Shell) -> Result<Launch, String> {
        let revision = self.revision(shell)?;
        let (uri, position) = self
            .servers
            .document_position(shell, revision.document)
            .ok_or("rust-analyzer has no position for this document")?;
        self.with_runnables(&revision, |runnables| {
            let runnable = containing(runnables, &uri, position)
                .ok_or("no runnable test or main function contains the cursor")?;
            self.launch_for(runnable)
        })
    }

    fn with_runnables<T>(
        &self,
        revision: &Revision,
        use_runnables: impl FnOnce(&[Runnable]) -> Result<T, String>,
    ) -> Result<T, String> {
        let probe = self.probe.borrow();
        match probe.as_ref().filter(|(key, _)| key == revision) {
            Some((_, Probe::Found(runnables))) => use_runnables(runnables),
            Some((_, Probe::Unavailable(reason, _) | Probe::Unsupported(reason))) => {
                Err(reason.clone())
            }
            _ => Err("waiting for rust-analyzer runnables".into()),
        }
    }

    fn at_gutter(
        &self,
        shell: &Shell,
        args: Option<&Value>,
    ) -> Result<(Launch, Vec<String>), String> {
        let click: GutterClick = serde_json::from_value(args.cloned().unwrap_or(Value::Null))
            .map_err(|_| "choose a test in the source gutter")?;
        let revision = self.revision(shell)?;
        if click.document != revision.document || click.revision != revision.text {
            return Err("the test declaration changed; reopen its gutter menu".into());
        }
        let (uri, _) = self
            .servers
            .document_position(shell, revision.document)
            .ok_or("rust-analyzer has no position for this document")?;
        self.with_runnables(&revision, |runnables| {
            let mut tests = runnables
                .iter()
                .filter(|test| test.declaration_line(&uri) == Some(click.line));
            let test = tests.next().ok_or("no runnable test on this line")?;
            if tests.next().is_some() {
                return Err("more than one runnable test on this line; use Test at Cursor".into());
            }
            let mut launch = self.launch_for(test)?;
            if !launch.arguments.iter().any(|arg| arg == "--exact") {
                launch.arguments.push("--exact".into());
            }
            Ok((launch, test.features.clone()))
        })
    }

    /// The open project and the target that `runnable` belongs to.
    fn target_of(&self, runnable: &Runnable) -> Result<(PathBuf, Scope), String> {
        let project = self
            .projects
            .project_for_package("cargo", &runnable.root)
            .filter(|project| project.root == runnable.root)
            .ok_or("open the runnable's Cargo project first")?;
        let unit = project
            .unit(&runnable.package)
            .ok_or("the runnable's Cargo package is unavailable")?;
        let mut targets = unit.targets.iter().filter(|target| {
            target.kind == runnable.kind
                && runnable
                    .target
                    .as_ref()
                    .is_none_or(|name| target.name == *name)
        });
        let target = targets
            .next()
            .filter(|_| targets.next().is_none())
            .ok_or("the runnable's Cargo target is unavailable or ambiguous")?;
        let scope = Scope::Target {
            unit: unit.id.clone(),
            target: target.id.clone(),
        };
        Ok((project.root.clone(), scope))
    }

    fn launch_for(&self, runnable: &Runnable) -> Result<Launch, String> {
        let (root, scope) = self.target_of(runnable)?;
        self.projects
            .source_action_available(&root, &runnable.action, &scope)?;
        Ok(Launch {
            source: if runnable.module {
                SourceRunnable::TestModule(runnable.label.clone())
            } else {
                SourceRunnable::Item(runnable.label.clone())
            },
            root,
            scope,
            action: runnable.action.clone(),
            arguments: runnable.arguments.clone(),
        })
    }

    fn test_at_cursor(&self, shell: &Shell) -> Result<(Launch, String), String> {
        let launch = self.at_cursor(shell)?;
        if launch.action != ActionId::TEST || !matches!(launch.source, SourceRunnable::Item(_)) {
            return Err("place the cursor inside an individual Rust test".into());
        }
        let name = launch
            .arguments
            .first()
            .ok_or("rust-analyzer did not identify a test name")?
            .clone();
        self.projects.source_action_available(
            &launch.root,
            &ActionId::DEBUG_TEST,
            &launch.scope,
        )?;
        Ok((launch, name))
    }

    fn execute(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let launch = self.at_cursor(cx.shell).map_err(CommandError::failed)?;
        self.projects.launch_source(
            &launch.root,
            &launch.action,
            launch.scope,
            launch.source,
            launch.arguments,
            cx,
        )
    }
}

impl DocumentObserver for Runnables {
    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        let current = self.revision(cx.shell).ok();
        self.refresh(cx.shell, current.as_ref());
        // The marks stay beside their lines until there are new ones, also while
        // the analysis starts anew.
        let Some(revision) = current else { return };
        let results = self.projects.test_outcomes_revision();
        let mut marked = self.marked.borrow_mut();
        if (marked.as_ref()).is_some_and(|(shown, of)| *shown == revision && *of == results) {
            return;
        }
        let Some((uri, _)) = self.servers.document_position(cx.shell, revision.document) else {
            return;
        };
        if let Ok(marks) = self.with_runnables(&revision, |runnables| {
            // A macro can make several tests in one line. A failure among them counts.
            let mut lines = BTreeMap::new();
            for test in runnables {
                let Some(line) = test.declaration_line(&uri) else {
                    continue;
                };
                let known = lines.entry(line).or_insert(None);
                if *known != Some(TestOutcome::Failed) {
                    *known = self.last_outcome(test).or(*known);
                }
            }
            let marks = lines.into_iter();
            Ok(marks.map(|(line, last)| mark(line, last)).collect())
        }) && cx
            .set_gutter_snapshot(revision.document, revision.text, marks)
            .is_ok()
        {
            *marked = Some((revision, results));
        }
    }
}

/// The mark of a test in `line` that ended with `last` when it ran last.
fn mark(line: usize, last: Option<TestOutcome>) -> (GutterMark, Tone) {
    let (icon, tone, result) = match last {
        Some(TestOutcome::Passed) => ("circle-check", Tone::Success, "Passed. "),
        Some(TestOutcome::Failed) => ("circle-x", Tone::Error, "Failed. "),
        Some(TestOutcome::Ignored) | None => ("play", Tone::Success, ""),
    };
    let mark = GutterMark {
        line,
        kind: TEST_MARK.into(),
        description: format!("{result}Run or debug Rust test"),
        shape: GutterShape::Icon(icon),
    };
    (mark, tone)
}

impl Runnables {
    fn last_outcome(&self, test: &Runnable) -> Option<TestOutcome> {
        let (root, target) = self.target_of(test).ok()?;
        self.projects.test_outcome(&root, &target, &test.label)
    }

    fn refresh(&self, shell: &Shell, current: Option<&Revision>) {
        let mut cache = self.probe.borrow_mut();
        if cache.as_ref().is_some_and(|(key, _)| Some(key) != current) {
            let stale = cache.take();
            if let Some((_, Probe::Waiting(request))) = stale {
                self.servers.cancel(&request);
            }
        }
        let Some(revision) = current.cloned() else {
            return;
        };
        if let Some((_, result)) = &*cache {
            let Probe::Unavailable(_, retry) = result else {
                return;
            };
            if *retry > Instant::now() {
                self.servers.wake_observers_at(revision.document, *retry);
                return;
            }
        }
        let reply_key = revision.clone();
        let reply_cache = Rc::downgrade(&self.probe);
        let request = self.servers.probe(
            shell,
            revision.document,
            METHOD,
            |identifier| json!({ "textDocument": identifier }),
            move |result, _| {
                let Some(cache) = reply_cache.upgrade() else {
                    return;
                };
                let mut cache = cache.borrow_mut();
                if let Some((key, probe)) = cache.as_mut()
                    && *key == reply_key
                {
                    *probe = match result {
                        Ok(value) => serde_json::from_value::<Vec<ServerRunnable>>(value)
                            .map(|items| {
                                Probe::Found(
                                    items
                                        .into_iter()
                                        .filter_map(Runnable::from_server)
                                        .collect(),
                                )
                            })
                            .unwrap_or_else(|error| {
                                Probe::Unsupported(format!(
                                    "invalid rust-analyzer runnables: {error}"
                                ))
                            }),
                        Err(error) => probe_error(error),
                    };
                }
            },
        );
        let result = request.map_or_else(probe_error, Probe::Waiting);
        if let Probe::Unavailable(_, retry) = &result {
            self.servers.wake_observers_at(revision.document, *retry);
        }
        *cache = Some((revision, result));
    }
}

fn probe_error(error: RequestError) -> Probe {
    let reason = error.to_string();
    match error {
        RequestError::Unsupported { .. } | RequestError::Server { code: -32601, .. } => {
            Probe::Unsupported(reason)
        }
        _ => Probe::Unavailable(reason, Instant::now() + Duration::from_secs(1)),
    }
}

/// A runnable resolved to an open project's Cargo target.
struct Launch {
    source: SourceRunnable,
    root: PathBuf,
    scope: Scope,
    action: ActionId,
    arguments: Vec<String>,
}

/// A runnable as reported by the language server, including its containing range.
#[derive(Deserialize)]
struct ServerRunnable {
    kind: String,
    location: Option<LocationLink>,
    args: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CargoArguments {
    workspace_root: PathBuf,
    cargo_args: Vec<String>,
    executable_args: Vec<String>,
    override_cargo: Option<String>,
}

/// Cargo identity and harness selection extracted from the structured reply.
struct Runnable {
    location: LocationLink,
    root: PathBuf,
    package: String,
    target: Option<String>,
    kind: TargetKind,
    action: ActionId,
    module: bool,
    label: String,
    arguments: Vec<String>,
    features: Vec<String>,
}

impl Runnable {
    fn declaration_line(&self, uri: &Uri) -> Option<usize> {
        (self.action == ActionId::TEST && !self.module && self.location.target_uri == *uri)
            .then(|| self.location.target_selection_range.start.line as usize + 1)
    }

    fn from_server(server: ServerRunnable) -> Option<Self> {
        let location = server.location?;
        if server.kind != "cargo" {
            return None;
        }
        let args: CargoArguments = serde_json::from_value(server.args).ok()?;
        if args.override_cargo.is_some() || !args.workspace_root.is_absolute() {
            return None;
        }
        let [command, package_flag, package, target_flag, rest @ ..] = args.cargo_args.as_slice()
        else {
            return None;
        };
        if !matches!(package_flag.as_str(), "--package" | "-p") {
            return None;
        }
        let (kind, target, options) = match target_flag.as_str() {
            "--lib" => (TargetKind::Library, None, rest),
            flag => {
                let (name, options) = rest.split_first()?;
                let kind = match flag {
                    "--bin" => TargetKind::Binary,
                    "--example" => TargetKind::Example,
                    "--test" => TargetKind::Test,
                    _ => return None,
                };
                (kind, Some(name.clone()), options)
            }
        };
        let mut features = Vec::new();
        let mut options = options.iter();
        while let Some(option) = options.next() {
            let value = match option.as_str() {
                "--features" | "-F" => options.next()?.as_str(),
                _ => match option.strip_prefix("--features=") {
                    Some(value) => value,
                    None => continue,
                },
            };
            features.extend(
                value
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|feature| !feature.is_empty())
                    .map(str::to_owned),
            );
        }
        let mut arguments = args.executable_args;
        let (action, module, label) = match command.as_str() {
            "run" if arguments.is_empty() => (ActionId::RUN, false, "main".to_owned()),
            "test" => {
                let (name, options) = arguments.split_first()?;
                if name.is_empty()
                    || name.starts_with('-')
                    || !options.iter().all(|option| {
                        matches!(
                            option.as_str(),
                            "--exact" | "--include-ignored" | "--show-output" | "--nocapture"
                        )
                    })
                {
                    return None;
                }
                let module = !options
                    .iter()
                    .any(|option| option == "--exact" || option == "--include-ignored");
                (ActionId::TEST, module, name.clone())
            }
            _ => return None,
        };
        if module {
            arguments.remove(0);
        }
        if action == ActionId::TEST {
            // Keep parallel test output from splitting the harness result lines.
            arguments.retain(|argument| argument != "--nocapture");
        }
        Some(Self {
            location,
            root: args.workspace_root,
            package: package.clone(),
            target,
            kind,
            action,
            module,
            label,
            arguments,
            features,
        })
    }
}

fn containing<'a>(
    runnables: &'a [Runnable],
    uri: &Uri,
    position: Position,
) -> Option<&'a Runnable> {
    runnables
        .iter()
        .filter(|runnable| {
            let range = runnable.location.target_range;
            runnable.location.target_uri == *uri && range.start <= position && position < range.end
        })
        .max_by_key(|runnable| {
            let range = runnable.location.target_range;
            (range.start, Reverse(range.end))
        })
}

/// Adds the cursor actions to the Run menu and observes editor revisions.
pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    servers: &Rc<LanguageServers>,
    projects: &Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    let runnables = Rc::new(Runnables {
        servers: servers.clone(),
        projects: projects.clone(),
        probe: Rc::default(),
        marked: RefCell::default(),
    });
    cx.observe_documents(runnables.clone());
    for (item, title, id, order) in [
        ("run-at-cursor", "Run at Cursor", RUN_AT_CURSOR, 100),
        (
            "test-at-cursor",
            "Test at Cursor",
            "rust.test-at-cursor",
            101,
        ),
    ] {
        let command = CommandId::literal(id);
        let execute = runnables.clone();
        let availability = runnables.clone();
        cx.register_command(
            CommandDefinition::new(command.clone(), title, move |cx| execute.execute(cx))
                .available_when(move |shell, _, _| availability.at_cursor(shell).map(drop)),
        )?;
        cx.menu_item(MenuId::literal(MENU_RUN), item, title, command, None, order)?;
    }
    cx.key_binding("ctrl-shift-f10", CommandId::literal(RUN_AT_CURSOR), None)?;
    for (item, title, id, action, order) in [
        (
            "run",
            "Run Test",
            "rust.run-test-from-gutter",
            ActionId::TEST,
            10,
        ),
        (
            "debug",
            "Debug Test",
            "rust.debug-test-from-gutter",
            ActionId::DEBUG_TEST,
            20,
        ),
    ] {
        let command = CommandId::literal(id);
        let execute = runnables.clone();
        let available = runnables.clone();
        let check = action.clone();
        cx.register_command(
            CommandDefinition::new(command.clone(), title, move |cx| {
                let (launch, features) = execute
                    .at_gutter(cx.shell, cx.args)
                    .map_err(CommandError::failed)?;
                let debugger = if action == ActionId::DEBUG_TEST {
                    let debugger = cx
                        .services
                        .get::<super::debugger::Debugger>()
                        .ok_or_else(|| CommandError::failed("debugger unavailable"))?;
                    debugger.idle().map_err(CommandError::failed)?;
                    Some(debugger.ready())
                } else {
                    None
                };
                execute.projects.launch_source_test(
                    &launch.root,
                    launch.scope,
                    launch.arguments,
                    features,
                    cx,
                    debugger,
                )
            })
            .available_when(move |shell, services, args| {
                let (launch, _) = available.at_gutter(shell, args)?;
                if check == ActionId::DEBUG_TEST {
                    services
                        .get::<super::debugger::Debugger>()
                        .ok_or("debugger unavailable")?
                        .idle()?;
                }
                available.projects.source_test_available(
                    &launch.root,
                    &check,
                    launch.scope,
                    launch.arguments,
                )
            }),
        )?;
        cx.context_menu_item(
            MenuContext::Gutter(TEST_MARK.into()),
            item,
            title,
            command,
            None,
            order,
        )?;
    }

    let command = CommandId::literal("rust.debug-test-at-cursor");
    cx.register_command(
        CommandDefinition::new(command.clone(), "Debug Test at Cursor", {
            let runnables = runnables.clone();
            move |cx| {
                let debugger = cx
                    .services
                    .get::<super::debugger::Debugger>()
                    .ok_or_else(|| CommandError::failed("debugger unavailable"))?;
                debugger.idle().map_err(CommandError::failed)?;
                let (launch, name) = runnables
                    .test_at_cursor(cx.shell)
                    .map_err(CommandError::failed)?;
                runnables.projects.debug_source_test(
                    &launch.root,
                    launch.scope,
                    name,
                    cx,
                    debugger.ready(),
                )
            }
        })
        .available_when(move |shell, services, _| {
            services
                .get::<super::debugger::Debugger>()
                .ok_or("debugger unavailable")?
                .idle()?;
            runnables.test_at_cursor(shell).map(drop)
        }),
    )?;
    cx.menu_item(
        MenuId::literal(super::debugger::MENU),
        "debug-test-at-cursor",
        "Debug Test at Cursor",
        command.clone(),
        None,
        2,
    )?;
    cx.key_binding("ctrl-shift-f5", command, None)
}
