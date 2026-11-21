//! The Projects module through the platform's public API, with a provider
//! that runs shell scripts, so every path is exercised with real processes
//! but without a build tool.

use std::{
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandError, CommandId, Dependency, Module,
    ModuleManifest, Platform, SourceModel, TableModel, TextModel, TextPoint, Tone, TreeModel,
    ViewContent, ViewEvent, ViewId, ViewLocation, ViewTarget, document_session,
    task::{Captured, OutputLine, ProcessSpec},
};
use retrowork_projects::{
    ActionId, COMMAND_BUILD, COMMAND_OPEN, COMMAND_RERUN_FAILED, COMMAND_RERUN_TESTS, COMMAND_RUN,
    COMMAND_STOP, COMMAND_TEST, Diagnostic, Interpretation, Location, MAX_OUTPUT_LINES, Project,
    ProjectProvider, ProjectRegistry, ProjectWorkspace, ProjectsModule, Scope, Severity, Target,
    TargetKind, TestEvent, TestOutcome, Unit, VIEW_OUTPUT, VIEW_PROBLEMS, VIEW_TESTS, VIEW_TREE,
};
use semver::Version;

/// A directory is a project when it has `fake.project`. Each line of that
/// file names a target as `<kind> <name>`. Actions run `<action>.sh` with the
/// scope as its argument. Output lines `E <file>:<line> <message>` and
/// `W …` are diagnostics; `PASS <test>`, `FAIL <test> <file>:<line>`,
/// `failures:` and `OUT <test>` are test events. It cannot select single tests. The option
/// `program` replaces the shell that runs the scripts.
struct FakeProvider;

impl ProjectProvider for FakeProvider {
    fn actions(&self) -> &'static [retrowork_projects::ActionDefinition] {
        retrowork_projects::STANDARD_ACTIONS
    }
    fn id(&self) -> &'static str {
        "fake"
    }
    fn name(&self) -> &'static str {
        "Fake"
    }
    fn detect(&self, directory: &Path) -> bool {
        directory.join("fake.project").is_file()
    }
    fn discovery(&self, directory: &Path) -> ProcessSpec {
        ProcessSpec::new("/bin/sh", directory).args([
            "-c",
            "if [ -f discovery.sh ]; then sh discovery.sh; else cat fake.project; fi",
        ])
    }
    fn parse_discovery(&self, directory: &Path, output: &Captured) -> Result<Project, String> {
        let targets = output
            .stdout
            .lines()
            .map(|line| {
                let (kind, name) = line.split_once(' ').ok_or(format!("bad line `{line}`"))?;
                let kind = match kind {
                    "bin" => TargetKind::Binary,
                    "lib" => TargetKind::Library,
                    other => return Err(format!("unknown kind `{other}`")),
                };
                Ok(Target {
                    id: format!("{}:{name}", kind.label()),
                    name: name.to_owned(),
                    kind,
                    source: Some(directory.join(format!("{name}.src"))),
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(Project {
            provider: "fake".into(),
            name: "demo".into(),
            root: directory.to_owned(),
            units: vec![Unit {
                id: "core".into(),
                name: "core".into(),
                version: Some("1.0".into()),
                manifest: directory.join("fake.project"),
                targets,
                features: Vec::new(),
            }],
        })
    }
    fn availability(
        &self,
        project: &Project,
        action: &ActionId,
        scope: &Scope,
    ) -> Result<(), String> {
        if let Scope::Target { unit, target } = scope {
            let target = project
                .unit(unit)
                .unwrap()
                .targets
                .iter()
                .find(|item| &item.id == target)
                .unwrap();
            if *action == ActionId::RUN
                && !matches!(target.kind, TargetKind::Binary | TargetKind::Example)
            {
                return Err(format!("{} cannot run", target.name));
            }
        }
        Ok(())
    }
    fn plan(
        &self,
        project: &Project,
        action: &ActionId,
        scope: &Scope,
        options: &serde_json::Value,
    ) -> Result<ProcessSpec, String> {
        let scope = match scope {
            Scope::Project => "project".to_owned(),
            Scope::Unit(unit) => format!("unit-{unit}"),
            Scope::Target { unit, target } => {
                let selected = project
                    .unit(unit)
                    .unwrap()
                    .targets
                    .iter()
                    .find(|item| &item.id == target)
                    .unwrap();
                let (kind, name) = (&selected.kind, &selected.name);
                if *action == ActionId::RUN
                    && !matches!(kind, TargetKind::Binary | TargetKind::Example)
                {
                    return Err(format!("{name} cannot run"));
                }
                format!("target-{name}")
            }
        };
        let script = format!("{}.sh", action.as_str());
        let program = options["program"].as_str().unwrap_or("/bin/sh");
        Ok(ProcessSpec::new(program, &project.root).args([script, scope]))
    }
    fn interpret(&self, project: &Project, line: &OutputLine) -> Vec<Interpretation> {
        let mut items = vec![Interpretation::Line {
            text: line.text.clone(),
            tone: Tone::Normal,
        }];
        let test = match line.text.split_once(' ') {
            Some(("PASS", name)) => Some(TestEvent::Finished {
                name: name.into(),
                outcome: TestOutcome::Passed,
                location: None,
            }),
            Some(("FAIL", rest)) => rest.split_once(' ').map(|(name, place)| {
                let (file, number) = place.split_once(':').unwrap();
                TestEvent::Finished {
                    name: name.into(),
                    outcome: TestOutcome::Failed,
                    location: Some(Location {
                        file: project.root.join(file),
                        line: number.parse().unwrap(),
                        column: 1,
                    }),
                }
            }),
            Some(("OUT", name)) => Some(TestEvent::OutputStart(name.into())),
            _ if line.text == "failures:" => Some(TestEvent::OutputEnd),
            _ => None,
        };
        items.extend(test.map(Interpretation::Test));
        let severity = match line.text.get(..2) {
            Some("E ") => Some(Severity::Error),
            Some("W ") => Some(Severity::Warning),
            _ => None,
        };
        if let Some(severity) = severity {
            let rest = &line.text[2..];
            let (place, message) = rest.split_once(' ').unwrap_or((rest, ""));
            let (file, number) = place.split_once(':').unwrap_or((place, "1"));
            items.push(Interpretation::Diagnostic(Diagnostic {
                severity,
                message: message.to_owned(),
                location: Some(Location {
                    file: project.root.join(file),
                    line: number.parse().unwrap_or(1),
                    column: 1,
                }),
            }));
        }
        items
    }
}

struct FakeModule;

impl Module for FakeModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.fake", "Fake", Version::new(1, 0, 0))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }
    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.require_service::<ProjectRegistry>()?
            .register(cx, Arc::new(FakeProvider))?;
        Ok(())
    }
}

fn platform() -> Platform {
    let platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule)
        .module(FakeModule)
        .build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    platform
}

/// A fake project whose build script prints `build_script`.
fn project(build_script: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| fs::write(directory.path().join(name), text).unwrap();
    retrowork_projects::config::ProjectConfig::new("demo".into(), "fake".into(), vec![])
        .create(directory.path())
        .unwrap();
    write("fake.project", "bin tool\nlib core\n");
    write("build.sh", build_script);
    write("run.sh", "echo \"running $1\"; sleep 30\n");
    write("test.sh", "echo \"testing $1\"\n");
    write("main.src", "first\nsecond\nthird\nfourth\n");
    write("tool.src", "tool source\n");
    directory
}

fn view(id: &str) -> ViewTarget {
    ViewTarget::View(ViewId::new(id).unwrap())
}

fn command(id: &str) -> CommandId {
    CommandId::new(id).unwrap()
}

/// Runs inbox completions until `condition` holds.
fn settle(platform: &mut Platform, what: &str, condition: impl Fn(&Platform) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition(platform) {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        platform.wait(Duration::from_millis(50));
        platform.pump();
    }
}

fn workspace(platform: &Platform) -> Rc<ProjectWorkspace> {
    platform.services().get::<ProjectWorkspace>().unwrap()
}

fn open(platform: &mut Platform, directory: &Path) {
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::InputSubmitted(directory.display().to_string()),
        )
        .unwrap();
    settle(platform, "the project is open", |platform| {
        workspace(platform).project().is_some() && !workspace(platform).is_discovering()
    });
}

fn tree(platform: &Platform) -> TreeModel {
    match platform.view_content(&ViewId::literal(VIEW_TREE)) {
        Some(ViewContent::Tree(tree)) => tree,
        other => panic!("not a tree: {other:?}"),
    }
}

fn output(platform: &Platform) -> TextModel {
    match platform.view_content(&ViewId::literal(VIEW_OUTPUT)) {
        Some(ViewContent::Text(text)) => text,
        other => panic!("not text: {other:?}"),
    }
}

fn header(platform: &Platform) -> String {
    output(platform).header.unwrap().text
}

fn lines(platform: &Platform) -> Vec<String> {
    output(platform)
        .lines
        .iter()
        .map(|line| line.text.clone())
        .collect()
}

/// Where the source document was last asked to move its cursor.
fn revealed(source: &SourceModel) -> Option<TextPoint> {
    source.reveal.map(|reveal| reveal.point)
}

fn problems(platform: &Platform) -> TableModel {
    match platform.view_content(&ViewId::literal(VIEW_PROBLEMS)) {
        Some(ViewContent::Table(table)) => table,
        other => panic!("not a table: {other:?}"),
    }
}

fn finish(platform: &mut Platform) {
    settle(platform, "the task finishes", |platform| {
        !workspace(platform).is_running()
    });
}

fn execute(platform: &mut Platform, id: &str) -> Result<(), CommandError> {
    platform.execute(&command(id), None)
}

#[test]
fn opening_a_directory_shows_its_units_and_targets() {
    let directory = project("echo ok\n");
    let mut platform = platform();
    assert_eq!(
        tree(&platform).empty_hint,
        "Use File > Import Project or Open Project."
    );
    assert!(tree(&platform).input.is_none());
    assert_eq!(header(&platform), "No task has run yet.");

    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::InputSubmitted(directory.path().display().to_string()),
        )
        .unwrap();
    assert!(workspace(&platform).is_discovering());
    settle(&mut platform, "the project is open", |platform| {
        workspace(platform).project().is_some() && !workspace(platform).is_discovering()
    });

    let tree = tree(&platform);
    let shown: Vec<(usize, String, String)> = tree
        .visible()
        .into_iter()
        .map(|(depth, node)| (depth, node.id.clone(), node.label.clone()))
        .collect();
    assert!(
        shown
            .iter()
            .any(|(_, id, label)| id == "p1/project" && label == "demo (Fake)")
    );
    assert!(
        shown
            .iter()
            .any(|(_, id, _)| id == "p1/target:core:bin:tool")
    );
    assert!(shown.iter().any(|(_, _, label)| label == "Build Targets"));
    assert_eq!(tree.selected.as_deref(), Some("p1/project"));
    assert_eq!(platform.shell().status(), "Opened demo (1 unit, Fake)");
    let trace: Vec<String> = platform
        .shell()
        .trace()
        .since(0)
        .into_iter()
        .map(|event| event.kind)
        .collect();
    assert!(trace.contains(&"project.discovering".to_owned()));
    assert!(trace.contains(&"project.opened".to_owned()));
}

#[test]
fn directories_that_cannot_be_opened_say_why() {
    let mut platform = platform();
    let submit = |platform: &mut Platform, text: &str| {
        platform.view_event(&view(VIEW_TREE), ViewEvent::InputSubmitted(text.into()))
    };
    assert_eq!(
        submit(&mut platform, "   "),
        Err(CommandError::Failed(
            "type the directory of a project".into()
        ))
    );
    submit(&mut platform, "/no/such/place").unwrap();
    settle(&mut platform, "missing folder", |p| {
        !workspace(p).is_discovering()
    });
    assert!(
        platform
            .shell()
            .status()
            .contains("/no/such/place is not a directory")
    );

    let plain = tempfile::tempdir().unwrap();
    submit(&mut platform, &plain.path().display().to_string()).unwrap();
    settle(
        &mut platform,
        "unconfigured folder is rejected",
        |platform| !workspace(platform).is_discovering(),
    );
    assert!(platform.shell().status().contains("Import Project"));

    let broken = tempfile::tempdir().unwrap();
    retrowork_projects::config::ProjectConfig::new("broken".into(), "fake".into(), vec![])
        .create(broken.path())
        .unwrap();
    fs::write(broken.path().join("fake.project"), "jar thing\n").unwrap();
    submit(&mut platform, &broken.path().display().to_string()).unwrap();
    settle(&mut platform, "discovery fails", |platform| {
        tree(platform).empty_hint.starts_with("Cannot open")
    });
    assert!(tree(&platform).empty_hint.ends_with(": unknown kind `jar`"));
    assert!(workspace(&platform).project().is_none());
    assert_eq!(
        execute(&mut platform, COMMAND_BUILD),
        Err(CommandError::Failed(
            "no project is open; use File > Open Project".into()
        ))
    );
}

#[test]
fn open_project_command_brings_the_tree_forward_and_focuses_its_field() {
    let mut platform = platform();
    execute(&mut platform, COMMAND_OPEN).unwrap();
    assert_eq!(
        platform
            .shell()
            .active_view(ViewLocation::Left)
            .map(|view| view.as_str()),
        Some(VIEW_TREE)
    );
    assert_eq!(
        match platform.shell_mut().take_path_request().unwrap() {
            retrowork_platform::PathRequest::Folder(request) => request.command,
            _ => panic!("expected folder picker"),
        },
        CommandId::literal(COMMAND_OPEN)
    );
}

#[test]
fn a_successful_build_streams_output_and_reports_success() {
    let directory = project("echo \"building $1\"; echo progress >&2\n");
    let mut platform = platform();
    open(&mut platform, directory.path());
    execute(&mut platform, COMMAND_BUILD).unwrap();
    assert!(workspace(&platform).is_running());
    assert_eq!(header(&platform), "Build demo: running");
    assert_eq!(
        platform
            .shell()
            .active_view(ViewLocation::Bottom)
            .map(|view| view.as_str()),
        Some(VIEW_OUTPUT)
    );
    finish(&mut platform);
    // Lines of the two streams come through separate pipes, so only the
    // order within each stream is defined.
    let mut lines = lines(&platform);
    assert_eq!(lines.remove(0), "> /bin/sh build.sh project");
    lines.sort();
    assert_eq!(lines, ["building project", "progress"]);
    let header = header(&platform);
    assert!(
        header.starts_with("Build demo: succeeded after "),
        "{header}"
    );
    assert_eq!(platform.shell().status(), header);
    assert!(problems(&platform).rows.is_empty());
}

#[test]
fn diagnostics_are_listed_and_open_their_file_at_the_line() {
    let directory =
        project("echo 'E main.src:3 cannot compile'; echo 'W main.src:1 unused'; exit 2\n");
    let mut platform = platform();
    open(&mut platform, directory.path());
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);

    let header = header(&platform);
    assert!(
        header.starts_with("Build demo: failed (exit code 2) after "),
        "{header}"
    );
    assert!(header.ends_with("; 1 error, 1 warning"), "{header}");
    let table = problems(&platform);
    let rows: Vec<Vec<String>> = table.rows.iter().map(|row| row.cells.clone()).collect();
    assert_eq!(
        rows,
        [
            ["error", "cannot compile", "main.src:3:1", "Fake"],
            ["warning", "unused", "main.src:1:1", "Fake"],
        ]
    );
    assert_eq!(table.rows[0].tone, Tone::Error);

    platform
        .view_event(&view(VIEW_PROBLEMS), ViewEvent::RowSelect(0))
        .unwrap();
    settle(
        &mut platform,
        "source is loaded",
        |platform| matches!(platform.document_content(platform.shell().documents()[0].id), Some(ViewContent::Source(text)) if !text.text.is_empty()),
    );
    let documents = platform.shell().documents();
    assert_eq!(documents.len(), 1);
    assert_eq!(documents[0].title, "main.src");
    assert_eq!(
        PathBuf::from(&documents[0].resource),
        directory.path().join("main.src")
    );
    let source =
        |platform: &Platform| match platform.document_content(platform.shell().documents()[0].id) {
            Some(ViewContent::Source(text)) => text,
            other => panic!("not source: {other:?}"),
        };
    assert_eq!(revealed(&source(&platform)), Some(TextPoint::new(3, 1)));
    assert_eq!(source(&platform).text.lines().nth(2).unwrap(), "third");
    assert_eq!(problems(&platform).selected, Some(0));

    // The same file is reused and moves to the other line.
    platform
        .view_event(&view(VIEW_PROBLEMS), ViewEvent::RowSelect(1))
        .unwrap();
    assert_eq!(platform.shell().documents().len(), 1);
    assert_eq!(revealed(&source(&platform)), Some(TextPoint::new(1, 1)));
    // A row that does not exist is ignored.
    platform
        .view_event(&view(VIEW_PROBLEMS), ViewEvent::RowSelect(9))
        .unwrap();
    assert_eq!(problems(&platform).selected, Some(1));
}

#[test]
fn diagnostics_of_open_documents_follow_the_task_problems_and_open_their_place() {
    let directory = project("echo 'E main.src:3 cannot compile'; exit 2\n");
    let elsewhere = tempfile::tempdir().unwrap();
    let outside = elsewhere.path().join("outside.src");
    fs::write(&outside, "one\ntwo\n").unwrap();
    let mut platform = platform();
    open(&mut platform, directory.path());
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    let mut sessions = Vec::new();
    for path in [directory.path().join("tool.src"), outside.clone()] {
        retrowork_editor::open_source(platform.shell_mut(), &path, TextPoint::default());
        execute(
            &mut platform,
            retrowork_platform::core::COMMAND_CLEAR_OUTPUT,
        )
        .unwrap();
        let id = platform.shell().active_document().unwrap().id;
        settle(&mut platform, "the source loads", |platform| {
            platform
                .shell()
                .document(id)
                .unwrap()
                .provider
                .session()
                .is_some()
        });
        sessions.push((
            id,
            platform
                .shell()
                .document(id)
                .unwrap()
                .provider
                .session()
                .unwrap(),
        ));
    }
    let diagnostic = |line, column, severity, message: &str| document_session::Diagnostic {
        start: TextPoint::new(line, column),
        end: TextPoint::new(line, column + 2),
        severity,
        message: message.into(),
        source: "checker".into(),
    };
    sessions[0]
        .1
        .set_diagnostics(vec![diagnostic(1, 6, Severity::Warning, "odd tool")]);
    sessions[1]
        .1
        .set_diagnostics(vec![diagnostic(2, 2, Severity::Note, "consider this")]);
    let table = problems(&platform);
    let rows: Vec<Vec<String>> = table.rows.iter().map(|row| row.cells.clone()).collect();
    assert_eq!(
        rows,
        [
            ["error", "cannot compile", "main.src:3:1", "Fake"].map(String::from),
            ["warning", "odd tool", "tool.src:1:6", "checker"].map(String::from),
            [
                "note".to_owned(),
                "consider this".to_owned(),
                format!("{}:2:2", outside.display()),
                "checker".to_owned()
            ],
        ]
    );
    assert_eq!(table.rows[2].tone, Tone::Muted);

    // The open document is revealed in place at the line and column.
    platform
        .view_event(&view(VIEW_PROBLEMS), ViewEvent::RowSelect(1))
        .unwrap();
    assert_eq!(platform.shell().documents().len(), 2);
    assert_eq!(
        platform.shell().active_document().unwrap().id,
        sessions[0].0
    );
    let source = match platform.document_content(sessions[0].0) {
        Some(ViewContent::Source(source)) => source,
        other => panic!("not source: {other:?}"),
    };
    assert_eq!(revealed(&source), Some(TextPoint::new(1, 6)));
    assert_eq!(problems(&platform).selected, Some(1));

    // Closing a document removes its diagnostics from the list.
    platform.close_document(sessions[1].0);
    assert_eq!(problems(&platform).rows.len(), 2);
}

#[test]
fn the_selected_tree_node_decides_the_scope() {
    let directory = project("echo \"building $1\"\n");
    let mut platform = platform();
    open(&mut platform, directory.path());
    let tree_event = |platform: &mut Platform, event| platform.view_event(&view(VIEW_TREE), event);

    tree_event(
        &mut platform,
        ViewEvent::TreeSelect("p1/target:core:bin:tool".into()),
    )
    .unwrap();
    execute(&mut platform, COMMAND_TEST).unwrap();
    finish(&mut platform);
    assert_eq!(lines(&platform)[1], "testing target-tool");
    assert!(header(&platform).starts_with("Test bin tool: succeeded"));

    // Clicking a folder toggles it and also selects it.
    tree_event(&mut platform, ViewEvent::TreeToggle("p1/unit:core".into())).unwrap();
    assert!(
        !tree(&platform)
            .visible()
            .iter()
            .any(|(_, node)| node.id == "p1/target:core:bin:tool")
    );
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    assert_eq!(lines(&platform)[1], "building unit-core");
    tree_event(&mut platform, ViewEvent::TreeToggle("p1/unit:core".into())).unwrap();
    assert!(
        tree(&platform)
            .visible()
            .iter()
            .any(|(_, node)| node.id == "p1/target:core:bin:tool")
    );

    tree_event(
        &mut platform,
        ViewEvent::TreeSelect("p1/target:core:lib:core".into()),
    )
    .unwrap();
    assert_eq!(
        execute(&mut platform, COMMAND_RUN),
        Err(CommandError::Failed("core cannot run".into()))
    );
    assert!(!workspace(&platform).is_running());

    // Activating a target opens its source.
    tree_event(
        &mut platform,
        ViewEvent::TreeActivate("p1/target:core:bin:tool".into()),
    )
    .unwrap();
    assert_eq!(platform.shell().documents()[0].title, "tool.src");
}

#[test]
fn a_running_task_can_be_cancelled_and_blocks_other_work_until_then() {
    let directory = project("echo ok\n");
    let mut platform = platform();
    open(&mut platform, directory.path());
    assert_eq!(
        execute(&mut platform, COMMAND_STOP),
        Err(CommandError::Failed("nothing is running".into()))
    );
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::TreeSelect("p1/target:core:bin:tool".into()),
        )
        .unwrap();
    execute(&mut platform, COMMAND_RUN).unwrap();
    settle(&mut platform, "the program prints", |platform| {
        lines(platform)
            .iter()
            .any(|line| line == "running target-tool")
    });

    assert_eq!(
        execute(&mut platform, COMMAND_BUILD),
        Err(CommandError::Failed(
            "a task is already running; stop it first".into()
        ))
    );
    let reopen = platform.view_event(
        &view(VIEW_TREE),
        ViewEvent::InputSubmitted(directory.path().display().to_string()),
    );
    reopen.unwrap();
    settle(&mut platform, "duplicate open completes", |p| {
        !workspace(p).is_discovering()
    });

    let stopped_at = Instant::now();
    execute(&mut platform, COMMAND_STOP).unwrap();
    assert_eq!(platform.shell().status(), "Stopping Run bin tool…");
    finish(&mut platform);
    assert!(stopped_at.elapsed() < Duration::from_secs(5));
    let header = header(&platform);
    assert!(
        header.starts_with("Run bin tool: cancelled after "),
        "{header}"
    );
    assert_eq!(output(&platform).header.unwrap().tone, Tone::Warning);
    let finished: Vec<String> = platform
        .shell()
        .trace()
        .since(0)
        .into_iter()
        .filter(|event| event.kind == "task.finished")
        .map(|event| event.detail)
        .collect();
    assert_eq!(finished.len(), 1);
    assert!(finished[0].contains("cancelled"));
}

#[test]
fn output_keeps_only_the_newest_lines() {
    let directory = project("i=0; while [ $i -lt 25000 ]; do echo line-$i; i=$((i+1)); done\n");
    let mut platform = platform();
    open(&mut platform, directory.path());
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    let lines = lines(&platform);
    assert_eq!(lines.len(), MAX_OUTPUT_LINES);
    assert_eq!(lines.last().unwrap(), "line-24999");
    assert_eq!(lines[0], "line-15000");
    let header = header(&platform);
    assert!(
        header.ends_with(" (15001 earlier lines not kept)"),
        "{header}"
    );
}

#[test]
fn a_new_task_starts_with_empty_output_and_problems() {
    let directory = project("echo 'E main.src:2 bad'; exit 1\n");
    let mut platform = platform();
    open(&mut platform, directory.path());
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    assert_eq!(workspace(&platform).problems().len(), 1);
    execute(&mut platform, COMMAND_TEST).unwrap();
    finish(&mut platform);
    assert!(workspace(&platform).problems().is_empty());
    assert_eq!(
        lines(&platform),
        ["> /bin/sh test.sh project", "testing project"]
    );
}

#[test]
fn another_open_is_rejected_until_discovery_finishes() {
    let directory = project("echo built");
    let mut platform = platform();
    let event = || ViewEvent::InputSubmitted(directory.path().display().to_string());
    platform.view_event(&view(VIEW_TREE), event()).unwrap();
    let error = platform.view_event(&view(VIEW_TREE), event()).unwrap_err();
    assert!(
        error.to_string().contains("discovery is already running"),
        "{error}"
    );
    settle(&mut platform, "the first discovery completes", |platform| {
        workspace(platform).project().is_some() && !workspace(platform).is_discovering()
    });
    assert_eq!(
        workspace(&platform).project().unwrap().root,
        directory.path()
    );
    open(&mut platform, directory.path());
}

#[test]
fn failed_replacement_keeps_the_current_project_and_selection() {
    let original = project("echo original");
    let broken = project("echo broken");
    fs::write(broken.path().join("fake.project"), "invalid metadata").unwrap();
    let mut platform = platform();
    open(&mut platform, original.path());
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::TreeSelect("p1/unit:core".into()),
        )
        .unwrap();
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::InputSubmitted(broken.path().display().to_string()),
        )
        .unwrap();
    settle(&mut platform, "replacement fails", |platform| {
        platform.shell().status().starts_with("Cannot open")
    });
    assert_eq!(
        workspace(&platform).project().unwrap().root,
        original.path()
    );
    assert_eq!(tree(&platform).selected.as_deref(), Some("p1/unit:core"));
}

#[test]
fn reopening_a_diagnostic_after_closing_its_source_preserves_the_location() {
    let directory = project("echo 'E main.src:3 cannot compile'; exit 2");
    let mut platform = platform();
    open(&mut platform, directory.path());
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    for _ in 0..3 {
        platform
            .view_event(&view(VIEW_PROBLEMS), ViewEvent::RowSelect(0))
            .unwrap();
        settle(
            &mut platform,
            "source is loaded",
            |platform| matches!(platform.document_content(platform.shell().documents()[0].id), Some(ViewContent::Source(text)) if !text.text.is_empty()),
        );
        match platform.document_content(platform.shell().documents()[0].id) {
            Some(ViewContent::Source(text)) => {
                assert_eq!(revealed(&text), Some(TextPoint::new(3, 1)))
            }
            other => panic!("unexpected source: {other:?}"),
        }
        let buffer = match platform.document_content(platform.shell().documents()[0].id) {
            Some(ViewContent::Source(text)) => Arc::downgrade(&text.text),
            _ => unreachable!(),
        };
        platform.close_document(platform.shell().documents()[0].id);
        assert!(
            buffer.upgrade().is_none(),
            "closed buffers must be released"
        );
    }
}

#[test]
fn discovery_keeps_the_current_project_and_can_be_cancelled() {
    let original = project("echo original");
    let replacement = project("echo replacement");
    fs::write(
        replacement.path().join("discovery.sh"),
        "echo ready > discovery.ready; sleep 60; cat fake.project",
    )
    .unwrap();
    let mut platform = platform();
    open(&mut platform, original.path());
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::InputSubmitted(replacement.path().display().to_string()),
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !replacement.path().join("discovery.ready").exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(workspace(&platform).is_discovering());
    assert_eq!(
        workspace(&platform).project().unwrap().root,
        original.path()
    );
    assert!(!tree(&platform).roots.is_empty());
    execute(&mut platform, COMMAND_STOP).unwrap();
    settle(
        &mut platform,
        "discovery cancellation completes",
        |platform| !workspace(platform).is_discovering(),
    );
    assert_eq!(
        workspace(&platform).project().unwrap().root,
        original.path()
    );
    assert_eq!(platform.shell().status(), "Project discovery cancelled");
    fs::remove_file(replacement.path().join("discovery.sh")).unwrap();
    open(&mut platform, replacement.path());
    assert_eq!(
        workspace(&platform).project().unwrap().root,
        replacement.path()
    );
}

#[test]
fn stale_tree_selection_never_becomes_project_scope() {
    let directory = project("echo built");
    let mut platform = platform();
    open(&mut platform, directory.path());
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::TreeSelect("p1/unit:core".into()),
        )
        .unwrap();
    assert!(
        platform
            .view_event(
                &view(VIEW_TREE),
                ViewEvent::TreeSelect("p1/target:gone:bin:missing".into())
            )
            .is_err()
    );
    assert_eq!(tree(&platform).selected.as_deref(), Some("p1/unit:core"));
}

#[test]
fn import_and_open_are_distinct_and_import_never_overwrites_configuration() {
    use retrowork_projects::{
        COMMAND_CLOSE, COMMAND_IMPORT,
        config::{CONFIG_PATH, ProjectConfig},
    };
    let directory = project("echo imported");
    fs::remove_file(directory.path().join(CONFIG_PATH)).unwrap();
    let mut platform = platform();
    let args = serde_json::json!({"directory": directory.path()});
    platform
        .execute(&command(COMMAND_OPEN), Some(&args))
        .unwrap();
    settle(
        &mut platform,
        "Open rejects a folder without configuration",
        |p| !workspace(p).is_discovering(),
    );
    assert!(workspace(&platform).project().is_none());
    assert!(!directory.path().join(CONFIG_PATH).exists());
    platform
        .execute(&command(COMMAND_IMPORT), Some(&args))
        .unwrap();
    settle(&mut platform, "import completes", |p| {
        !workspace(p).is_discovering()
    });
    assert_eq!(
        ProjectConfig::load(directory.path()).unwrap().provider,
        "fake"
    );
    assert!(workspace(&platform).project().is_some());
    platform.execute(&command(COMMAND_CLOSE), None).unwrap();
    let original = fs::read(directory.path().join(CONFIG_PATH)).unwrap();
    platform
        .execute(&command(COMMAND_IMPORT), Some(&args))
        .unwrap();
    settle(&mut platform, "repeat import fails", |p| {
        !workspace(p).is_discovering()
    });
    assert!(workspace(&platform).project().is_none());
    assert_eq!(
        fs::read(directory.path().join(CONFIG_PATH)).unwrap(),
        original
    );
    open(&mut platform, directory.path());
    open(&mut platform, directory.path());
    assert_eq!(tree(&platform).roots.len(), 1);
}

#[test]
fn two_projects_keep_task_output_and_selection_with_their_owner() {
    let first = project("sleep 0.2; echo first-project");
    let second = project("echo second-project");
    let mut platform = platform();
    open(&mut platform, first.path());
    execute(&mut platform, COMMAND_BUILD).unwrap();
    open(&mut platform, second.path());
    assert_eq!(tree(&platform).roots.len(), 2);
    assert!(lines(&platform).is_empty());
    assert!(execute(&mut platform, COMMAND_BUILD).is_err());
    finish(&mut platform);
    assert!(lines(&platform).is_empty());
    platform
        .view_event(&view(VIEW_TREE), ViewEvent::TreeSelect("p1/project".into()))
        .unwrap();
    assert!(lines(&platform).iter().any(|line| line == "first-project"));
    platform
        .view_event(&view(VIEW_TREE), ViewEvent::TreeSelect("p2/project".into()))
        .unwrap();
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    assert!(lines(&platform).iter().any(|line| line == "second-project"));
    execute(&mut platform, retrowork_projects::COMMAND_CLOSE).unwrap();
    assert_eq!(tree(&platform).roots.len(), 1);
    assert_eq!(workspace(&platform).project().unwrap().root, first.path());
    assert!(lines(&platform).iter().any(|line| line == "first-project"));
}

#[test]
fn logical_directories_load_lazily_and_files_open_as_documents() {
    let directory = project("echo ok");
    fs::create_dir(directory.path().join("src")).unwrap();
    fs::write(directory.path().join("src/lib.rs"), "pub fn example() {}\n").unwrap();
    let mut platform = platform();
    open(&mut platform, directory.path());
    assert!(
        !tree(&platform)
            .visible()
            .iter()
            .any(|(_, node)| node.label == "lib.rs")
    );
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::TreeToggle("p1/file:src".into()),
        )
        .unwrap();
    settle(&mut platform, "source directory is listed", |p| {
        tree(p)
            .visible()
            .iter()
            .any(|(_, node)| node.label == "lib.rs")
    });
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::TreeActivate("p1/file:src/lib.rs".into()),
        )
        .unwrap();
    let id = platform.shell().documents()[0].id;
    settle(
        &mut platform,
        "source is loaded",
        |p| matches!(p.document_content(id), Some(ViewContent::Source(source)) if source.text.contains("example")),
    );
    assert_eq!(platform.shell().documents()[0].title, "lib.rs");
}

#[test]
fn a_plain_folder_imports_without_a_tool_and_reopens_with_its_configuration() {
    use retrowork_projects::{COMMAND_CLOSE, COMMAND_IMPORT, config::ProjectConfig};
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join("docs")).unwrap();
    let mut platform = platform();
    let args = serde_json::json!({"directory": directory.path()});
    platform
        .execute(&command(COMMAND_IMPORT), Some(&args))
        .unwrap();
    settle(&mut platform, "plain import", |p| {
        !workspace(p).is_discovering()
    });
    assert_eq!(
        ProjectConfig::load(directory.path()).unwrap().provider,
        "projects.files"
    );
    assert_eq!(tree(&platform).roots[0].children[0].label, "Documentation");
    assert!(
        execute(&mut platform, COMMAND_BUILD)
            .unwrap_err()
            .to_string()
            .contains("no build-tool provider")
    );
    execute(&mut platform, COMMAND_CLOSE).unwrap();
    open(&mut platform, directory.path());
    assert_eq!(
        workspace(&platform).project().unwrap().root,
        directory.path()
    );
}

#[test]
fn cancelled_import_leaves_no_configuration() {
    use retrowork_projects::{COMMAND_IMPORT, config::CONFIG_PATH};
    let directory = project("echo ok");
    fs::remove_file(directory.path().join(CONFIG_PATH)).unwrap();
    fs::write(
        directory.path().join("discovery.sh"),
        "sleep 1; cat fake.project",
    )
    .unwrap();
    let mut platform = platform();
    platform
        .execute(
            &command(COMMAND_IMPORT),
            Some(&serde_json::json!({"directory": directory.path()})),
        )
        .unwrap();
    execute(&mut platform, COMMAND_STOP).unwrap();
    settle(&mut platform, "cancelled import", |p| {
        !workspace(p).is_discovering()
    });
    assert!(!directory.path().join(CONFIG_PATH).exists());
    assert!(workspace(&platform).project().is_none());
}

#[test]
fn explicit_logical_roots_override_conventions_and_cannot_escape_the_project() {
    use retrowork_projects::config::{CONFIG_PATH, Group, LogicalRoot, ProjectConfig};
    let directory = project("echo ok");
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join("manual")).unwrap();
    fs::write(directory.path().join("manual/guide.txt"), "guide").unwrap();
    std::os::unix::fs::symlink(outside.path(), directory.path().join("escape")).unwrap();
    fs::remove_file(directory.path().join(CONFIG_PATH)).unwrap();
    ProjectConfig::new(
        "My Project".into(),
        "fake".into(),
        vec![
            LogicalRoot {
                group: Group::Documentation,
                path: "manual".into(),
            },
            LogicalRoot {
                group: Group::Other,
                path: "escape".into(),
            },
            LogicalRoot {
                group: Group::Other,
                path: "missing".into(),
            },
        ],
    )
    .create(directory.path())
    .unwrap();
    let mut platform = platform();
    open(&mut platform, directory.path());
    assert!(tree(&platform).roots[0].label.starts_with("My Project"));
    let visible = tree(&platform);
    let ids: Vec<_> = visible
        .visible()
        .iter()
        .map(|(_, node)| node.id.as_str())
        .collect();
    assert!(ids.contains(&"p1/file:manual"));
    assert!(!ids.contains(&"p1/file:escape"));
    assert!(!ids.contains(&"p1/file:missing"));
}

#[test]
fn stale_selection_cannot_change_the_active_project() {
    let first = project("echo first");
    let second = project("echo second");
    let mut platform = platform();
    open(&mut platform, first.path());
    open(&mut platform, second.path());
    assert!(
        platform
            .view_event(
                &view(VIEW_TREE),
                ViewEvent::TreeSelect("p1/unit:removed".into())
            )
            .is_err()
    );
    assert_eq!(workspace(&platform).project().unwrap().root, second.path());
}

#[test]
fn open_projects_lists_every_session_with_its_declared_generated_paths() {
    use retrowork_projects::config::{CONFIG_PATH, Group, LogicalRoot, ProjectConfig};
    let first = project("echo first");
    let second = project("echo second");
    fs::remove_file(second.path().join(CONFIG_PATH)).unwrap();
    ProjectConfig::new(
        "second".into(),
        "fake".into(),
        vec![
            LogicalRoot {
                group: Group::Sources,
                path: "src".into(),
            },
            LogicalRoot {
                group: Group::Generated,
                path: "gen/api".into(),
            },
        ],
    )
    .create(second.path())
    .unwrap();
    let mut platform = platform();
    assert!(workspace(&platform).open_projects().is_empty());
    open(&mut platform, first.path());
    open(&mut platform, second.path());
    view_select(&mut platform, "p1/project");

    let open = workspace(&platform).open_projects();
    let names: Vec<_> = open.iter().map(|project| project.name.as_str()).collect();
    assert_eq!(
        names,
        ["demo", "second"],
        "oldest first, whichever is active"
    );
    assert!(open[0].generated.is_empty());
    assert_eq!(open[1].generated, [PathBuf::from("gen/api")]);
    assert_eq!(open[1].root, second.path());
    assert_eq!(Group::Generated.title(), "Generated Sources");
}

/// Selects a project tree node as a click would.
fn view_select(platform: &mut Platform, node: &str) {
    platform
        .view_event(&view(VIEW_TREE), ViewEvent::TreeSelect(node.into()))
        .unwrap();
}

fn tests_tree(platform: &Platform) -> TreeModel {
    match platform.view_content(&ViewId::literal(VIEW_TESTS)) {
        Some(ViewContent::Tree(tree)) => tree,
        other => panic!("not a tree: {other:?}"),
    }
}

fn test_labels(platform: &Platform) -> Vec<String> {
    tests_tree(platform)
        .visible()
        .into_iter()
        .map(|(_, node)| node.label.clone())
        .collect()
}

#[test]
fn actions_use_configured_options_and_a_scope_chosen_outside_the_tree() {
    let directory = project("echo ok\n");
    let mut platform = platform();
    let workspace = workspace(&platform);
    assert_eq!(
        workspace.configure(ActionId::BUILD, serde_json::json!({})),
        Err("no project is open".into())
    );
    assert_eq!(
        workspace.set_scope(Scope::Project),
        Err("no project is open".into())
    );
    open(&mut platform, directory.path());
    assert_eq!(
        workspace.configuration(&ActionId::TEST),
        serde_json::Value::Null
    );
    workspace
        .configure(ActionId::TEST, serde_json::json!({"fast": true}))
        .unwrap();
    assert_eq!(
        workspace.configuration(&ActionId::TEST),
        serde_json::json!({"fast": true})
    );
    assert_eq!(
        workspace.configuration(&ActionId::BUILD),
        serde_json::Value::Null
    );

    for (scope, node) in [
        (Scope::Unit("core".into()), "p1/unit:core"),
        (
            Scope::Target {
                unit: "core".into(),
                target: "bin:tool".into(),
            },
            "p1/target:core:bin:tool",
        ),
        (Scope::Project, "p1/project"),
    ] {
        workspace.set_scope(scope.clone()).unwrap();
        assert_eq!(workspace.scope(), scope);
        assert_eq!(tree(&platform).selected.as_deref(), Some(node));
    }
    assert!(
        workspace
            .set_scope(Scope::Unit("ghost".into()))
            .unwrap_err()
            .contains("no unit `ghost`")
    );
    let ghost = Scope::Target {
        unit: "core".into(),
        target: "bin:ghost".into(),
    };
    assert!(
        workspace
            .set_scope(ghost)
            .unwrap_err()
            .contains("no target")
    );
    assert_eq!(workspace.scope(), Scope::Project);
}

#[test]
fn test_results_list_each_test_and_reruns_keep_the_run_scope() {
    let directory = project("echo ok\n");
    fs::write(
        directory.path().join("test.sh"),
        "echo \"testing $1\"; echo PASS good; echo 'FAIL bad main.src:3'; echo failures:; \
         echo OUT bad; echo 'printed by bad'; echo 'PASS bad'; exit 1\n",
    )
    .unwrap();
    let mut platform = platform();
    open(&mut platform, directory.path());
    assert!(tests_tree(&platform).roots.is_empty());
    assert_eq!(
        tests_tree(&platform).empty_hint,
        "Test a project to see the result of each test here."
    );
    for command in [COMMAND_RERUN_TESTS, COMMAND_RERUN_FAILED] {
        let error = execute(&mut platform, command).unwrap_err();
        assert!(error.to_string().contains("no tests have run"), "{error}");
    }
    // Events on an empty view are ignored.
    platform
        .view_event(&view(VIEW_TESTS), ViewEvent::TreeSelect("run".into()))
        .unwrap();

    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::TreeSelect("p1/unit:core".into()),
        )
        .unwrap();
    execute(&mut platform, COMMAND_TEST).unwrap();
    assert_eq!(
        platform
            .shell()
            .active_view(ViewLocation::Bottom)
            .map(|view| view.as_str()),
        Some(VIEW_TESTS)
    );
    assert!(test_labels(&platform)[0].starts_with("Test core: running;"));
    finish(&mut platform);
    assert_eq!(
        test_labels(&platform),
        [
            "Test core: failed (exit code 1); 1 passed, 1 failed, 0 ignored",
            "/bin/sh test.sh unit-core",
            "tests: 1 passed, 1 failed, 0 ignored (output of bad has lines that look like harness output, kept as output)",
            "passed  good",
            "FAILED  bad  main.src:3:1",
            "at main.src:3:1",
            "printed by bad",
            "PASS bad",
        ]
    );

    // Collapsing hides the output; activating opens the failure's place.
    platform
        .view_event(&view(VIEW_TESTS), ViewEvent::TreeToggle("test:0:1".into()))
        .unwrap();
    assert_eq!(test_labels(&platform).len(), 5);
    assert_eq!(tests_tree(&platform).selected.as_deref(), Some("test:0:1"));
    platform
        .view_event(
            &view(VIEW_TESTS),
            ViewEvent::TreeActivate("test:0:1".into()),
        )
        .unwrap();
    assert_eq!(platform.shell().documents()[0].title, "main.src");
    let error = platform
        .view_event(
            &view(VIEW_TESTS),
            ViewEvent::TreeActivate("test:0:0".into()),
        )
        .unwrap_err();
    assert!(error.to_string().contains("no source location"), "{error}");
    platform
        .view_event(&view(VIEW_TESTS), ViewEvent::RowSelect(0))
        .unwrap();

    // The failed run may not have reached every suite, so names alone
    // cannot pick its failure; the whole run is repeated on its own scope
    // although the selection changed.
    let error = execute(&mut platform, COMMAND_RERUN_FAILED).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("the run did not finish every suite"),
        "{error}"
    );
    platform
        .view_event(&view(VIEW_TESTS), ViewEvent::TreeSelect("run".into()))
        .unwrap();
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::TreeSelect("p1/target:core:bin:tool".into()),
        )
        .unwrap();
    execute(&mut platform, COMMAND_RERUN_TESTS).unwrap();
    finish(&mut platform);
    assert_eq!(test_labels(&platform)[1], "/bin/sh test.sh unit-core");

    // Other actions keep the test results.
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    assert_eq!(test_labels(&platform)[1], "/bin/sh test.sh unit-core");

    // After a run that finished every suite, this provider still cannot
    // pick single tests.
    fs::write(directory.path().join("test.sh"), "echo PASS good\n").unwrap();
    execute(&mut platform, COMMAND_TEST).unwrap();
    finish(&mut platform);
    platform
        .view_event(&view(VIEW_TESTS), ViewEvent::TreeSelect("test:0:0".into()))
        .unwrap();
    let error = execute(&mut platform, COMMAND_RERUN_TESTS).unwrap_err();
    assert!(
        error.to_string().contains("Fake cannot run single tests"),
        "{error}"
    );
}

#[test]
fn a_tool_that_cannot_start_keeps_the_last_test_results() {
    let directory = project("echo ok\n");
    fs::write(
        directory.path().join("test.sh"),
        "echo PASS good; echo 'FAIL bad main.src:3'; exit 1\n",
    )
    .unwrap();
    let mut platform = platform();
    open(&mut platform, directory.path());
    execute(&mut platform, COMMAND_TEST).unwrap();
    finish(&mut platform);
    let (results, output) = (test_labels(&platform), lines(&platform));
    assert!(
        results[0].starts_with("Test demo: failed (exit code 1)"),
        "{results:?}"
    );

    let missing = serde_json::json!({"program": "/nonexistent/retrowork-tool"});
    let error = platform
        .execute(&command(COMMAND_TEST), Some(&missing))
        .unwrap_err();
    assert!(error.to_string().contains("retrowork-tool"), "{error}");
    assert!(!workspace(&platform).is_running());
    assert_eq!(test_labels(&platform), results);
    assert_eq!(lines(&platform), output);
    let error = execute(&mut platform, COMMAND_STOP).unwrap_err();
    assert!(error.to_string().contains("nothing is running"), "{error}");
}
