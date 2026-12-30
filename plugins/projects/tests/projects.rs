//! The Projects module through the platform's public API, with a provider
//! that runs shell scripts, so every path is exercised with real processes
//! but without a build tool.

use retrowork_host::{
    files::{Access, Files, Guarded},
    work::Works,
};
use std::{
    collections::VecDeque,
    ffi::OsStr,
    fs, io,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_host::task::{Captured, EXIT_GRACE, OutputLine, ProcessSpec};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandError, CommandId, Dependency, DesktopRequest,
    DocumentKind, FieldInput, FieldValue, FormModel, MenuContext, Module, ModuleManifest,
    NameRequest, PathRequest, Platform, RowKind, SourceModel, TRASH_TOOL, TableModel, TextLine,
    TextLog, TextModel, TextPoint, Tone, TreeModel, ViewContent, ViewEvent, ViewId, ViewLocation,
    ViewTarget,
    document_session::{self, PendingSave},
    here, nodes_to,
    review::{ReviewFile, Without},
};
use retrowork_projects::{
    ActionId, BuildConfiguration, COMMAND_BUILD, COMMAND_CLOSE, COMMAND_EDIT_CONFIGURATIONS,
    COMMAND_OPEN, COMMAND_OPEN_ITEM, COMMAND_RERUN_FAILED, COMMAND_RERUN_LAST, COMMAND_RERUN_TESTS,
    COMMAND_RUN, COMMAND_SAVE_TESTS, COMMAND_SELECT_BUILD, COMMAND_SELECT_RUN, COMMAND_SELECT_TEST,
    COMMAND_STOP, COMMAND_TEST, CompilerInputs, Diagnostic, DiagnosticDetails, Fix, FixPart,
    Interpretation, Language, Location, Project, ProjectProvider, ProjectRegistry,
    ProjectWorkspace, ProjectsModule, RelatedInformation, Request, Scope, SettingField,
    SettingKind, Severity, SourceRunnable, Target, TargetKind, TestEvent, TestOutcome, Tools, Unit,
    VIEW_CONFIGURATIONS, VIEW_OUTPUT, VIEW_PROBLEMS, VIEW_TESTS, VIEW_TREE, VerificationOutcome,
    share_language, share_provider,
};
use semver::Version;

/// A directory is a project when it has `fake.project`. Each line of that
/// file names a target as `<kind> <name>`. Actions run `<action>.sh` with the
/// scope as its argument. Output lines `E <file>:<line> <message>` and
/// `W …` are diagnostics; `RUNS <count>`, `PASS <test>`, `FAIL <test> <file>:<line>`,
/// `failures:` and `OUT <test>` are test events. It cannot select single tests, but those
/// of a module that `list.sh` prints as `<test>: test`, which are arguments after the scope. An
/// argument `program=<path>` replaces the shell that runs the scripts. Build
/// configurations hold a `speed`, one of those `/bin/echo` lists; `slow` is
/// given to the script as an argument after the scope.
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
    fn detect(&self, _: &Files, directory: &Path) -> bool {
        directory.join("fake.project").is_file()
    }
    fn discovery(&self, directory: &Path) -> ProcessSpec {
        ProcessSpec::new("/bin/sh", directory).args([
            "-c",
            "if [ -f discovery.sh ]; then sh discovery.sh; else cat fake.project; fi",
        ])
    }
    fn parse_discovery(
        &self,
        _: &Files,
        directory: &Path,
        output: &Captured,
    ) -> Result<Project, String> {
        let targets = output
            .stdout
            .lines()
            .map(|line| {
                let (kind, name) = line.split_once(' ').ok_or(format!("bad line `{line}`"))?;
                let kind = match kind {
                    "bin" => TargetKind::Binary,
                    "lib" => TargetKind::Library,
                    "test" => TargetKind::Test,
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
            workspace: None,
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
    fn default_build_configurations(&self, _: &Project) -> Vec<BuildConfiguration> {
        ["fast", "slow"]
            .map(|speed| BuildConfiguration {
                name: speed.to_uppercase(),
                environment: Default::default(),
                settings: serde_json::json!({ "speed": speed })
                    .as_object()
                    .unwrap()
                    .clone(),
            })
            .to_vec()
    }
    fn build_settings(&self, _: &Project, facts: &serde_json::Value) -> Vec<SettingField> {
        let field = |key: &str, kind| SettingField {
            key: key.into(),
            label: key.to_uppercase(),
            kind,
            hint: String::new(),
        };
        let speeds = serde_json::from_value(facts["speeds"].clone()).unwrap();
        vec![
            field("speed", SettingKind::OneOf(speeds)),
            field("tags", SettingKind::AnyOf(vec!["a".into(), "b".into()])),
            field("verbose", SettingKind::Flag),
            field("label", SettingKind::Text),
            field("flags", SettingKind::Words),
        ]
    }
    fn configuration_facts(
        &self,
        project: &Project,
        tools: &mut Tools<'_>,
    ) -> Result<serde_json::Value, String> {
        if project.root.join("fail-configuration-facts").exists() {
            return Err("could not read configuration facts".into());
        }
        let echo = ProcessSpec::new("/bin/echo", &project.root).args(["fast slow"]);
        let speeds = tools.query(&echo)?;
        let speeds: Vec<&str> = speeds.stdout.split_whitespace().collect();
        Ok(serde_json::json!({ "speeds": speeds }))
    }
    fn check_build_configuration(
        &self,
        _: &Project,
        facts: &serde_json::Value,
        configuration: &BuildConfiguration,
    ) -> Result<(), String> {
        let speed = &configuration.settings["speed"];
        let known = facts["speeds"].as_array().unwrap();
        if !known.contains(speed) {
            return Err(format!("unknown speed {speed}"));
        }
        Ok(())
    }
    fn plan(&self, project: &Project, request: &Request<'_>) -> Result<ProcessSpec, String> {
        let Request {
            action,
            scope,
            arguments,
            build,
            working_directory,
            facts,
            ..
        } = *request;
        // Projects hands back the facts read when the project opened.
        if facts["speeds"].as_array().is_none() {
            return Err("the facts of the project are missing".into());
        }
        let scope = match scope {
            Scope::Project => "project".to_owned(),
            Scope::Unit(_) | Scope::Units(_) => format!("unit-{}", scope.units().join("-")),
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
        let mut script = format!("{}.sh", action.as_str());
        if working_directory.is_some() {
            script = project.root.join(script).display().to_string();
        }
        let program = (arguments.iter())
            .find_map(|argument| argument.strip_prefix("program="))
            .unwrap_or("/bin/sh");
        let slow = build.is_some_and(|build| build.settings["speed"] == "slow");
        let directory = working_directory.unwrap_or(&project.root);
        Ok(ProcessSpec::new(program, directory)
            .args([script, scope])
            .args(slow.then_some("slow"))
            .args(
                arguments
                    .iter()
                    .filter(|argument| !argument.starts_with("program=")),
            ))
    }
    fn plan_test_module(&self, spec: &ProcessSpec) -> Result<ProcessSpec, String> {
        let mut listing = spec.clone();
        listing.args = vec!["list.sh".into()];
        Ok(listing)
    }
    fn listed_test<'a>(&self, line: &'a OutputLine) -> Option<&'a str> {
        line.text.strip_suffix(": test")
    }
    fn is_test_in_module(&self, module: &str, test: &str) -> bool {
        test.strip_prefix(module)
            .is_some_and(|rest| rest.starts_with("::"))
    }
    fn plan_exact_test_batches(
        &self,
        spec: &ProcessSpec,
        tests: &[String],
    ) -> Result<VecDeque<Vec<String>>, String> {
        let batches = tests.chunks(5_000);
        let chosen = |names: &[String]| [&spec.args[..], names].concat();
        Ok(batches.map(chosen).collect())
    }
    fn interpret(&self, _: &Files, project: &Project, line: &OutputLine) -> Vec<Interpretation> {
        assert_ne!(line.text, "NONSENSE", "nobody can read this");
        let mut items = vec![Interpretation::Line(TextLine::output(line, Tone::Normal))];
        let test = match line.text.split_once(' ') {
            Some(("RUNS", count)) => Some(TestEvent::Planned(count.parse().unwrap())),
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
            let line = number.parse().unwrap_or(1);
            // `E main.src:3 put 3rd for third` suggests that change of the line.
            let words = message.strip_prefix("put ");
            let fix = words
                .and_then(|words| words.split_once(" for "))
                .map(|(new, old)| Fix {
                    title: format!("put `{new}`"),
                    parts: vec![FixPart {
                        start: TextPoint::new(line, 1),
                        end: TextPoint::new(line, 1 + old.len()),
                        lines: vec![old.into()],
                        text: new.into(),
                    }],
                });
            items.push(Interpretation::Diagnostic(Diagnostic {
                severity,
                message: message.to_owned(),
                location: Some(Location {
                    file: project.root.join(file),
                    line,
                    column: 1,
                }),
                end: None,
                details: Arc::new(DiagnosticDetails {
                    fixes: fix.into_iter().collect(),
                    ..DiagnosticDetails::default()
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
    fn works(&self, works: &mut Works) {
        share_provider(works, Arc::new(FakeProvider));
        // Comments begin with `#`.
        let language = Language {
            tested_code: |text| {
                let code = text.lines().filter(|line| !line.starts_with('#'));
                code.collect::<Vec<_>>().join("\n")
            },
            test_files: |_, main| [main.with_file_name("checks.src")].into(),
            rule: |old, new| {
                let mut lines = old.lines().zip(new.lines()).filter(|(old, new)| old != new);
                let (old, new) = lines.next()?;
                lines.next().is_none().then(|| format!("{old} -> {new}"))
            },
            test_place: |_, _, _, _| None,
            module_parts: |_, _, _| Vec::new(),
        };
        share_language(works, "src", language);
    }
    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.require_service::<ProjectRegistry>()?
            .register(cx, Arc::new(FakeProvider))?;
        let workspace: Rc<ProjectWorkspace> = cx.require_service()?;
        cx.command(command("language-server.replace"), "Replace", |cx| {
            let rule = cx.string_arg("rule")?;
            cx.shell.set_status(format!("asked for {rule}"));
            Ok(())
        })?;
        cx.command(command("test.test-module"), "Test a module", {
            let workspace = workspace.clone();
            move |cx| {
                let root = PathBuf::from(cx.string_arg("directory")?);
                let scope = Scope::Target {
                    unit: "core".into(),
                    target: "bin:tool".into(),
                };
                let module = SourceRunnable::TestModule("tests".into());
                workspace.launch_source(&root, &ActionId::TEST, scope, module, Vec::new(), cx)
            }
        })?;
        cx.command(command("test.import-created"), "Import generated files", {
            let workspace = workspace.clone();
            move |cx| {
                let directory = PathBuf::from(cx.string_arg("directory")?);
                workspace.import_created(directory, cx);
                Ok(())
            }
        })?;
        cx.command(
            command("test.reload-created"),
            "Reload generated files",
            move |cx| {
                let directory = PathBuf::from(cx.string_arg("directory")?);
                let root = directory.parent().unwrap();
                workspace.refresh_after_creation(root, directory.clone(), cx);
                Ok(())
            },
        )
    }
}

fn platform() -> Platform {
    built(Platform::builder())
}

/// A platform whose user wants to be asked before a launch saves files.
fn asking_platform() -> Platform {
    built(Platform::builder().user_settings(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/settings/ask-before-saving.toml"
    )))
}

fn built(builder: retrowork_platform::PlatformBuilder) -> Platform {
    let platform = builder
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::default())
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
        .create(here().files(), directory.path())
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

/// Runs inbox completions until `condition` holds. Some tools leave the
/// processors to other programs, so they can need long on a busy machine.
fn settle(platform: &mut Platform, what: &str, condition: impl Fn(&Platform) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !condition(platform) {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        platform.wait(Duration::from_millis(50));
        platform.pump();
    }
}

fn workspace(platform: &Platform) -> Rc<ProjectWorkspace> {
    platform.services().get::<ProjectWorkspace>().unwrap()
}

/// Opens a folder from the field of the Projects view.
fn open(platform: &mut Platform, directory: &Path) {
    platform.shell_mut().show_view(ViewId::literal(VIEW_TREE));
    platform.flush_requests().unwrap();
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
    texts(output(platform).lines.iter())
}

fn texts<'a>(lines: impl Iterator<Item = &'a TextLine>) -> Vec<String> {
    lines.map(|line| line.text.clone()).collect()
}

/// Where the source document was last asked to move its cursor.
fn revealed(source: &SourceModel) -> Option<TextPoint> {
    source.reveal.map(|reveal| reveal.point)
}

fn problems(platform: &Platform) -> TableModel {
    match platform.view_content(&ViewId::literal(VIEW_PROBLEMS)) {
        Some(ViewContent::TableText(table, _)) => table,
        other => panic!("not a table: {other:?}"),
    }
}

/// The active document once its text is loaded.
fn loaded_source(platform: &mut Platform) -> document_session::DocumentSession {
    let session = |platform: &Platform| {
        (platform.shell().active_document()).and_then(|document| document.provider.session())
    };
    settle(platform, "the source loads", |platform| {
        session(platform).is_some()
    });
    session(platform).unwrap()
}

/// Lets a script go on when there is a file `release`.
const UNTIL_RELEASED: &str = "until [ -e release ]; do sleep 0.01; done";

/// Waits until the task that was asked for has started and ended.
fn finish(platform: &mut Platform) {
    settle(platform, "the task finishes", |platform| {
        let workspace = workspace(platform);
        !workspace.is_preparing() && !workspace.is_running()
    });
}

/// Waits until the tool that was asked for runs. It must not end soon.
fn started(platform: &mut Platform) {
    settle(platform, "the tool runs", |platform| {
        let mut events = platform.shell().trace().since(0).into_iter();
        let last = events.rfind(|event| event.kind.starts_with("task."));
        last.is_some_and(|event| event.kind == "task.started")
    });
}

fn execute(platform: &mut Platform, id: &str) -> Result<(), CommandError> {
    platform.execute(&command(id), None)
}

fn refusal(platform: &mut Platform, id: &str) -> String {
    refusal_of(platform, id, None)
}

/// Why a launch is refused, at once or after it was prepared.
fn refusal_of(platform: &mut Platform, id: &str, args: Option<&serde_json::Value>) -> String {
    let mark = platform.shell().trace().last_seq();
    if let Err(error) = platform.execute(&command(id), args) {
        return error.to_string();
    }
    let blocked = |platform: &Platform| {
        let mut events = platform.shell().trace().since(mark).into_iter();
        events.find(|event| event.kind == "launch.blocked")
    };
    settle(platform, "the launch is refused", |platform| {
        blocked(platform).is_some()
    });
    blocked(platform).unwrap().detail
}

/// Closes the window, which finishes first what it has to write.
fn close(platform: Platform) {
    let shutdown = platform.begin_shutdown().unwrap();
    shutdown.shutdown(Duration::from_secs(20)).unwrap();
}

#[test]
fn opening_a_directory_shows_its_units_and_targets() {
    let directory = project("echo ok\n");
    let mut platform = platform();
    assert_eq!(
        tree(&platform).empty_hint,
        "Use File > Open Folder to start."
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
    let name = directory.path().file_name().unwrap().display();
    assert_eq!(tree(&platform).empty_hint, format!("Opening {name}…"));
    settle(&mut platform, "the project is open", |platform| {
        workspace(platform).project().is_some() && !workspace(platform).is_discovering()
    });

    let tree = tree(&platform);
    let shown: Vec<(usize, String, String)> = tree
        .visible()
        .into_iter()
        .map(|(depth, node)| (depth, node.id.clone(), node.display_label()))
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

    let broken = tempfile::tempdir().unwrap();
    retrowork_projects::config::ProjectConfig::new("broken".into(), "fake".into(), vec![])
        .create(here().files(), broken.path())
        .unwrap();
    fs::write(broken.path().join("fake.project"), "jar thing\n").unwrap();
    submit(&mut platform, &broken.path().display().to_string()).unwrap();
    settle(&mut platform, "discovery fails", |platform| {
        tree(platform).empty_hint.starts_with("Cannot open")
    });
    let hint = tree(&platform).empty_hint;
    assert!(hint.contains(&format!(
        "{}:\nunknown kind `jar`\n",
        broken.path().display()
    )));
    assert!(hint.contains("Retry Discovery") && hint.contains("File > Open Folder"));
    assert!(workspace(&platform).project().is_none());
    assert_eq!(
        execute(&mut platform, COMMAND_BUILD),
        Err(CommandError::Failed(
            "no project is open; use File > Open Folder".into()
        ))
    );
}

#[test]
fn created_files_remain_when_opening_fails_and_open_folder_can_retry() {
    let mut platform = platform();
    let directory = tempfile::tempdir().unwrap();
    let manifest = directory.path().join("fake.project");
    fs::write(&manifest, "broken").unwrap();
    let args = serde_json::json!({"directory": directory.path()});
    platform
        .execute(&command("test.import-created"), Some(&args))
        .unwrap();
    settle(
        &mut platform,
        "creation is distinguished from the failure to open",
        |p| {
            p.shell().status().starts_with("Created ")
                && p.shell().status().contains("File > Open Folder")
        },
    );
    assert_eq!(fs::read_to_string(&manifest).unwrap(), "broken");
    fs::write(&manifest, "bin tool\n").unwrap();
    platform
        .execute(&command(COMMAND_OPEN), Some(&args))
        .unwrap();
    settle(&mut platform, "Open Folder opens the project", |p| {
        workspace(p).project().is_some()
    });
}

#[test]
fn created_files_remain_when_workspace_reload_fails_and_regular_reload_can_retry() {
    let mut platform = platform();
    let directory = project("echo built");
    open(&mut platform, directory.path());
    let child = directory.path().join("generated");
    fs::create_dir(&child).unwrap();
    let manifest = directory.path().join("fake.project");
    fs::write(&manifest, "broken").unwrap();
    let args = serde_json::json!({"directory": child});
    platform
        .execute(&command("test.reload-created"), Some(&args))
        .unwrap();
    settle(
        &mut platform,
        "creation is distinguished from reload failure",
        |p| {
            p.shell().status().starts_with("Created ")
                && p.shell().status().contains("Project > Reload Project")
        },
    );
    assert!(child.is_dir());
    assert!(workspace(&platform).project().is_some());
    fs::write(&manifest, "bin tool\nlib core\n").unwrap();
    execute(&mut platform, retrowork_projects::COMMAND_RELOAD).unwrap();
    settle(&mut platform, "standard reload succeeds", |p| {
        p.shell().status() == "Reloaded demo"
    });
}

#[test]
fn closing_workspace_during_reload_reports_each_created_package() {
    let mut platform = platform();
    let directory = project("echo built");
    let root = directory.path();
    open(&mut platform, root);
    let script = root.join("discovery.sh");
    let started = root.join("discovery.ready");
    fs::write(
        &script,
        "echo ready > discovery.ready; sleep 60; cat fake.project",
    )
    .unwrap();
    let children = [root.join("generated-one"), root.join("generated-two")];
    for child in &children {
        fs::create_dir(child).unwrap();
        let args = serde_json::json!({"directory": child});
        platform
            .execute(&command("test.reload-created"), Some(&args))
            .unwrap();
    }
    settle(&mut platform, "reload has started", |_| started.is_file());
    execute(&mut platform, COMMAND_CLOSE).unwrap();
    assert!(workspace(&platform).project().is_none());

    let check_output = |platform: &Platform| {
        let lines = platform.shell().output().lines();
        for child in &children {
            assert!(child.is_dir());
            let prefix = format!("Created {}, but reload did not finish:", child.display());
            assert_eq!(
                lines
                    .iter()
                    .filter(|line| {
                        line.text.starts_with(&prefix)
                            && line.text.contains("the workspace was closed")
                            && line.text.contains(
                                "Open the workspace if needed and use Project > Reload Project.",
                            )
                    })
                    .count(),
                1,
                "one recovery message was expected for {}",
                child.display()
            );
        }
    };
    check_output(&platform);
    fs::remove_file(script).unwrap();
    open(&mut platform, root);
    execute(&mut platform, retrowork_projects::COMMAND_RELOAD).unwrap();
    settle(&mut platform, "standard reload succeeds", |p| {
        p.shell().status() == "Reloaded demo"
    });
    check_output(&platform);
}

#[test]
fn open_folder_command_brings_files_forward_and_asks_for_a_folder() {
    let mut platform = platform();
    execute(&mut platform, COMMAND_OPEN).unwrap();
    assert_eq!(
        platform
            .shell()
            .active_view(ViewLocation::Left)
            .map(|view| view.as_str()),
        Some(retrowork_projects::VIEW_FILES)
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
    let directory = project(&format!(
        "echo \"building $1\"; echo progress >&2; {UNTIL_RELEASED}"
    ));
    let mut platform = platform();
    open(&mut platform, directory.path());
    execute(&mut platform, COMMAND_BUILD).unwrap();
    started(&mut platform);
    assert_eq!(header(&platform), "Build demo: running");
    assert_eq!(
        platform
            .shell()
            .active_view(ViewLocation::Bottom)
            .map(|view| view.as_str()),
        Some(VIEW_OUTPUT)
    );
    fs::write(directory.path().join("release"), "").unwrap();
    finish(&mut platform);
    // Lines of the two streams come through separate pipes, so only the
    // order within each stream is defined.
    let mut lines = lines(&platform);
    assert_eq!(lines.remove(0), "Configuration: FAST");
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
    // The errors come to the front in place of the output.
    assert_eq!(
        platform.shell().active_view(ViewLocation::Bottom),
        Some(&ViewId::literal(VIEW_PROBLEMS))
    );
    let table = problems(&platform);
    let rows: Vec<Vec<String>> = table.rows.iter().map(|row| row.cells.clone()).collect();
    assert_eq!(
        rows,
        [
            ["cannot compile", "main.src:3:1", "Fake"],
            ["unused", "main.src:1:1", "Fake"],
        ]
    );
    let kinds: Vec<_> = table.rows.iter().filter_map(|row| row.kind).collect();
    assert_eq!(
        kinds,
        [Severity::Error, Severity::Warning].map(RowKind::Problem)
    );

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
        platform.flush_requests().unwrap();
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
        details: Default::default(),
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
            ["cannot compile", "main.src:3:1", "Fake"].map(String::from),
            ["odd tool", "tool.src:1:6", "checker"].map(String::from),
            [
                "consider this".to_owned(),
                format!("{}:2:2", outside.display()),
                "checker".to_owned()
            ],
        ]
    );
    assert_eq!(table.rows[2].kind, Some(RowKind::Problem(Severity::Note)));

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

/// Everything about the chosen problem: its report and the text below it.
fn problem_text(platform: &Platform) -> (String, String) {
    match platform.view_content(&ViewId::literal(VIEW_PROBLEMS)) {
        Some(ViewContent::TableText(_, text)) => {
            (texts(text.report.iter()).join("\n"), text.text.to_string())
        }
        other => panic!("not a table with text: {other:?}"),
    }
}

#[test]
fn the_chosen_problem_stays_in_full_view_through_refreshes() {
    let first = project("echo 'E main.src:3 cannot compile'; exit 2\n");
    let second = project("echo ok\n");
    let mut platform = platform();
    open(&mut platform, second.path());
    open(&mut platform, first.path());
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    // Each project has a main.src, and a checker reports the same error in both.
    let sessions = [first.path(), second.path()].map(|root| {
        retrowork_editor::open_source(
            platform.shell_mut(),
            &root.join("main.src"),
            TextPoint::default(),
        );
        platform.flush_requests().unwrap();
        loaded_source(&mut platform)
    });
    let opened = platform.shell().active_document().unwrap().id;
    let diagnostic = |line, severity, message: &str| document_session::Diagnostic {
        start: TextPoint::new(line, 2),
        end: TextPoint::new(line, 4),
        severity,
        message: message.into(),
        source: "checker".into(),
        details: Arc::new(DiagnosticDetails {
            code: Some("E1".into()),
            link: Some("https://example.invalid/E1".into()),
            explanation: Some("E1 means it does not compile.".into()),
            rendered: TextLine::styled(&format!("{message}\n  | third")),
            related: vec![RelatedInformation {
                kind: "note".into(),
                message: "declared here".into(),
                place: Some((second.path().join("main.src").into(), TextPoint::new(1, 1))),
            }],
            fixes: Vec::new(),
        }),
    };
    let error = || diagnostic(3, Severity::Error, "cannot compile");
    let note = || diagnostic(1, Severity::Note, "consider this");
    sessions[0].set_diagnostics(vec![error()]);
    sessions[1].set_diagnostics(vec![note(), error()]);
    let rows = |platform: &Platform| {
        (problems(platform).rows.iter())
            .map(|row| row.cells[..2].join(" "))
            .collect::<Vec<_>>()
    };
    let elsewhere = second.path().join("main.src").display().to_string();
    // Errors come first, also before a note reported above them. What both the
    // build and the checker say about a line is listed once.
    assert_eq!(
        rows(&platform),
        [
            "cannot compile main.src:3:1".to_owned(),
            format!("cannot compile {elsewhere}:3:2"),
            format!("consider this {elsewhere}:1:2"),
        ]
    );
    // Before any choice, the first one is shown the way a compiler prints it.
    let plain = (
        "error: cannot compile\n  --> main.src:3:1".to_owned(),
        String::new(),
    );
    assert_eq!(problems(&platform).selected, Some(0));
    assert_eq!(problem_text(&platform), plain);

    // Choosing a row shows everything its tool reported.
    let choose = |platform: &mut Platform, event| {
        platform.view_event(&view(VIEW_PROBLEMS), event).unwrap();
    };
    choose(&mut platform, ViewEvent::RowSelect(1));
    assert_eq!(platform.shell().active_document().unwrap().id, opened);
    let expected = (
        "cannot compile\n  | third".to_owned(),
        "- [main\\.src\\:1\\:1](place:0) declared here\n\
         \n[About E1](https://example.invalid/E1)\n\
         \n**About E1**\n\nE1 means it does not compile.\n"
            .to_owned(),
    );
    assert_eq!(problems(&platform).selected, Some(1));
    assert_eq!(problem_text(&platform), expected);

    // Its links lead to the places and pages it names. The note on the line of
    // such a place is not chosen instead.
    choose(&mut platform, ViewEvent::OpenLink("place:0".into()));
    let active = platform.shell().active_document().unwrap();
    assert_eq!(active.id, opened);
    let source = match platform.document_content(active.id) {
        Some(ViewContent::Source(source)) => source,
        other => panic!("not source: {other:?}"),
    };
    assert_eq!(revealed(&source), Some(TextPoint::new(1, 1)));
    assert_eq!(problem_text(&platform), expected);
    let page = "https://example.invalid/E1";
    choose(&mut platform, ViewEvent::OpenLink(page.into()));
    assert_eq!(
        platform.shell_mut().take_desktop_request(),
        Some(DesktopRequest::Browse(page.into()))
    );

    // A new row above it moves the choice with the problem, not the index.
    sessions[0].set_diagnostics(vec![note(), diagnostic(2, Severity::Error, "new"), error()]);
    platform.flush_requests().unwrap();
    assert_eq!(problems(&platform).selected, Some(2));
    assert_eq!(problem_text(&platform), expected);

    // Once it is gone, the problem that took its row is the next to work on.
    sessions[1].set_diagnostics(vec![note(), diagnostic(3, Severity::Error, "other")]);
    platform.flush_requests().unwrap();
    assert_eq!(problems(&platform).selected, Some(2));
    assert_eq!(problem_text(&platform).0, "other\n  | third");
    // When it comes back it is chosen again, without opening anything.
    let before = platform.shell().active_document().unwrap().id;
    sessions[1].set_diagnostics(vec![
        note(),
        diagnostic(1, Severity::Error, "other"),
        error(),
    ]);
    platform.flush_requests().unwrap();
    assert_eq!(problems(&platform).selected, Some(3));
    assert_eq!(problem_text(&platform), expected);
    assert_eq!(platform.shell().active_document().unwrap().id, before);

    // Choosing another row replaces it.
    choose(&mut platform, ViewEvent::RowSelect(0));
    assert_eq!(problems(&platform).selected, Some(0));
    assert_eq!(problem_text(&platform), plain);

    // Reports with the same message and place but their own details each
    // show what they reported.
    let coded = |code: &str| {
        let mut diagnostic = error();
        Arc::make_mut(&mut diagnostic.details).code = Some(code.into());
        diagnostic
    };
    sessions[1].set_diagnostics(vec![coded("E2"), coded("E3")]);
    for (row, code) in [(3, "About E3"), (2, "About E2")] {
        choose(&mut platform, ViewEvent::RowSelect(row));
        assert_eq!(problems(&platform).selected, Some(row));
        assert!(problem_text(&platform).1.contains(code));
    }

    // The other project has a choice of its own, which is none so far.
    platform
        .view_event(&view(VIEW_TREE), ViewEvent::TreeSelect("p1/project".into()))
        .unwrap();
    assert_eq!(problems(&platform).selected, Some(0));
}

#[test]
fn problems_are_gone_through_from_the_editor() {
    let directory = project(
        "echo 'E main.src:3 cannot compile'; echo 'W main.src:4 unused'; echo 'E tool.src:1 cannot link'; exit 2\n",
    );
    let mut platform = platform();
    open(&mut platform, directory.path());
    let next = command("projects.next-problem");
    assert_eq!(
        platform.command_disabled_reason(&next, None).as_deref(),
        Some("There are no problems")
    );
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);

    let go = |platform: &mut Platform, direction: &str| {
        execute(platform, &format!("projects.{direction}-problem")).unwrap();
        let session = loaded_source(platform);
        let title = platform.shell().active_document().unwrap().title.clone();
        (title, session.cursor())
    };
    let place = |title: &str, line| (title.to_owned(), TextPoint::new(line, 1));
    // From the first error on, round the end of the list.
    for expected in [
        place("main.src", 3),
        place("tool.src", 1),
        place("main.src", 4),
        place("main.src", 3),
    ] {
        assert_eq!(go(&mut platform, "next"), expected);
        // Files that are only looked at take turns in one tab.
        assert_eq!(platform.shell().documents().len(), 1);
    }
    assert_eq!(go(&mut platform, "previous"), place("main.src", 4));

    // What another tool says about the same line is not one more problem.
    let session = loaded_source(&mut platform);
    session.set_diagnostics(vec![document_session::Diagnostic {
        start: TextPoint::new(3, 2),
        end: TextPoint::new(3, 6),
        severity: Severity::Error,
        message: "does not compile".into(),
        source: "checker".into(),
        details: Default::default(),
    }]);
    assert_eq!(problems(&platform).rows.len(), 3);

    // A caret that is moved to a problem is where to go on from, but typing
    // keeps the one that is being read about.
    session.set_cursor(TextPoint::new(3, 4));
    platform.caret_rested();
    assert_eq!(problems(&platform).selected, Some(0));
    session.edit("first\nsecond\nthird\nfour\n".into());
    session.set_cursor(TextPoint::new(4, 5));
    platform.caret_rested();
    assert_eq!(problems(&platform).selected, Some(0));
    assert_eq!(go(&mut platform, "next"), place("tool.src", 1));

    // The status bar names the problem at the caret and leads to its text,
    // which can be copied.
    let named = (platform.contributions().status_entries(platform.shell()))
        .find(|(id, ..)| *id == Some("status.problem"))
        .map(|(_, label, _)| label.text);
    assert_eq!(named.as_deref(), Some("cannot link"));
    platform.shell_mut().show_view(ViewId::literal(VIEW_OUTPUT));
    platform.flush_requests().unwrap();
    execute(&mut platform, "projects.show-problem").unwrap();
    assert_eq!(
        platform.shell().active_view(ViewLocation::Bottom),
        Some(&ViewId::literal(VIEW_PROBLEMS))
    );
    execute(&mut platform, "projects.copy-problem").unwrap();
    assert_eq!(
        platform.shell_mut().take_desktop_request(),
        Some(DesktopRequest::Copy(
            "error: cannot link\n  --> tool.src:1:1".into()
        ))
    );
}

#[test]
fn problems_of_a_build_are_marked_in_the_text_and_move_with_it() {
    let directory = project("echo 'E main.src:3 cannot compile'; exit 2\n");
    let mut platform = platform();
    open(&mut platform, directory.path());
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    let next = |platform: &mut Platform| {
        execute(platform, "projects.next-problem").unwrap();
        loaded_source(platform)
    };
    // The lines of the marks in the text, and the place in the list.
    let places = |platform: &Platform, session: &document_session::DocumentSession| {
        let marks = session.diagnostics();
        let lines: Vec<_> = marks.iter().map(|mark| mark.start.line).collect();
        (lines, problems(platform).rows[0].cells[1].clone())
    };

    // The file is opened after the build. A new line moves the problem.
    let session = next(&mut platform);
    assert_eq!(
        places(&platform, &session),
        (vec![3], "main.src:3:1".into())
    );
    session.edit("new\nfirst\nsecond\nthird\nfourth\n".into());
    platform.flush_requests().unwrap();
    assert_eq!(
        places(&platform, &session),
        (vec![4], "main.src:4:1".into())
    );

    // The saved file has it there, also after the editor is closed.
    execute(&mut platform, "projects.save").unwrap();
    settle(&mut platform, "the file is saved", |_| {
        let status = session.status();
        !status.dirty && !status.saving
    });
    platform.close_document(platform.shell().active_document().unwrap().id);
    assert_eq!(problems(&platform).rows[0].cells[1], "main.src:4:1");
    let session = next(&mut platform);
    assert_eq!(session.cursor(), TextPoint::new(4, 1));
    assert_eq!(
        places(&platform, &session),
        (vec![4], "main.src:4:1".into())
    );

    // An edit of its own text may have fixed it, which only the next build or
    // check can tell. Until then the row is muted.
    assert_eq!(problems(&platform).rows[0].tone, Tone::Normal);
    session.edit("new\nfirst\nsecond\n3rd\nfourth\n".into());
    platform.flush_requests().unwrap();
    assert_eq!(places(&platform, &session), (vec![], "main.src:4:1".into()));
    assert_eq!(problems(&platform).rows[0].tone, Tone::Muted);
    let workspace = workspace(&platform);
    let token = workspace
        .begin_save_check(directory.path(), "cargo check", None)
        .unwrap();
    let inputs = CompilerInputs::default();
    assert!(workspace.finish_verification(token, VerificationOutcome::Passed, [], inputs));
    assert!(problems(&platform).rows.is_empty());
    let result = header(&platform);
    assert!(result.contains("1 error"), "{result}");
}

#[test]
fn a_suggested_change_is_made_once_its_file_is_shown() {
    let directory = project("echo 'E main.src:3 put 3rd for third'; exit 2\n");
    let mut platform = platform();
    open(&mut platform, directory.path());
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    assert_eq!(
        problem_text(&platform).1,
        "- [Apply](fix:0) put \\`3rd\\`\n"
    );
    let apply = ViewEvent::OpenLink("fix:0".into());
    (platform.view_event(&view(VIEW_PROBLEMS), apply)).unwrap();

    // The editor could not undo a change of a text that it did not show yet.
    let session = loaded_source(&mut platform);
    platform.flush_requests().unwrap();
    assert_eq!(session.text(), "first\nsecond\nthird\nfourth\n");
    let document = platform.shell().active_document().unwrap().id;
    (platform.shell_mut()).set_cursor(document, TextPoint::new(3, 1));
    platform.caret_rested();
    assert_eq!(session.text(), "first\nsecond\n3rd\nfourth\n");
    assert_eq!(platform.shell().status(), "Applied: put `3rd`");

    // It was the only one, and the text it is for is gone.
    let about = problem_text(&platform).1;
    assert!(about.starts_with("_This code was edited"), "{about}");
    assert!(!about.contains("fix:"), "{about}");
    assert!(session.diagnostics().is_empty());
}

#[test]
fn problems_show_the_result_of_the_check_that_was_asked_for() {
    let directory = project("echo ok\n");
    let mut platform = platform();
    open(&mut platform, directory.path());
    // A failed check whose result the Cargo indicator shows in Problems.
    let error = Diagnostic {
        severity: Severity::Error,
        message: "cannot compile".into(),
        location: Some(Location {
            file: directory.path().join("main.src"),
            line: 3,
            column: 1,
        }),
        end: None,
        details: Default::default(),
    };
    let token = (workspace(&platform))
        .begin_save_check(directory.path(), "cargo check", None)
        .unwrap();
    assert!(workspace(&platform).finish_verification(
        token,
        VerificationOutcome::SourceErrors,
        [&error],
        CompilerInputs::default()
    ));
    execute(&mut platform, "projects.show-cargo-status").unwrap();
    assert_eq!(problems(&platform).rows.len(), 1);
    assert_eq!(
        problem_text(&platform).0,
        "error: cannot compile\n  --> main.src:3:1"
    );

    // After a successful build, ordinary Problems does not list the error.
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    platform
        .shell_mut()
        .show_view(ViewId::literal(VIEW_PROBLEMS));
    platform.flush_requests().unwrap();
    assert!(problems(&platform).rows.is_empty());
    assert_eq!(problem_text(&platform), Default::default());
}

#[test]
fn the_selected_tree_node_decides_the_scope() {
    let directory = project("echo \"building $1\"\n");
    let mut platform = platform();
    open(&mut platform, directory.path());
    let tree_event = |platform: &mut Platform, event| platform.view_event(&view(VIEW_TREE), event);
    let execute_tree_action = |platform: &mut Platform, action: &str| {
        let context = MenuContext::TreeNode(ViewId::literal(VIEW_TREE));
        let item = platform
            .contributions()
            .context_menu_items(&context)
            .into_iter()
            .find(|item| item.id == action)
            .unwrap();
        let (command, args) = (item.command.clone(), item.args.clone());
        platform.execute(&command, args.as_ref()).unwrap();
    };

    tree_event(
        &mut platform,
        ViewEvent::TreeSelect("p1/target:core:bin:tool".into()),
    )
    .unwrap();
    execute_tree_action(&mut platform, "test");
    finish(&mut platform);
    assert_eq!(lines(&platform)[2], "testing target-tool");
    assert!(header(&platform).starts_with("Test bin tool: succeeded"));

    // Clicking a folder toggles it and also selects it.
    tree_event(&mut platform, ViewEvent::TreeToggle("p1/unit:core".into())).unwrap();
    assert!(
        !tree(&platform)
            .visible()
            .iter()
            .any(|(_, node)| node.id == "p1/target:core:bin:tool")
    );
    execute_tree_action(&mut platform, "build");
    finish(&mut platform);
    assert_eq!(lines(&platform)[2], "building unit-core");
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
    assert_eq!(lines.len(), TextLog::MAX_LINES);
    assert_eq!(lines.last().unwrap(), "line-24999");
    assert_eq!(lines[0], "line-15000");
    let header = header(&platform);
    assert!(
        header.ends_with(" (15002 earlier lines not kept)"),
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
        [
            "Configuration: FAST",
            "> /bin/sh test.sh project",
            "testing project"
        ]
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
fn open_folder_configures_a_fresh_folder_once_and_focuses_it_when_repeated() {
    use retrowork_projects::config::{CONFIG_PATH, ProjectConfig};
    let directory = project("echo opened");
    let config = directory.path().join(CONFIG_PATH);
    let manifest = directory.path().join("fake.project");
    let built = fs::read(&manifest).unwrap();
    fs::remove_file(&config).unwrap();
    let mut platform = platform();
    open(&mut platform, directory.path());
    assert_eq!(
        ProjectConfig::load(here().files(), directory.path())
            .unwrap()
            .provider,
        "fake"
    );
    let shared = "# Kept by the team.\nversion = 1\nname = \"Team\"\nprovider = \"fake\"\n";
    let other = project("echo other");
    open(&mut platform, other.path());
    // The files of all open projects are followed.
    edit_shared(&mut platform, directory.path(), shared);
    let trace = platform.shell().trace().since(0).len();
    open(&mut platform, directory.path());
    assert_eq!(platform.shell().status(), "Project is already open");
    let active = workspace(&platform).project().unwrap();
    assert_eq!(active.root, canonical(&directory));
    assert_eq!(active.name, "Team");
    assert_eq!(tree(&platform).roots.len(), 2);
    assert!(
        !platform.shell().trace().since(0)[trace..]
            .iter()
            .any(|event| event.kind == "project.opened")
    );
    assert_eq!(fs::read_to_string(&config).unwrap(), shared);
    assert_eq!(fs::read(manifest).unwrap(), built);
}

/// Metadata that cannot be used must never be replaced by a fresh project.
#[test]
fn open_folder_explains_unusable_metadata_and_leaves_it_alone() {
    use retrowork_projects::config::CONFIG_PATH;
    let fixture = project("echo ok");
    let root = canonical(&fixture);
    let config = root.join(CONFIG_PATH);
    let mut platform = platform();
    let mut refused = |expected: &str| {
        platform
            .execute(
                &command(COMMAND_OPEN),
                Some(&serde_json::json!({"directory": root})),
            )
            .unwrap();
        settle(&mut platform, "the open fails", |p| {
            !workspace(p).is_discovering()
        });
        assert!(workspace(&platform).project().is_none());
        let message = tree(&platform).empty_hint;
        for part in [
            &format!("Cannot open {}:\n", root.display()),
            expected,
            CONFIG_PATH,
            "Retry Discovery",
            "File > Open Folder",
        ] {
            assert!(message.contains(part), "{part:?} in {message}");
        }
    };
    for (content, expected) in [
        (&b"version = "[..], "invalid project configuration"),
        (
            b"version = 9\nname = \"a\"\nprovider = \"fake\"",
            "unsupported project configuration version 9",
        ),
        (
            b"version = 1\nname = \"a\"\nprovider = \"gone\"",
            "`gone`, which is not installed",
        ),
        (b"\xff", "cannot read"),
    ] {
        fs::write(&config, content).unwrap();
        refused(expected);
        assert_eq!(fs::read(&config).unwrap(), content);
    }
    fs::remove_file(&config).unwrap();
    std::os::unix::fs::symlink("missing.toml", &config).unwrap();
    refused("cannot read");
    assert!(config.is_symlink() && !config.exists());
}

/// An open project stays usable while its shared file is not. The user hears of that
/// when it happens and whenever the folder is opened again, and when the file is right.
#[test]
fn an_open_project_explains_unusable_metadata_until_it_is_repaired() {
    use retrowork_projects::config::{CONFIG_PATH, ProjectConfig};
    use std::os::unix::fs::PermissionsExt;

    let plain = tempfile::tempdir().unwrap();
    fs::create_dir(plain.path().join("docs")).unwrap();
    ProjectConfig::new("plain".into(), "projects.files".into(), vec![])
        .create(here().files(), plain.path())
        .unwrap();
    for (fixture, item) in [
        (plain, "p1/group:Documentation"),
        (project("echo ok"), "p1/unit:core"),
    ] {
        let root = canonical(&fixture);
        let config = root.join(CONFIG_PATH);
        let valid = fs::read(&config).unwrap();
        let other = project("echo other");
        let mut platform = platform();
        open(&mut platform, &root);
        platform
            .view_event(&view(VIEW_TREE), ViewEvent::TreeSelect(item.into()))
            .unwrap();
        open(&mut platform, other.path());
        let unusable: [(Option<&[u8]>, &str); 5] = [
            (Some(b"version = "), "invalid project configuration"),
            (
                Some(b"version = 1\nname = \"a\"\nprovider = \"gone\""),
                "names the provider `gone`",
            ),
            (Some(b"\xff"), "cannot be read"),
            (None, "configuration is gone"),
            (Some(&valid), "cannot be read"),
        ];
        for (content, reason) in unusable {
            let mark = platform.shell().trace().last_seq();
            let unreadable = content == Some(&valid[..]);
            if unreadable {
                fs::set_permissions(&config, fs::Permissions::from_mode(0o000)).unwrap();
                if fs::read(&config).is_ok() {
                    // Permissions do not stop this user.
                    continue;
                }
            } else if let Some(content) = content {
                replace_shared(&root, content);
            } else {
                fs::remove_file(&config).unwrap();
            }
            let parts = [
                &format!("Cannot use the configuration of {}:", root.display()),
                reason,
                "Fix or restore the file.",
            ];
            let is_told = |platform: &Platform| {
                let status = platform.shell().status();
                parts.iter().all(|part| status.contains(part))
            };
            settle(&mut platform, reason, is_told);
            let output = platform.shell().output().lines();
            for part in parts {
                assert!(output.iter().any(|line| line.text.contains(part)), "{part}");
            }
            for _ in 0..2 {
                open(&mut platform, other.path());
                assert_eq!(platform.shell().status(), "Project is already open");
                open(&mut platform, &root);
                settle(&mut platform, reason, is_told);
                assert_eq!(workspace(&platform).project().unwrap().root, root);
                let tree = tree(&platform);
                assert_eq!(tree.selected.as_deref(), Some(item));
                assert_eq!(tree.roots.len(), 2, "no failed discovery is offered");
            }
            // The output has it only once.
            assert_eq!(told(&platform, mark, "configuration.invalid"), 1);
            if unreadable {
                fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
            } else {
                assert_eq!(fs::read(&config).ok().as_deref(), content);
                replace_shared(&root, &valid);
            }
            let right_again = format!("The configuration of {} is used again", root.display());
            settle(&mut platform, &right_again, |platform| {
                platform.shell().status() == right_again
            });
            open(&mut platform, &root);
            assert_eq!(platform.shell().status(), "Project is already open");
        }

        let text = String::from_utf8(valid.clone()).unwrap();
        let renamed = text.replacen("name = \"", "name = \"Team ", 1);
        edit_shared(&mut platform, &root, renamed);
        assert!(tree(&platform).roots[0].label.starts_with("Team "));
    }
}

#[test]
fn two_projects_keep_task_output_and_selection_with_their_owner() {
    let first = project(&format!("{UNTIL_RELEASED}; echo first-project"));
    let second = project("echo second-project");
    let mut platform = platform();
    let close = command(COMMAND_CLOSE);
    assert_eq!(
        platform.command_disabled_reason(&close, None).as_deref(),
        Some("no project is open")
    );
    open(&mut platform, first.path());
    execute(&mut platform, COMMAND_BUILD).unwrap();
    started(&mut platform);
    assert_eq!(
        platform.command_disabled_reason(&close, None).as_deref(),
        Some("stop this project's task before closing it")
    );
    assert!(platform.execute(&close, None).is_err());
    open(&mut platform, second.path());
    assert_eq!(tree(&platform).roots.len(), 2);
    assert!(lines(&platform).is_empty());
    assert!(execute(&mut platform, COMMAND_BUILD).is_err());
    fs::write(first.path().join("release"), "").unwrap();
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
    assert_eq!(platform.command_disabled_reason(&close, None), None);
    platform.execute(&close, None).unwrap();
    assert_eq!(tree(&platform).roots.len(), 1);
    assert_eq!(workspace(&platform).project().unwrap().root, first.path());
    assert!(lines(&platform).iter().any(|line| line == "first-project"));
}

#[test]
fn file_added_after_a_watched_directory_round_trip_appears_in_the_tree() {
    let directory = project("echo ok");
    let src = directory.path().join("src");
    let parked = directory.path().join("parked");
    fs::create_dir_all(src.join("nested")).unwrap();
    fs::write(src.join("nested/original.rs"), "").unwrap();
    let mut platform = platform();
    open(&mut platform, directory.path());
    settle(&mut platform, "the initial watch walk is complete", |p| {
        p.shell()
            .trace()
            .since(0)
            .iter()
            .any(|event| event.kind == "project.refreshed")
    });
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::TreeToggle("p1/file:src".into()),
        )
        .unwrap();
    let visible = |p: &Platform, label: &str| {
        tree(p)
            .visible()
            .iter()
            .any(|(_, node)| node.label == label)
    };
    settle(&mut platform, "the nested directory is listed", |p| {
        visible(p, "nested")
    });
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::TreeToggle("p1/file:src/nested".into()),
        )
        .unwrap();
    settle(&mut platform, "the original file is listed", |p| {
        visible(p, "original.rs")
    });

    let mark = platform.shell().trace().last_seq();
    fs::rename(&src, &parked).unwrap();
    fs::rename(&parked, &src).unwrap();
    settle(&mut platform, "the move batch has reconciled", |p| {
        p.shell()
            .trace()
            .since(mark)
            .iter()
            .any(|event| event.kind == "project.refreshed")
    });
    fs::write(src.join("nested/late.rs"), "").unwrap();
    settle(
        &mut platform,
        "the later creation reached the expanded tree",
        |p| visible(p, "late.rs"),
    );
    assert!(visible(&platform, "original.rs"));
}

#[test]
fn expanded_custom_source_root_refreshes_with_invalid_project_settings() {
    use retrowork_projects::config::{CONFIG_PATH, Group, LogicalRoot, ProjectConfig};

    let directory = project("echo ok");
    let root = directory.path();
    let source = root.join("custom-sources");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("old.rs"), "").unwrap();
    let config = ProjectConfig::new(
        "demo".into(),
        "fake".into(),
        vec![LogicalRoot {
            group: Group::Sources,
            path: "custom-sources".into(),
        }],
    );
    let settings = root.join(CONFIG_PATH);
    fs::write(&settings, toml::to_string(&config).unwrap()).unwrap();
    let mut platform = platform();
    open(&mut platform, root);
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::TreeToggle("p1/file:custom-sources".into()),
        )
        .unwrap();
    let visible = |p: &Platform, label: &str| {
        tree(p)
            .visible()
            .iter()
            .any(|(_, node)| node.label == label)
    };
    settle(&mut platform, "the custom folder is listed", |p| {
        visible(p, "old.rs")
            && p.shell()
                .trace()
                .since(0)
                .iter()
                .any(|event| event.kind == "project.refreshed")
    });

    fs::write(settings, "[invalid").unwrap();
    fs::rename(source.join("old.rs"), source.join("new.rs")).unwrap();
    settle(&mut platform, "the renamed file is listed", |p| {
        visible(p, "new.rs")
    });
    assert!(!visible(&platform, "old.rs"));
    settle(&mut platform, "the settings are refused", |p| {
        let output = p.shell().output().lines();
        (output.iter()).any(|line| line.text.contains("invalid project configuration"))
    });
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
fn a_file_is_found_by_its_name_in_folders_that_were_never_opened() {
    use retrowork_projects::VIEW_FILES;

    let directory = project("echo ok");
    for folder in ["src/deep/inner", "target"] {
        let folder = directory.path().join(folder);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("found.rs"), "").unwrap();
    }
    let mut platform = platform();
    open(&mut platform, directory.path());
    platform.shell_mut().show_view(ViewId::literal(VIEW_FILES));
    platform.flush_requests().unwrap();
    let files = |p: &Platform| match p.view_content(&ViewId::literal(VIEW_FILES)) {
        Some(ViewContent::Tree(tree)) => tree,
        _ => panic!("expected Files tree"),
    };
    let send = |p: &mut Platform, event| p.view_event(&view(VIEW_FILES), event).unwrap();
    let found = "p1/files/file:src/deep/inner/found.rs";
    let is_shown = |p: &Platform| files(p).visible().iter().any(|(_, row)| row.id == found);

    // Looking for a name opens nothing, and leaves out what a build wrote.
    send(&mut platform, ViewEvent::TreeSearch("fou".into()));
    assert!(files(&platform).busy);
    settle(&mut platform, "every folder is read", |p| !files(p).busy);
    send(&mut platform, ViewEvent::TreeSearch("found".into()));
    let tree = files(&platform);
    let route: Vec<_> = (nodes_to(&tree.roots, found).iter())
        .map(|row| (row.label.as_str(), row.expanded))
        .collect();
    let name = directory.path().file_name().unwrap().to_str().unwrap();
    assert_eq!(
        route,
        [
            (name, true),
            ("src", false),
            ("deep", false),
            ("inner", false),
            ("found.rs", false)
        ]
    );
    assert!(nodes_to(&tree.roots, "p1/files/file:target/found.rs").is_empty());
    assert!(nodes_to(&tree.roots, "p1/files/file:fake.project").is_empty());
    assert!(!is_shown(&platform));

    // The way there is known at once, also after the search.
    for folder in ["src", "src/deep", "src/deep/inner"] {
        let folder = format!("p1/files/file:{folder}");
        send(&mut platform, ViewEvent::TreeToggle(folder));
    }
    send(&mut platform, ViewEvent::TreeSelect(found.into()));
    send(&mut platform, ViewEvent::TreeSearch(String::new()));
    assert!(is_shown(&platform));
    assert_eq!(files(&platform).selected.as_deref(), Some(found));
    let target = "p1/files/file:target";
    send(&mut platform, ViewEvent::TreeToggle(target.into()));
    settle(&mut platform, "another folder is read as usual", |p| {
        let files = files(p);
        nodes_to(&files.roots, &format!("{target}/found.rs")).len() == 3
    });
}

#[test]
fn renaming_a_dirty_file_in_files_preserves_the_session_after_a_collision() {
    use retrowork_editor::COMMAND_SAVE;
    use retrowork_projects::{COMMAND_RENAME_FILE, VIEW_FILES};

    let directory = project("echo ok");
    let sources = directory.path().canonicalize().unwrap().join("src");
    fs::create_dir(&sources).unwrap();
    let source = sources.join("lib.rs");
    let occupied = sources.join("occupied.rs");
    let destination = sources.join("renamed.rs");
    fs::write(&source, "pub fn original() {}").unwrap();
    fs::write(&occupied, "occupied").unwrap();
    let state = tempfile::tempdir().unwrap();
    let mut platform = restarted(state.path(), false);
    open(&mut platform, directory.path());
    let files = |p: &Platform| match p.view_content(&ViewId::literal(VIEW_FILES)) {
        Some(ViewContent::Tree(tree)) => tree,
        _ => panic!("expected Files tree"),
    };
    platform.shell_mut().show_view(ViewId::literal(VIEW_FILES));
    platform.flush_requests().unwrap();
    settle(&mut platform, "Files lists the project directories", |p| {
        files(p)
            .visible()
            .iter()
            .any(|(_, row)| row.id == "p1/files/file:src")
    });
    platform
        .view_event(
            &view(VIEW_FILES),
            ViewEvent::TreeToggle("p1/files/file:src".into()),
        )
        .unwrap();
    settle(&mut platform, "the tree lists the source", |p| {
        files(p)
            .visible()
            .iter()
            .any(|(_, node)| node.label == "lib.rs")
    });
    platform
        .view_event(
            &view(VIEW_FILES),
            ViewEvent::TreeActivate("p1/files/file:src/lib.rs".into()),
        )
        .unwrap();
    let id = platform.shell().active_document().unwrap().id;
    settle(
        &mut platform,
        "the source is loaded",
        |p| matches!(p.document_content(id), Some(ViewContent::Source(source)) if source.editing.is_some()),
    );
    let session = platform
        .shell()
        .document(id)
        .unwrap()
        .provider
        .session()
        .unwrap();
    let edited = "pub fn edited() {}";
    platform
        .view_event(
            &ViewTarget::Document(id),
            document_session::SourceEvent::Edited(edited.into()).into(),
        )
        .unwrap();

    execute(&mut platform, COMMAND_RENAME_FILE).unwrap();
    let Some(retrowork_platform::PathRequest::Name(request)) =
        platform.shell_mut().take_path_request()
    else {
        panic!("expected a file rename prompt");
    };
    assert_eq!(request.name, source.file_name().unwrap().to_string_lossy());
    assert_eq!(request.args["source"], source.to_str().unwrap());
    // The question does not wait until it is known what becomes of the code.
    assert_eq!(request.detail, "");
    platform.settle(Duration::from_secs(20));
    let explained = platform.shell_mut().take_name_change().unwrap();
    assert_eq!(explained.detail, "References in code stay as they are.");
    assert_eq!(
        (explained.kind, &explained.name, &explained.args),
        (request.kind, &request.name, &request.args)
    );

    let rename = |platform: &mut Platform, name| {
        platform.execute(
            &request.command,
            Some(&serde_json::json!({"source": request.args["source"], "name": name})),
        )
    };
    assert!(rename(&mut platform, "../escaped.rs").is_err());
    // A name that is taken is asked for again.
    rename(&mut platform, "occupied.rs").unwrap();
    let again = asked_name(&mut platform);
    assert_eq!(
        again.problem.as_deref(),
        Some("src/occupied.rs exists already")
    );
    assert_eq!(again.name, "occupied.rs");
    assert_eq!(
        (again.kind, &again.args, &again.detail),
        (request.kind, &request.args, &explained.detail)
    );
    assert_eq!(
        files(&platform).selected.as_deref(),
        Some("p1/files/file:src/lib.rs")
    );
    assert_eq!(session.path(), source);
    assert_eq!(fs::read_to_string(&occupied).unwrap(), "occupied");
    assert!(session.status().dirty);
    assert_eq!(session.text().to_string(), edited);

    rename(&mut platform, "renamed.rs").unwrap();
    platform.close_document(id);
    assert!(platform.shell().document(id).is_some());
    settle(
        &mut platform,
        "the document follows the renamed file",
        |p| p.shell().document(id).unwrap().backing_file() == Some(&destination),
    );
    assert_eq!(platform.shell().active_document().unwrap().id, id);
    assert_eq!(platform.shell().documents().len(), 1);
    assert_eq!(session.path(), destination);
    assert_eq!(session.text().to_string(), edited);
    assert!(session.status().dirty);
    assert_eq!(
        fs::read_to_string(&destination).unwrap(),
        "pub fn original() {}"
    );
    assert!(!source.exists());
    assert_eq!(
        platform.persisted_state().documents[0].resource,
        destination.to_str().unwrap()
    );
    execute(&mut platform, COMMAND_SAVE).unwrap();
    settle(&mut platform, "the moved file is saved", |_| {
        !session.status().saving
    });
    assert_eq!(fs::read_to_string(&destination).unwrap(), edited);
    assert!(!source.exists());

    settle(
        &mut platform,
        "the tree selects the moved file after refresh",
        |p| files(p).selected.as_deref() == Some("p1/files/file:src/renamed.rs"),
    );
    assert!(
        !output_lines(&platform)
            .iter()
            .any(|line| line.contains("The selected project item was removed"))
    );

    drop(platform);
    let platform = restarted(state.path(), false);
    let restored = files(&platform);
    assert_eq!(
        restored.selected.as_deref(),
        Some("p1/files/file:src/renamed.rs")
    );
    assert!(
        restored
            .visible()
            .iter()
            .any(|(_, node)| node.id == "p1/files/file:src/renamed.rs")
    );
    assert!(
        !output_lines(&platform)
            .iter()
            .any(|line| line.contains("selected in the last session no longer exists"))
    );
}

#[test]
fn a_moved_folder_takes_its_open_documents_and_rows_along() {
    use retrowork_projects::{COMMAND_RENAME_FILE, VIEW_FILES};

    let directory = project("echo ok");
    let root = directory.path().canonicalize().unwrap();
    fs::create_dir_all(root.join("src/deep")).unwrap();
    fs::create_dir(root.join("lib")).unwrap();
    fs::write(root.join("src/deep/a.rs"), "one").unwrap();
    let mut platform = restarted(tempfile::tempdir().unwrap().path(), false);
    open(&mut platform, directory.path());
    let rows = |p: &Platform| -> Vec<String> {
        match p.view_content(&ViewId::literal(VIEW_FILES)) {
            Some(ViewContent::Tree(tree)) => (tree.visible().iter())
                .filter_map(|(_, row)| row.id.strip_prefix("p1/files/file:").map(str::to_owned))
                .collect(),
            _ => panic!("expected Files tree"),
        }
    };
    let id = |path: &str| format!("p1/files/file:{path}");
    for folder in ["src", "src/deep"] {
        settle(&mut platform, "the folder is listed", |p| {
            rows(p).iter().any(|row| row == folder)
        });
        let toggle = ViewEvent::TreeToggle(id(folder));
        platform.view_event(&view(VIEW_FILES), toggle).unwrap();
    }
    settle(&mut platform, "the file is listed", |p| {
        rows(p).iter().any(|row| row == "src/deep/a.rs")
    });
    let opened = ViewEvent::TreeActivate(id("src/deep/a.rs"));
    platform.view_event(&view(VIEW_FILES), opened).unwrap();
    let document = platform.shell().active_document().unwrap().id;
    settle(
        &mut platform,
        "the source is loaded",
        |p| matches!(p.document_content(document), Some(ViewContent::Source(source)) if source.editing.is_some()),
    );
    let edited = document_session::SourceEvent::Edited("two".into());
    (platform.view_event(&ViewTarget::Document(document), edited.into())).unwrap();
    let file = |p: &Platform| {
        let document = p.shell().document(document).unwrap();
        let session = document.provider.session().unwrap();
        assert_eq!(session.text().to_string(), "two");
        document.backing_file().map(Path::to_owned)
    };

    // The folder gets another name.
    let select = ViewEvent::TreeSelect(id("src/deep"));
    platform.view_event(&view(VIEW_FILES), select).unwrap();
    let args = serde_json::json!({ "source": root.join("src/deep"), "name": "far" });
    platform
        .execute(&CommandId::literal(COMMAND_RENAME_FILE), Some(&args))
        .unwrap();
    settle(&mut platform, "the rows have the new name", |p| {
        rows(p).iter().any(|row| row == "src/far/a.rs")
    });
    assert_eq!(file(&platform), Some(root.join("src/far/a.rs")));

    // A folder that is typed with a slash gets it under its name, which is taken there.
    fs::create_dir(root.join("lib/far")).unwrap();
    let select = ViewEvent::TreeSelect(id("src/far"));
    platform.view_event(&view(VIEW_FILES), select).unwrap();
    let args = serde_json::json!({ "source": root.join("src/far"), "name": "lib/" });
    platform
        .execute(&CommandId::literal("projects.move-file"), Some(&args))
        .unwrap();
    let again = asked_name(&mut platform);
    assert_eq!(again.problem.as_deref(), Some("lib/far exists already"));
    assert!(root.join("src/far/a.rs").exists());
    fs::remove_dir(root.join("lib/far")).unwrap();

    // The pointer lets go of it on another folder.
    let dropped = ViewEvent::TreeMove {
        node: id("src/far"),
        into: id("lib"),
    };
    platform.view_event(&view(VIEW_FILES), dropped).unwrap();
    platform.settle(Duration::from_secs(20));
    let question = platform.shell_mut().take_confirmation().unwrap();
    assert_eq!(question.question().title, "Move far into lib?");
    platform.answer_confirmation(&question, true);
    settle(&mut platform, "the document follows", |p| {
        file(p) == Some(root.join("lib/far/a.rs"))
    });
    settle(
        &mut platform,
        "the folder it is in is selected",
        |p| match p.view_content(&ViewId::literal(VIEW_FILES)) {
            Some(ViewContent::Tree(tree)) => tree.selected == Some(id("lib")),
            _ => false,
        },
    );
    assert!(root.join("lib/far/a.rs").exists() && !root.join("src/far").exists());
}

#[test]
fn rename_refuses_a_file_mapped_directly_in_the_project_tree() {
    use retrowork_projects::COMMAND_RENAME_FILE;

    let directory = project("echo ok");
    let root = directory.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/real.rs"), "original").unwrap();
    std::os::unix::fs::symlink("src/real.rs", root.join("alias.rs")).unwrap();
    for mapped in ["src/real.rs", "alias.rs"] {
        map_sources(root, &[mapped]);
        let mut platform = platform();
        open(&mut platform, root);
        platform
            .view_event(
                &view(VIEW_TREE),
                ViewEvent::TreeSelect(format!("p1/file:{mapped}")),
            )
            .unwrap();

        let error = execute(&mut platform, COMMAND_RENAME_FILE).unwrap_err();
        assert!(error.to_string().contains("mapped directly"));
        assert!(platform.shell_mut().take_path_request().is_none());
        assert_eq!(
            fs::read_link(root.join("alias.rs")).unwrap(),
            Path::new("src/real.rs")
        );
        assert_eq!(
            fs::read_to_string(root.join("src/real.rs")).unwrap(),
            "original"
        );
        assert!(!root.join("src/renamed.rs").exists());
        assert!(!root.join("renamed.rs").exists());
    }
}

/// The next question of the window for a name.
fn asked_name(platform: &mut Platform) -> NameRequest {
    platform.settle(Duration::from_secs(20));
    match platform.shell_mut().take_path_request() {
        Some(PathRequest::Name(request)) => request,
        other => panic!("nobody asks for a name: {other:?}"),
    }
}

fn map_sources(root: &Path, paths: &[&str]) {
    use retrowork_projects::config::{Group, LogicalRoot, ProjectConfig};

    let mut config = ProjectConfig::load(here().files(), root).unwrap();
    config.roots = paths
        .iter()
        .map(|path| LogicalRoot {
            group: Group::Sources,
            path: (*path).into(),
        })
        .collect();
    fs::write(
        root.join(".retrowork/project.toml"),
        toml::to_string(&config).unwrap(),
    )
    .unwrap();
}

#[test]
fn restart_restores_the_renamed_selection_under_a_directory_alias() {
    use retrowork_projects::COMMAND_RENAME_FILE;

    let directory = project("echo ok");
    let root = directory.path();
    fs::create_dir_all(root.join("real/nested")).unwrap();
    fs::write(
        root.join("real/nested/module.rs"),
        "pub const ANSWER: i32 = 42;",
    )
    .unwrap();
    std::os::unix::fs::symlink("real", root.join("source-alias")).unwrap();
    map_sources(root, &["source-alias"]);
    let state = tempfile::tempdir().unwrap();
    let mut platform = restarted(state.path(), false);
    open(&mut platform, root);
    for (parent, child) in [
        ("p1/file:source-alias", "p1/file:real/nested"),
        ("p1/file:real/nested", "p1/file:real/nested/module.rs"),
    ] {
        platform
            .view_event(&view(VIEW_TREE), ViewEvent::TreeToggle(parent.into()))
            .unwrap();
        settle(&mut platform, "the child appears", |p| {
            tree(p).visible().iter().any(|(_, node)| node.id == child)
        });
    }
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::TreeSelect("p1/file:real/nested/module.rs".into()),
        )
        .unwrap();
    execute(&mut platform, COMMAND_RENAME_FILE).unwrap();
    let Some(retrowork_platform::PathRequest::Name(request)) =
        platform.shell_mut().take_path_request()
    else {
        panic!("expected a file rename prompt");
    };
    platform
        .execute(
            &request.command,
            Some(&serde_json::json!({"source": request.args["source"], "name": "renamed.rs"})),
        )
        .unwrap();
    let renamed = "p1/file:real/nested/renamed.rs";
    settle(&mut platform, "the renamed file is selected", |p| {
        tree(p).selected.as_deref() == Some(renamed)
    });
    drop(platform);
    let reopened = restarted(state.path(), false);
    assert_eq!(tree(&reopened).selected.as_deref(), Some(renamed));
    assert!(
        tree(&reopened)
            .visible()
            .iter()
            .any(|(_, node)| node.id == renamed)
    );
    assert_eq!(
        fs::read_to_string(root.join("source-alias/nested/renamed.rs")).unwrap(),
        "pub const ANSWER: i32 = 42;"
    );
    assert!(!root.join("real/nested/module.rs").exists());
}

#[test]
fn rename_refuses_raw_filename_with_a_matching_utf8_display_name() {
    use retrowork_projects::COMMAND_RENAME_FILE;

    for raw_first in [true, false] {
        let directory = project("echo ok");
        let root = directory.path();
        let source = root.join("src");
        fs::create_dir(&source).unwrap();
        let raw = source.join(OsStr::from_bytes(b"\xff.rs"));
        let utf8 = source.join("�.rs");
        let entries = [(&raw, "raw"), (&utf8, "utf8")];
        for index in if raw_first { [0, 1] } else { [1, 0] } {
            let (path, text) = entries[index];
            fs::write(path, text).unwrap();
        }
        let mut platform = platform();
        open(&mut platform, root);
        show_source_rows(&mut platform, 2);
        let rows = tree(&platform);
        assert_eq!(
            rows.visible()
                .iter()
                .filter(|(_, node)| node.label == "�.rs")
                .count(),
            2
        );
        let raw_row = rows
            .visible()
            .into_iter()
            .find(|(_, node)| node.id.starts_with("p1/file-bytes:"))
            .unwrap()
            .1;
        platform
            .view_event(&view(VIEW_TREE), ViewEvent::TreeSelect(raw_row.id.clone()))
            .unwrap();
        let error = execute(&mut platform, COMMAND_RENAME_FILE).unwrap_err();
        assert!(error.to_string().contains("not UTF-8"));
        assert!(platform.shell_mut().take_path_request().is_none());
        assert_eq!(fs::read_to_string(&raw).unwrap(), "raw");
        assert_eq!(fs::read_to_string(&utf8).unwrap(), "utf8");
    }
}

#[test]
fn rename_protects_a_mapped_symlink_target_after_a_raw_sibling_is_indexed() {
    use retrowork_projects::COMMAND_RENAME_FILE;

    let directory = project("echo ok");
    let root = directory.path();
    let source = root.join("src");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("target.rs"), "target").unwrap();
    let raw = source.join(OsStr::from_bytes(b"\xff.rs"));
    fs::write(&raw, "raw").unwrap();
    let alias = source.join("�.rs");
    std::os::unix::fs::symlink("target.rs", &alias).unwrap();
    map_sources(root, &["src", "src/�.rs"]);
    let mut platform = platform();
    open(&mut platform, root);
    show_source_rows(&mut platform, 2);
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::TreeSelect("p1/file:src/target.rs".into()),
        )
        .unwrap();

    let error = execute(&mut platform, COMMAND_RENAME_FILE).unwrap_err();
    assert!(error.to_string().contains("mapped directly"));
    assert!(platform.shell_mut().take_path_request().is_none());
    assert_eq!(fs::read_link(&alias).unwrap(), Path::new("target.rs"));
    assert_eq!(fs::read_to_string(alias).unwrap(), "target");
    assert_eq!(fs::read_to_string(raw).unwrap(), "raw");
}

#[test]
fn rename_to_a_matching_display_name_selects_only_the_destination_after_restart() {
    use retrowork_projects::COMMAND_RENAME_FILE;

    let directory = project("echo ok");
    let root = directory.path();
    let source = root.join("src");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("module.rs"), "module").unwrap();
    let raw = source.join(OsStr::from_bytes(b"\xff.rs"));
    fs::write(&raw, "raw").unwrap();
    let state = tempfile::tempdir().unwrap();
    let mut platform = restarted(state.path(), false);
    open(&mut platform, root);
    show_source_rows(&mut platform, 2);
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::TreeActivate("p1/file:src/module.rs".into()),
        )
        .unwrap();
    let id = platform.shell().active_document().unwrap().id;
    settle(&mut platform, "the module opens", |p| {
        p.shell().document(id).unwrap().provider.session().is_some()
    });
    execute(&mut platform, COMMAND_RENAME_FILE).unwrap();
    let Some(retrowork_platform::PathRequest::Name(request)) =
        platform.shell_mut().take_path_request()
    else {
        panic!("expected a file rename prompt");
    };
    platform
        .execute(
            &request.command,
            Some(&serde_json::json!({"source": request.args["source"], "name": "�.rs"})),
        )
        .unwrap();
    let renamed = "p1/file:src/�.rs";
    settle(&mut platform, "the renamed file is selected", |p| {
        tree(p).selected.as_deref() == Some(renamed)
    });
    let assert_selection = |platform: &Platform| {
        let tree = tree(platform);
        assert_eq!(tree.selected.as_deref(), Some(renamed));
        let rows = tree.visible();
        assert_eq!(
            rows.iter().filter(|(_, node)| node.id == renamed).count(),
            1
        );
        assert_eq!(
            rows.iter().filter(|(_, node)| node.label == "�.rs").count(),
            2
        );
    };
    assert_selection(&platform);
    assert_eq!(platform.shell().active_document().unwrap().id, id);
    assert_eq!(fs::read_to_string(source.join("�.rs")).unwrap(), "module");
    assert_eq!(fs::read_to_string(raw).unwrap(), "raw");
    assert!(!source.join("module.rs").exists());
    drop(platform);
    let mut reopened = restarted(state.path(), false);
    assert_selection(&reopened);

    let raw_id = tree(&reopened)
        .visible()
        .into_iter()
        .find(|(_, node)| node.id.starts_with("p1/file-bytes:"))
        .unwrap()
        .1
        .id
        .clone();
    reopened
        .view_event(&view(VIEW_TREE), ViewEvent::TreeSelect(raw_id.clone()))
        .unwrap();
    // Without an open document the tree shows what the user selected.
    execute(
        &mut reopened,
        retrowork_platform::core::COMMAND_CLOSE_DOCUMENT,
    )
    .unwrap();
    drop(reopened);
    assert_eq!(
        tree(&restarted(state.path(), false)).selected.as_deref(),
        Some(raw_id.as_str())
    );
}

/// Expands the source directory and waits for every enumerated child.
fn show_source_rows(platform: &mut Platform, count: usize) {
    const SOURCE: &str = "p1/file:src";
    platform
        .view_event(&view(VIEW_TREE), ViewEvent::TreeToggle(SOURCE.into()))
        .unwrap();
    settle(platform, "the children of src are listed", |p| {
        tree(p)
            .visible()
            .iter()
            .any(|(_, node)| node.id == SOURCE && node.children.len() == count)
    });
}

/// Other modules can ask what the user points at in a tree.
#[test]
fn a_tree_row_stands_for_a_file_or_a_folder() {
    use retrowork_projects::VIEW_FILES;

    let directory = project("echo ok");
    let root = directory.path().canonicalize().unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    let mut platform = platform();
    open(&mut platform, &root);
    for (tree, row, path) in [
        (VIEW_TREE, "p1/project", ""),
        (VIEW_TREE, "p1/unit:core", ""),
        (VIEW_TREE, "p1/target:core:bin:tool", "tool.src"),
        (VIEW_FILES, "p1/files/file:sub", "sub"),
        (VIEW_FILES, "p1/files/file:tool.src", "tool.src"),
    ] {
        platform.shell_mut().show_view(ViewId::literal(tree));
        platform.flush_requests().unwrap();
        let select = ViewEvent::TreeSelect(row.into());
        platform.view_event(&view(tree), select).unwrap();
        assert_eq!(
            workspace(&platform).highlighted_path(),
            Some(root.join(path)),
            "{row}"
        );
    }
}

#[test]
fn both_trees_highlight_the_active_file_and_leave_the_build_scope_alone() {
    use retrowork_projects::VIEW_FILES;

    let directories = [project("echo ok"), project("echo ok")];
    let [first, second] = directories
        .each_ref()
        .map(|directory| directory.path().canonicalize().unwrap());
    for root in [&first, &second] {
        fs::create_dir_all(root.join("src/deep")).unwrap();
        fs::write(root.join("src/deep/same.txt"), "text").unwrap();
    }
    let mut platform = platform();
    open(&mut platform, &first);
    open(&mut platform, &second);
    let select = |platform: &mut Platform, tree, row: &str| {
        platform
            .view_event(&view(tree), ViewEvent::TreeSelect(row.into()))
            .unwrap();
    };
    select(&mut platform, VIEW_TREE, "p1/target:core:bin:tool");
    let show = |platform: &mut Platform, path: &Path| {
        retrowork_editor::open_source_file(platform.shell_mut(), path);
        platform.flush_requests().unwrap();
        platform.shell().active_document().unwrap().id
    };
    let highlighted = |platform: &Platform, view| {
        let Some(ViewContent::Tree(tree)) = platform.view_content(&ViewId::literal(view)) else {
            panic!("expected a tree");
        };
        let selected = tree.selected.clone()?;
        let visible = tree.visible().iter().any(|(_, row)| row.id == selected);
        visible.then_some(selected)
    };
    let reveals = |platform: &mut Platform, view, row: &str| {
        settle(platform, row, |platform| {
            highlighted(platform, view).as_deref() == Some(row)
        });
    };

    // Files with the same name in two projects, in folders never opened.
    let ours = show(&mut platform, &first.join("src/deep/same.txt"));
    reveals(&mut platform, VIEW_TREE, "p1/file:src/deep/same.txt");
    let theirs = show(&mut platform, &second.join("src/deep/same.txt"));
    reveals(&mut platform, VIEW_TREE, "p2/file:src/deep/same.txt");
    for document in [ours, theirs, ours, theirs, ours] {
        platform.activate_document(document);
    }
    assert_eq!(
        highlighted(&platform, VIEW_TREE).as_deref(),
        Some("p1/file:src/deep/same.txt")
    );

    // A view in front catches up, and the user's own click lasts until a file
    // comes to the front again, even if it is the same one.
    platform.shell_mut().show_view(ViewId::literal(VIEW_FILES));
    platform.flush_requests().unwrap();
    reveals(&mut platform, VIEW_FILES, "p1/files/file:src/deep/same.txt");
    platform
        .view_event(
            &view(VIEW_FILES),
            ViewEvent::TreeToggle("p1/files/file:src".into()),
        )
        .unwrap();
    assert_eq!(
        highlighted(&platform, VIEW_FILES).as_deref(),
        Some("p1/files/file:src")
    );
    platform.activate_document(ours);
    reveals(&mut platform, VIEW_FILES, "p1/files/file:src/deep/same.txt");
    select(&mut platform, VIEW_TREE, "p1/target:core:bin:tool");

    // A file that the tree does not list yet appears once it is read again.
    let fresh = second.join("src/deep/fresh.txt");
    fs::write(&fresh, "fresh").unwrap();
    show(&mut platform, &fresh);
    reveals(
        &mut platform,
        VIEW_FILES,
        "p2/files/file:src/deep/fresh.txt",
    );
    fs::remove_file(&fresh).unwrap();
    settle(
        &mut platform,
        "the deleted file's row is gone",
        |platform| highlighted(platform, VIEW_FILES).is_none(),
    );

    // A folder too large to list is read once, and no other row looks current.
    let many = first.join("src/many");
    fs::create_dir(&many).unwrap();
    for index in 0..=2000 {
        fs::write(many.join(index.to_string()), "").unwrap();
    }
    show(&mut platform, &many.join("7"));
    settle(&mut platform, "the folder is too large", |platform| {
        platform.shell().status().contains("navigation limit")
    });
    platform.shell_mut().set_status("quiet");
    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline {
        platform.wait(Duration::from_millis(20));
        platform.pump();
    }
    assert_eq!(platform.shell().status(), "quiet");
    assert_eq!(highlighted(&platform, VIEW_FILES), None);

    // A target stands for its source. A file of no project has no row.
    platform.shell_mut().show_view(ViewId::literal(VIEW_TREE));
    platform.flush_requests().unwrap();
    show(&mut platform, &second.join("tool.src"));
    reveals(&mut platform, VIEW_TREE, "p2/target:core:bin:tool");
    let outside = tempfile::NamedTempFile::new().unwrap();
    show(&mut platform, outside.path());
    assert_eq!(tree(&platform).selected, None);

    let workspace = workspace(&platform);
    assert_eq!(workspace.project().unwrap().root, first);
    assert_eq!(
        workspace.scope(),
        Scope::Target {
            unit: "core".into(),
            target: "bin:tool".into()
        }
    );
    assert_eq!(
        choices(&platform, COMMAND_SELECT_RUN)[0].0,
        "Selection: bin tool (demo)"
    );
}

#[test]
fn a_plain_folder_opens_without_a_tool_and_reopens_with_its_configuration() {
    use retrowork_projects::config::ProjectConfig;
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join("docs")).unwrap();
    let mut platform = platform();
    let args = serde_json::json!({"directory": directory.path()});
    platform
        .execute(&command(COMMAND_OPEN), Some(&args))
        .unwrap();
    settle(&mut platform, "the plain folder opens", |p| {
        !workspace(p).is_discovering()
    });
    assert_eq!(
        ProjectConfig::load(here().files(), directory.path())
            .unwrap()
            .provider,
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
fn cancelled_open_leaves_no_configuration() {
    use retrowork_projects::config::CONFIG_PATH;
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
            &command(COMMAND_OPEN),
            Some(&serde_json::json!({"directory": directory.path()})),
        )
        .unwrap();
    execute(&mut platform, COMMAND_STOP).unwrap();
    settle(&mut platform, "the open is cancelled", |p| {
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
    .create(here().files(), directory.path())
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
    .create(here().files(), second.path())
    .unwrap();
    fs::create_dir_all(second.path().join("gen/api")).unwrap();
    fs::write(second.path().join("gen/api/model.rs"), "").unwrap();
    let mut platform = platform();
    assert!(workspace(&platform).open_projects().is_empty());
    open(&mut platform, first.path());
    open(&mut platform, second.path());
    let active = |p: &Platform| {
        tree(p)
            .roots
            .into_iter()
            .find(|node| node.kind == Some(RowKind::Project { active: true }))
            .unwrap()
            .id
    };
    assert_eq!(active(&platform), "p2/project");
    platform
        .view_event(
            &view(VIEW_TREE),
            ViewEvent::TreeToggle("p2/file:gen/api".into()),
        )
        .unwrap();
    let generated = |p: &Platform, id: &str| {
        tree(p)
            .visible()
            .iter()
            .any(|(_, node)| node.id == id && node.kind == Some(RowKind::GeneratedSource))
    };
    settle(&mut platform, "the generated file is classified", |p| {
        generated(p, "p2/file:gen/api/model.rs")
    });
    fs::rename(
        second.path().join("gen/api/model.rs"),
        second.path().join("gen/api/schema.rs"),
    )
    .unwrap();
    execute(&mut platform, retrowork_projects::COMMAND_RELOAD).unwrap();
    settle(
        &mut platform,
        "the reread keeps the generated file kind",
        |p| generated(p, "p2/file:gen/api/schema.rs"),
    );
    view_select(&mut platform, "p1/project");
    assert_eq!(active(&platform), "p1/project");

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
    let content = platform.view_content(&ViewId::literal(VIEW_TESTS));
    content.unwrap().into_tree().expect("a tree")
}

/// The rows of Test Results that can be seen, each with its state.
fn results(platform: &Platform) -> Vec<String> {
    (tests_tree(platform).visible().into_iter())
        .map(|(_, node)| node.display_label())
        .collect()
}

#[test]
fn a_scope_can_be_chosen_outside_the_tree() {
    let directory = project("echo ok\n");
    let mut platform = platform();
    let workspace = workspace(&platform);
    assert_eq!(
        workspace.set_scope(Scope::Project),
        Err("no project is open".into())
    );
    open(&mut platform, directory.path());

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
    started(&mut platform);
    assert_eq!(
        platform
            .shell()
            .active_view(ViewLocation::Bottom)
            .map(|view| view.as_str()),
        Some(VIEW_TESTS)
    );
    assert_eq!(
        results(&platform),
        ["Test core: building\u{2026} [running]"]
    );
    finish(&mut platform);
    let command_line = "> /bin/sh test.sh unit-core";
    assert_eq!(lines(&platform)[1], command_line);
    let failed = [
        "Test core: 1 failed, 1 passed [failed]",
        "tests: 1 failed, 1 passed [failed]",
        "bad [failed]",
        "good [passed]",
    ];
    assert_eq!(results(&platform), failed);
    assert_eq!(tests_tree(&platform).selected.as_deref(), Some("test:0:1"));

    // Beside the list is what the selected test printed, and everything for a
    // suite.
    let shown = |platform: &Platform| {
        let content = platform.view_content(&ViewId::literal(VIEW_TESTS));
        let Some(ViewContent::TreeText(_, text)) = content else {
            panic!("no text beside the list");
        };
        texts(text.lines.iter())
    };
    assert_eq!(shown(&platform), ["printed by bad", "PASS bad"]);
    platform
        .view_event(&view(VIEW_TESTS), ViewEvent::TreeToggle("suite:0".into()))
        .unwrap();
    assert_eq!(results(&platform), failed[..2]);
    assert_eq!(shown(&platform), lines(&platform));

    // Activating a failed test opens the place of its failure.
    platform
        .view_event(
            &view(VIEW_TESTS),
            ViewEvent::TreeActivate("test:0:1".into()),
        )
        .unwrap();
    assert_eq!(platform.shell().documents()[0].title, "main.src");
    platform
        .view_event(
            &view(VIEW_TESTS),
            ViewEvent::TreeActivate("test:0:0".into()),
        )
        .unwrap();
    assert_eq!(
        platform.shell().status(),
        "good was not found in the sources"
    );
    let place = ViewEvent::OpenPlace(directory.path().join("main.src"), TextPoint::new(2, 1));
    platform.view_event(&view(VIEW_TESTS), place).unwrap();
    let source = platform.shell().active_document().unwrap().id;
    let Some(ViewContent::Source(source)) = platform.document_content(source) else {
        panic!("no source");
    };
    assert_eq!(revealed(&source), Some(TextPoint::new(2, 1)));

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
    assert_eq!(lines(&platform)[1], command_line);

    // Other actions keep the test results.
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    assert_eq!(results(&platform), failed);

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
fn every_test_of_a_long_list_runs_although_the_window_was_busy() {
    /// More than wait for the window, and few enough that the list ends without it.
    const TESTS: usize = 9_000;
    let directory = project("echo ok\n");
    let root = directory.path().canonicalize().unwrap();
    let write = |name: &str, text: String| fs::write(root.join(name), text).unwrap();
    write(
        "list.sh",
        format!("seq -f 'tests::case_%g: test' {TESTS}; touch listed\n"),
    );
    // Only the last one fails.
    let last = format!("*_{TESTS}) echo \"FAIL $test main.src:3\"; status=1;;");
    let others = "*) echo \"PASS $test\";;";
    write(
        "test.sh",
        format!("shift; for test; do case $test in {last} {others} esac; done; exit $status\n"),
    );
    let mut platform = platform();
    open(&mut platform, &root);
    let argument = serde_json::json!({ "directory": root });
    let run = command("test.test-module");
    platform.execute(&run, Some(&argument)).unwrap();
    settle(&mut platform, "the tests are listed", |platform| {
        let events = platform.shell().trace().since(0);
        (events.iter()).any(|event| event.kind == "task.listing-tests")
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while !root.join("listed").exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(EXIT_GRACE + Duration::from_millis(500));
    finish(&mut platform);
    let results = results(&platform);
    let expected = format!(": 1 failed, {} passed [failed]", TESTS - 1);
    assert!(results[0].ends_with(&expected), "{}", results[0]);
}

#[test]
fn a_run_that_a_test_has_ended_is_not_passed() {
    let directory = project("echo ok\n");
    let test = |script: &str| fs::write(directory.path().join("test.sh"), script).unwrap();
    test("echo RUNS 3; echo PASS first; exit 0\n");
    let mut platform = platform();
    open(&mut platform, directory.path());
    execute(&mut platform, COMMAND_TEST).unwrap();
    finish(&mut platform);
    assert_eq!(
        results(&platform)[..2],
        [
            "Test demo: 1 passed · 2 without a result [no result]",
            "tests: 1 passed · 3 announced, 1 finished [no result]"
        ]
    );
    let header = header(&platform);
    assert!(header.starts_with("Test demo: incomplete"), "{header}");
    let status = platform.shell().status();
    assert!(status.starts_with("Test demo: incomplete"), "{status}");
    let warning = "The tool reports success, but not every test that was to run has a result.";
    assert_eq!(lines(&platform).last().unwrap(), warning);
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
    let (rows, output) = (results(&platform), lines(&platform));
    assert_eq!(rows[0], "Test demo: 1 failed, 1 passed [failed]");

    let missing = serde_json::json!({"arguments": ["program=/nonexistent/retrowork-tool"]});
    let error = refusal_of(&mut platform, COMMAND_TEST, Some(&missing));
    assert!(error.contains("retrowork-tool"), "{error}");
    assert!(!workspace(&platform).is_running());
    assert_eq!(results(&platform), rows);
    assert_eq!(lines(&platform), output);
    let error = execute(&mut platform, COMMAND_STOP).unwrap_err();
    assert!(error.to_string().contains("nothing is running"), "{error}");

    // Rerun Last repeats the tests that ran.
    let mark = platform.shell().trace().last_seq();
    execute(&mut platform, COMMAND_RERUN_LAST).unwrap();
    finish(&mut platform);
    assert!(task_started_since(&platform, mark));
    assert_eq!(results(&platform), rows);
}

#[test]
fn the_last_action_is_repeated_as_it_was_also_after_a_restart() {
    let directory = project("echo \"built $1 $2\"\n");
    fs::write(
        directory.path().join("test.sh"),
        "echo PASS good; echo PASS better\n",
    )
    .unwrap();
    let state = tempfile::tempdir().unwrap();
    let last = command(COMMAND_RERUN_LAST);
    let described = |platform: &Platform| platform.command_description(&last).unwrap();
    let choose = |platform: &mut Platform, name: &str| {
        let name = serde_json::json!({ "name": name });
        (platform.execute(&command(COMMAND_SELECT_BUILD), Some(&name))).unwrap();
    };
    let mut platform = restarted(state.path(), false);
    open(&mut platform, directory.path());
    assert_eq!(described(&platform), "Rerun Last");
    let refused = refusal(&mut platform, COMMAND_RERUN_LAST);
    assert!(refused.contains("nothing was built, run or tested yet"));

    // The number of tests is known once they have run.
    execute(&mut platform, COMMAND_TEST).unwrap();
    finish(&mut platform);
    assert_eq!(
        described(&platform),
        "Rerun Last: Test demo with FAST, 2 tests"
    );

    // A build counts, too, and keeps the configuration that it had.
    choose(&mut platform, "SLOW");
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    choose(&mut platform, "FAST");
    let build = "Rerun Last: Build demo with SLOW";
    assert_eq!(described(&platform), build);
    let repeat = |platform: &mut Platform| {
        let mark = platform.shell().trace().last_seq();
        execute(platform, COMMAND_RERUN_LAST).unwrap();
        settle(platform, "the status tells what runs", |platform| {
            platform.shell().status() == "Build demo with SLOW: running\u{2026}"
        });
        assert!(platform.shell_mut().take_confirmation().is_none());
        finish(platform);
        assert!(task_started_since(platform, mark));
        assert_eq!(lines(platform).last().unwrap(), "built project slow");
    };
    repeat(&mut platform);

    close(platform);
    let mut platform = restarted(state.path(), false);
    assert_eq!(described(&platform), build);
    repeat(&mut platform);

    // It waits for its project to be open.
    execute(&mut platform, COMMAND_CLOSE).unwrap();
    assert_eq!(described(&platform), "Rerun Last");
    let refused = refusal(&mut platform, COMMAND_RERUN_LAST);
    assert!(refused.contains("is not open"), "{refused}");
    open(&mut platform, directory.path());
    repeat(&mut platform);
}

#[test]
fn a_mistake_in_reading_the_output_ends_the_task_with_its_reason() {
    let directory = project("echo first; echo NONSENSE; echo last\n");
    let mut platform = platform();
    open(&mut platform, directory.path());
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    let failed = header(&platform);
    assert!(
        failed.starts_with("Build demo: failed (RetroWork made a mistake: ")
            && failed.contains("nobody can read this"),
        "{failed}"
    );

    fs::write(directory.path().join("build.sh"), "echo fine\n").unwrap();
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    let header = header(&platform);
    assert!(header.starts_with("Build demo: succeeded"), "{header}");
}

/// A platform that keeps the local state of projects under `local`, with a
/// module that counts configuration changes.
fn platform_with_local_state(local: &Path) -> (Platform, Rc<std::cell::Cell<usize>>) {
    struct Observer(Rc<std::cell::Cell<usize>>);
    impl Module for Observer {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.observer", "Observer", Version::new(1, 0, 0))
                .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            let count = Rc::clone(&self.0);
            cx.require_service::<ProjectWorkspace>()?
                .observe_configurations(cx, Rc::new(move |_| count.set(count.get() + 1)))
        }
    }
    let count = Rc::new(std::cell::Cell::new(0));
    let platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::with_local_state(Some(local.to_owned())))
        .module(FakeModule)
        .module(Observer(Rc::clone(&count)))
        .build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    (platform, count)
}

fn choices(platform: &Platform, id: &str) -> Vec<(String, bool)> {
    platform
        .command_choices(&command(id))
        .unwrap()
        .into_iter()
        .map(|choice| (choice.label, choice.selected))
        .collect()
}

fn select_configuration(
    platform: &mut Platform,
    id: &str,
    name: serde_json::Value,
) -> Result<(), CommandError> {
    platform.execute(&command(id), Some(&serde_json::json!({ "name": name })))
}

fn dialog(platform: &mut Platform, event: ViewEvent) -> Result<(), String> {
    platform
        .view_event(&view(VIEW_CONFIGURATIONS), event)
        .map_err(|error| error.to_string())
}

/// Selects a row of the configurations dialog and presses a button.
fn press(platform: &mut Platform, row: &str, action: &str) -> Result<(), String> {
    dialog(platform, ViewEvent::TreeSelect(row.into()))?;
    let (action, text) = (action.into(), String::new());
    dialog(platform, ViewEvent::InputAction { action, text })
}

/// Creates a configuration with the button `action` and names it.
fn create(platform: &mut Platform, action: &str, name: &str) {
    press(platform, "runs", action).unwrap();
    let name = FieldInput::Text(name.into());
    dialog(platform, ViewEvent::FieldChanged("name".into(), name)).unwrap();
}

/// The row and the field of `item`, such as `b/FAST/set/speed`.
fn row_and_field(item: &str) -> (&str, &str) {
    let (end, _) = item.match_indices('/').nth(1).unwrap();
    (&item[..end], &item[end + 1..])
}

fn change(platform: &mut Platform, item: &str, input: FieldInput) -> Result<(), String> {
    let (row, field) = row_and_field(item);
    dialog(platform, ViewEvent::TreeSelect(row.into()))?;
    dialog(platform, ViewEvent::FieldChanged(field.into(), input))
}

fn type_into(platform: &mut Platform, item: &str, text: &str) -> Result<(), String> {
    change(platform, item, FieldInput::Text(text.into()))
}

fn choose(platform: &mut Platform, item: &str, option: usize) -> Result<(), String> {
    change(platform, item, FieldInput::Option(option))
}

fn switch(platform: &mut Platform, item: &str, on: bool) {
    change(platform, item, FieldInput::Switch(on)).unwrap();
}

/// The rows of the configurations dialog and the form beside them.
fn configurations(platform: &Platform) -> (Vec<String>, FormModel) {
    let content = platform.view_content(&ViewId::literal(VIEW_CONFIGURATIONS));
    let Some(ViewContent::TreeForm(tree, form)) = content else {
        panic!("the dialog has no form");
    };
    let rows = tree.visible().into_iter();
    (rows.map(|(_, row)| row.display_label()).collect(), form)
}

/// The value that the dialog shows for `item`.
fn value(platform: &mut Platform, item: &str) -> FieldValue {
    let (row, field) = row_and_field(item);
    dialog(platform, ViewEvent::TreeSelect(row.into())).unwrap();
    let sections = configurations(platform).1.sections.into_iter();
    (sections.flat_map(|section| section.fields))
        .find(|shown| shown.id == field)
        .unwrap_or_else(|| panic!("no field {item}"))
        .value
}

/// The text that the dialog shows for `item`.
fn text(platform: &mut Platform, item: &str) -> String {
    match value(platform, item) {
        FieldValue::Text { text, .. } => text,
        other => panic!("{item} is no text: {other:?}"),
    }
}

fn shared_file(directory: &Path) -> String {
    fs::read_to_string(directory.join(".retrowork/project.toml")).unwrap()
}

/// The shared file as soon as the window has written it so that `is_written` is true.
fn written(platform: &mut Platform, directory: &Path, is_written: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = shared_file(directory);
        if is_written(&text) {
            return text;
        }
        let status = platform.shell().status();
        assert!(Instant::now() < deadline, "{status}\n{text}");
        platform.wait(Duration::from_millis(20));
        platform.pump();
    }
}

/// Gives the shared file another text in one step, as Git does.
fn replace_shared(directory: &Path, text: impl AsRef<[u8]>) {
    let folder = directory.join(".retrowork");
    let new = tempfile::NamedTempFile::new_in(&folder).unwrap();
    fs::write(new.path(), text).unwrap();
    new.persist(folder.join("project.toml")).unwrap();
}

/// How often the window told since `mark` that a shared file was read again or cannot
/// be used.
fn told(platform: &Platform, mark: u64, kind: &str) -> usize {
    let events = platform.shell().trace().since(mark);
    events.iter().filter(|event| event.kind == kind).count()
}

/// Gives the shared file another text and waits until the window knows it.
fn edit_shared(platform: &mut Platform, directory: &Path, text: impl AsRef<[u8]>) {
    let mark = platform.shell().trace().last_seq();
    replace_shared(directory, text);
    settle(platform, "the window knows the new file", |platform| {
        ["configuration.reloaded", "configuration.invalid"]
            .iter()
            .any(|kind| told(platform, mark, kind) > 0)
    });
}

#[test]
fn the_active_build_configuration_decides_every_action_and_is_kept_locally() {
    let directory = project("echo \"building $1 $2\"\n");
    let local = tempfile::tempdir().unwrap();
    let (mut platform, changes) = platform_with_local_state(local.path());
    // Without a project nothing can be chosen.
    for id in [
        COMMAND_SELECT_BUILD,
        COMMAND_SELECT_RUN,
        COMMAND_EDIT_CONFIGURATIONS,
    ] {
        assert_eq!(
            platform
                .command_disabled_reason(&command(id), None)
                .unwrap(),
            "no project is open; use File > Open Folder"
        );
    }
    open(&mut platform, directory.path());
    assert_eq!(changes.get(), 1);
    assert_eq!(
        choices(&platform, COMMAND_SELECT_BUILD),
        [("FAST".to_owned(), true), ("SLOW".to_owned(), false)]
    );
    assert_eq!(
        choices(&platform, COMMAND_SELECT_RUN),
        [("Selection: demo".to_owned(), true)]
    );
    // The provider's defaults are not written until something changes.
    assert!(!shared_file(directory.path()).contains("[[build]]"));

    select_configuration(&mut platform, COMMAND_SELECT_BUILD, "SLOW".into()).unwrap();
    assert_eq!(platform.shell().status(), "Build configuration: SLOW");
    assert_eq!(changes.get(), 2);
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    assert_eq!(
        lines(&platform),
        [
            "Configuration: SLOW",
            "> /bin/sh build.sh project slow",
            "building project slow"
        ]
    );
    let root = workspace(&platform).project().unwrap().root.clone();
    let active = workspace(&platform).build_configuration().unwrap();
    assert_eq!(active.name, "SLOW");
    assert_eq!(
        workspace(&platform).build_configuration_at(&root.join("src/main.rs")),
        Some(active)
    );
    assert_eq!(
        workspace(&platform).build_configuration_at(Path::new("/elsewhere")),
        None
    );

    for (name, error) in [
        (
            serde_json::json!("GONE"),
            "there is no such configuration: GONE",
        ),
        (
            serde_json::json!(null),
            "invalid arguments: missing string `name`",
        ),
    ] {
        let failed = select_configuration(&mut platform, COMMAND_SELECT_BUILD, name).unwrap_err();
        assert_eq!(failed.to_string(), error);
    }

    // The choice is local state and survives a restart.
    close(platform);
    let state = fs::read_to_string(
        fs::read_dir(local.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path(),
    )
    .unwrap();
    assert!(state.contains("active-build = \"SLOW\""), "{state}");
    let (mut platform, _) = platform_with_local_state(local.path());
    open(&mut platform, directory.path());
    assert_eq!(
        choices(&platform, COMMAND_SELECT_BUILD),
        [("FAST".to_owned(), false), ("SLOW".to_owned(), true)]
    );
    // Closing the project tells observers too.
    execute(&mut platform, COMMAND_CLOSE).unwrap();
    assert!(workspace(&platform).build_configuration().is_none());
}

#[test]
fn a_file_is_deleted_for_good_where_there_is_no_trash() {
    let directory = project("echo ok");
    let root = directory.path().canonicalize().unwrap();
    let files = Guarded::disk();
    files.set_guard(|_, path| match path.ends_with(TRASH_TOOL) {
        true => Err(io::ErrorKind::NotFound.into()),
        false => Ok(()),
    });
    let mut platform = built(Platform::builder().files(Arc::new(files)));
    open(&mut platform, &root);
    settle(&mut platform, "the computer is known", |platform| {
        platform.shell().computer().lacks_trash
    });
    let files = ViewId::literal(retrowork_projects::VIEW_FILES);
    platform.shell_mut().show_view(files.clone());
    platform.flush_requests().unwrap();
    let row = ViewEvent::TreeSelect("p1/files/file:tool.src".into());
    platform.view_event(&ViewTarget::View(files), row).unwrap();
    let mut delete = |agrees| {
        execute(&mut platform, "projects.delete-file").unwrap();
        let question = platform.shell_mut().take_confirmation().unwrap();
        assert_eq!(question.question().title, "Delete tool.src for good?");
        assert_eq!(
            question.question().enter,
            retrowork_platform::Answer::Cancel
        );
        let detail = &question.question().detail;
        assert!(
            detail.starts_with("There is no trash on this computer. "),
            "{detail}"
        );
        platform.answer_confirmation(&question, agrees);
        platform.settle(Duration::from_secs(20));
        root.join("tool.src").exists()
    };
    assert!(delete(false));
    assert!(!delete(true));
    assert_eq!(platform.shell().status(), "Deleted tool.src");
}

#[test]
fn the_dialog_creates_duplicates_renames_edits_and_deletes_configurations() {
    let directory = project("echo ok\n");
    let local = tempfile::tempdir().unwrap();
    let (mut platform, _) = platform_with_local_state(local.path());
    open(&mut platform, directory.path());
    execute(&mut platform, COMMAND_EDIT_CONFIGURATIONS).unwrap();
    assert_eq!(
        platform.shell().active_view(ViewLocation::Dialog),
        Some(&ViewId::literal(VIEW_CONFIGURATIONS))
    );
    let (rows, form) = configurations(&platform);
    assert_eq!(
        rows,
        [
            "Build Configurations",
            "FAST [active]",
            "SLOW",
            "Run Configurations",
            "Selected Target [active]",
            "Test Configurations",
            "Selected Tests [active]",
        ]
    );
    // What Run starts now is shown first.
    assert_eq!(form.title, "Selected Target");
    dialog(&mut platform, ViewEvent::TreeSelect("b/FAST".into())).unwrap();
    let form = configurations(&platform).1;
    assert_eq!(form.title, "FAST");
    let fields: Vec<_> = (form.sections.iter())
        .map(|section| {
            let labels = section.fields.iter().map(|field| field.label.as_str());
            (section.title.as_deref(), labels.collect::<Vec<_>>())
        })
        .collect();
    let shared = [
        "Name",
        "SPEED",
        "TAGS",
        "VERBOSE",
        "LABEL",
        "FLAGS",
        "Environment",
    ];
    assert_eq!(
        fields,
        [
            (None, shared.to_vec()),
            (Some("Only on This Computer"), vec!["Environment"]),
        ]
    );
    let speed = FieldValue::OneOf {
        options: vec!["fast".into(), "slow".into()],
        chosen: Some(0),
        otherwise: "fast".into(),
    };
    assert_eq!(value(&mut platform, "b/FAST/set/speed"), speed);
    assert_eq!(
        value(&mut platform, "b/FAST/set/verbose"),
        FieldValue::Switch(false)
    );
    // A comment in the shared file survives every write.
    let config = shared_file(directory.path());
    let commented = format!("# Shared with the team.\n{config}");
    replace_shared(directory.path(), commented);
    execute(&mut platform, COMMAND_EDIT_CONFIGURATIONS).unwrap();

    press(&mut platform, "builds", "new-build").unwrap();
    assert_eq!(
        platform.shell().status(),
        "Created configuration New configuration"
    );
    // The new configuration is shown, and its name asks for the keyboard.
    assert_eq!(configurations(&platform).1.title, "New configuration");
    assert_eq!(
        platform.shell_mut().take_field_request(),
        Some((view(VIEW_CONFIGURATIONS), "name".to_owned()))
    );
    type_into(&mut platform, "b/New configuration/name", "Quick").unwrap();
    assert_eq!(configurations(&platform).1.title, "Quick");
    choose(&mut platform, "b/Quick/set/speed", 1).unwrap();
    for tag in [0, 1, 0] {
        choose(&mut platform, "b/Quick/set/tags", tag).unwrap();
    }
    switch(&mut platform, "b/Quick/set/verbose", true);
    type_into(&mut platform, "b/Quick/set/label", "nightly").unwrap();
    type_into(&mut platform, "b/Quick/set/flags", "--a 'b c'").unwrap();
    type_into(&mut platform, "b/Quick/environment", "A=1 B='two words'").unwrap();
    type_into(&mut platform, "b/Quick/local-environment", "SECRET=hidden").unwrap();
    let parts = [
        "name = \"Quick\"",
        "speed = \"slow\"",
        "tags = [\"b\"]",
        "verbose = true",
        "label = \"nightly\"",
        "flags = [\"--a\", \"b c\"]",
        "A = \"1\"",
        "B = \"two words\"",
    ];
    let config = written(&mut platform, directory.path(), |text| {
        parts.iter().all(|part| text.contains(part))
    });
    assert!(config.starts_with("# Shared with the team.\n"), "{config}");
    // The values of this computer are covered.
    assert!(matches!(
        value(&mut platform, "b/Quick/local-environment"),
        FieldValue::Text { text, secret: true, .. } if text == "SECRET=hidden"
    ));
    assert_eq!(
        value(&mut platform, "b/Quick/set/tags"),
        FieldValue::AnyOf(vec![("a".into(), false), ("b".into(), true)])
    );
    assert_eq!(text(&mut platform, "b/Quick/set/flags"), "--a 'b c'");
    // Values go back to their defaults.
    switch(&mut platform, "b/Quick/set/verbose", false);
    choose(&mut platform, "b/Quick/set/tags", 1).unwrap();
    type_into(&mut platform, "b/Quick/set/label", "").unwrap();
    type_into(&mut platform, "b/Quick/set/flags", "").unwrap();
    type_into(&mut platform, "b/Quick/local-environment", "").unwrap();
    let config = written(&mut platform, directory.path(), |text| {
        ["verbose", "tags", "label", "flags"]
            .iter()
            .all(|part| !text.contains(part))
    });
    assert!(!config.contains("SECRET"), "{config}");

    // The active configuration is chosen, duplicated and protected.
    press(&mut platform, "b/Quick", "use").unwrap();
    assert_eq!(
        workspace(&platform).build_configuration().unwrap().name,
        "Quick"
    );
    type_into(&mut platform, "b/Quick/name", "Fast lane").unwrap();
    assert_eq!(
        workspace(&platform).build_configuration().unwrap().name,
        "Fast lane"
    );
    press(&mut platform, "b/Fast lane", "duplicate").unwrap();
    assert_eq!(
        platform.shell().status(),
        "Duplicated Fast lane as Fast lane copy"
    );
    press(&mut platform, "b/Fast lane copy", "delete").unwrap();
    for (item, error) in [
        ("b/FAST/set/speed", "the choice no longer exists"),
        ("b/FAST/set/missing", "the setting no longer exists"),
        ("b/FAST/set/label", "this value cannot be changed so"),
    ] {
        assert_eq!(choose(&mut platform, item, 9).unwrap_err(), error, "{item}");
    }
    for (item, text, error) in [
        (
            "b/FAST/name",
            "SLOW",
            "a build configuration is already named SLOW",
        ),
        (
            "b/FAST/name",
            "a name that is much longer than sixty-four characters is refused here",
            "a name needs 1–64 printable characters without surrounding spaces",
        ),
        (
            "b/FAST/environment",
            "novalue",
            "`novalue` is not NAME=value",
        ),
        (
            "b/FAST/environment",
            "'open",
            "the text has an unclosed quote",
        ),
        (
            "b/FAST/set/flags",
            "'open",
            "the text has an unclosed quote",
        ),
    ] {
        assert_eq!(
            type_into(&mut platform, item, text).unwrap_err(),
            error,
            "{item}"
        );
    }
    press(&mut platform, "b/SLOW", "delete").unwrap();
    press(&mut platform, "b/Fast lane", "delete").unwrap();
    assert_eq!(
        press(&mut platform, "b/FAST", "delete").unwrap_err(),
        "the last build configuration cannot be deleted"
    );
    written(&mut platform, directory.path(), |text| {
        !text.contains("SLOW") && !text.contains("Fast lane")
    });
    // Folders fold; other events change nothing.
    dialog(&mut platform, ViewEvent::TreeToggle("builds".into())).unwrap();
    let (rows, form) = configurations(&platform);
    assert_eq!(
        rows,
        [
            "Build Configurations",
            "Run Configurations",
            "Selected Target [active]",
            "Test Configurations",
            "Selected Tests [active]",
        ]
    );
    assert_eq!(form.title, "Build Configurations");
    assert_eq!(
        dialog(
            &mut platform,
            ViewEvent::FieldChanged("name".into(), FieldInput::Text("x".into()))
        )
        .unwrap_err(),
        "select a configuration first"
    );
    dialog(&mut platform, ViewEvent::TreeToggle("builds".into())).unwrap();
    assert_eq!(configurations(&platform).0.len(), 6);
    dialog(&mut platform, ViewEvent::RowSelect(0)).unwrap();
    platform.close_dialog();
    assert_eq!(platform.shell().active_view(ViewLocation::Dialog), None);
}

#[test]
fn run_configurations_launch_their_target_with_arguments_directory_and_environment() {
    let directory = project("echo ok\n");
    fs::write(
        directory.path().join("fake.project"),
        "bin tool\nlib core\ntest check\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("run.sh"),
        "echo \"running $*\"; pwd; echo \"A=$A SECRET=$SECRET\"\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("test.sh"),
        "echo \"testing $*\"; echo PASS one\n",
    )
    .unwrap();
    fs::create_dir(directory.path().join("work")).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let (mut platform, _) = platform_with_local_state(local.path());
    open(&mut platform, directory.path());
    let root = workspace(&platform).project().unwrap().root.clone();

    // A new run configuration launches the target selected in Projects.
    workspace(&platform)
        .set_scope(Scope::Target {
            unit: "core".into(),
            target: "bin:tool".into(),
        })
        .unwrap();
    press(&mut platform, "runs", "new-run").unwrap();
    type_into(&mut platform, "r/tool/arguments", "--x 'y z'").unwrap();
    assert_eq!(platform.shell().status(), "tool: arguments changed");
    type_into(&mut platform, "r/tool/directory", "work").unwrap();
    type_into(&mut platform, "r/tool/environment", "A=1").unwrap();
    type_into(&mut platform, "r/tool/local-environment", "SECRET=s3").unwrap();
    choose(&mut platform, "r/tool/build", 2).unwrap();
    press(&mut platform, "r/tool", "use").unwrap();
    assert_eq!(
        choices(&platform, COMMAND_SELECT_RUN),
        [
            ("Selection: bin tool (demo)".to_owned(), false),
            ("tool".to_owned(), true)
        ]
    );
    workspace(&platform)
        .set_scope(Scope::Unit("core".into()))
        .unwrap();
    execute(&mut platform, COMMAND_RUN).unwrap();
    finish(&mut platform);
    assert_eq!(
        lines(&platform),
        [
            "Configuration: SLOW (run configuration tool)".to_owned(),
            format!(
                "> cd {} && A=1 SECRET=<value on this machine> /bin/sh {} target-tool slow --x 'y z'",
                root.join("work").display(),
                root.join("run.sh").display()
            ),
            "running target-tool slow --x y z".to_owned(),
            root.join("work").display().to_string(),
            "A=1 SECRET=s3".to_owned(),
        ]
    );
    // To type into the program, it has to run in a terminal.
    switch(&mut platform, "r/tool/terminal", true);
    assert_eq!(
        descriptions(&platform)[1],
        "Run tool: bin tool (demo) with SLOW in the terminal"
    );
    written(&mut platform, directory.path(), |text| {
        text.contains("terminal = true")
    });
    assert_eq!(
        refusal(&mut platform, COMMAND_RUN),
        "this window has no terminal"
    );
    switch(&mut platform, "r/tool/terminal", false);
    let config = written(&mut platform, directory.path(), |text| {
        !text.contains("terminal")
    });
    for part in [
        "unit = \"core\"",
        "target = \"bin:tool\"",
        "working-directory = \"work\"",
        "build = \"SLOW\"",
    ] {
        assert!(config.contains(part), "{part}: {config}");
    }
    // Build follows the active build configuration, not the run's.
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    assert_eq!(lines(&platform)[0], "Configuration: FAST");

    // A machine path replaces the shared directory; a missing one is refused.
    type_into(
        &mut platform,
        "r/tool/local-directory",
        &elsewhere.path().display().to_string(),
    )
    .unwrap();
    execute(&mut platform, COMMAND_RUN).unwrap();
    finish(&mut platform);
    assert_eq!(
        lines(&platform)[3],
        elsewhere
            .path()
            .canonicalize()
            .unwrap()
            .display()
            .to_string()
    );
    assert_eq!(
        type_into(&mut platform, "r/tool/local-directory", "relative").unwrap_err(),
        "this has to be an absolute path"
    );
    type_into(&mut platform, "r/tool/local-directory", "").unwrap();
    fs::remove_dir(directory.path().join("work")).unwrap();
    let mark = platform.shell().trace().last_seq();
    let error = refusal(&mut platform, COMMAND_RUN);
    assert!(
        (platform.shell().trace().since(mark).iter()).all(|event| event.kind != "task.started"),
        "nothing runs with an invalid run configuration"
    );
    assert_eq!(
        error,
        format!(
            "run configuration `tool`: working directory {} does not exist",
            root.join("work").display()
        )
    );
    type_into(&mut platform, "r/tool/directory", "").unwrap();

    // A run configuration of a test runs it as a test, with its arguments.
    choose(&mut platform, "r/tool/target", 1).unwrap();
    type_into(&mut platform, "r/tool/name", "checks").unwrap();
    choose(&mut platform, "r/checks/build", 0).unwrap();
    execute(&mut platform, COMMAND_RUN).unwrap();
    finish(&mut platform);
    assert_eq!(
        lines(&platform)[1],
        "> A=1 SECRET=<value on this machine> /bin/sh test.sh target-check --x 'y z'"
    );
    assert_eq!(
        platform.shell().active_view(ViewLocation::Bottom),
        Some(&ViewId::literal(VIEW_TESTS))
    );
    // A rerun keeps the run configuration.
    let command_line = lines(&platform)[1].clone();
    execute(&mut platform, COMMAND_RERUN_TESTS).unwrap();
    finish(&mut platform);
    assert_eq!(lines(&platform)[1], command_line);

    // Duplicates and deletion; the default runs the selected target again.
    press(&mut platform, "r/checks", "duplicate").unwrap();
    press(&mut platform, "r/checks copy", "delete").unwrap();
    press(&mut platform, "selected-target", "use").unwrap();
    assert_eq!(
        platform.shell().status(),
        "Run configuration follows the selection: core (demo)"
    );
    workspace(&platform)
        .set_scope(Scope::Unit("core".into()))
        .unwrap();
    execute(&mut platform, COMMAND_RUN).unwrap();
    finish(&mut platform);
    assert_eq!(lines(&platform)[1], "> /bin/sh run.sh unit-core");
    for (item, error) in [
        ("r/checks/target", "the target no longer exists"),
        ("r/checks/build", "the build configuration no longer exists"),
    ] {
        assert_eq!(choose(&mut platform, item, 9).unwrap_err(), error, "{item}");
    }
    choose(&mut platform, "r/checks/build", 2).unwrap();
    assert_eq!(
        press(&mut platform, "b/SLOW", "delete").unwrap_err(),
        "run configuration checks uses SLOW"
    );
    type_into(&mut platform, "b/SLOW/name", "Slowest").unwrap();
    written(&mut platform, directory.path(), |text| {
        text.contains("build = \"Slowest\"")
    });
    create(&mut platform, "new-run", "second");
    assert_eq!(
        type_into(&mut platform, "r/second/name", "checks").unwrap_err(),
        "a run configuration is already named checks"
    );
    press(&mut platform, "r/second", "use").unwrap();
    press(&mut platform, "r/second", "delete").unwrap();
    assert_eq!(
        choices(&platform, COMMAND_SELECT_RUN)[0],
        ("Selection: core (demo)".to_owned(), true)
    );
}

#[test]
fn configurations_are_not_written_while_git_or_a_rename_has_their_file() {
    use retrowork_projects::{COMMAND_RENAME_FILE, config::CONFIG_PATH};

    let directory = project("echo ok\n");
    let root = directory.path().canonicalize().unwrap();
    let path = root.join(CONFIG_PATH);
    map_sources(&root, &[".retrowork"]);
    let files = Guarded::disk();
    let mut platform = built(Platform::builder().files(Arc::new(files.clone())));
    open(&mut platform, &root);
    create(&mut platform, "new-run", "Named");
    let indexed = written(&mut platform, &root, |text| {
        text.contains("name = \"Named\"")
    });
    for args in [
        "init -q",
        &format!("add -- {CONFIG_PATH}"),
        "-c user.name=Fixture -c user.email=fixture@example.invalid commit -q --no-gpg-sign -m Base",
    ] {
        let result = std::process::Command::new("git")
            .args(args.split(' '))
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    }
    fs::write(&path, format!("# Local edit\n{indexed}")).unwrap();

    let changes = view("git.changes");
    let unstaged = |platform: &Platform| {
        let ViewContent::Tree(tree) = platform
            .view_content(&ViewId::literal("git.changes"))
            .unwrap()
        else {
            panic!("Changes must be a tree");
        };
        tree.roots
            .into_iter()
            .flat_map(|repo| repo.children)
            .find(|file| file.display_label() == format!("{CONFIG_PATH} [Modified]"))
            .filter(|file| file.check == Some(retrowork_platform::changes::Staged::No))
            .map(|file| file.id)
    };
    settle(&mut platform, "the config appears in Git Changes", |p| {
        unstaged(p).is_some()
    });
    let row = unstaged(&platform).unwrap();
    platform
        .view_event(&changes, ViewEvent::TreeSelect(row))
        .unwrap();

    let projects = view(VIEW_TREE);
    let config_row = "p1/file:.retrowork/project.toml";
    if !tree(&platform)
        .visible()
        .iter()
        .any(|(_, node)| node.id == config_row)
    {
        platform
            .view_event(
                &projects,
                ViewEvent::TreeToggle("p1/file:.retrowork".into()),
            )
            .unwrap();
        settle(&mut platform, "the config appears in Projects", |p| {
            tree(p)
                .visible()
                .iter()
                .any(|(_, node)| node.id == config_row)
        });
    }
    platform
        .view_event(&projects, ViewEvent::TreeSelect(config_row.into()))
        .unwrap();
    let renamed = path.with_file_name("renamed.toml");
    let rename = |platform: &mut Platform| {
        platform.execute(
            &command(COMMAND_RENAME_FILE),
            Some(&serde_json::json!({
                "source": path,
                "name": "renamed.toml",
            })),
        )
    };

    let ask_discard = |platform: &mut Platform| {
        execute(platform, "git.discard-file").unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(question) = platform.shell_mut().take_confirmation() {
                break question;
            }
            assert!(Instant::now() < deadline, "{}", platform.shell().status());
            platform.wait(Duration::from_millis(50));
            platform.pump();
        }
    };
    let question = ask_discard(&mut platform);
    platform.answer_confirmation(&question, true);
    let error = type_into(&mut platform, "r/Named/arguments", "during-discard").unwrap_err();
    assert!(error.contains("A workspace edit is in progress"), "{error}");
    settle(&mut platform, "Git discard finishes", |p| {
        p.shell().status() == "Discarded file changes"
    });
    assert_eq!(shared_file(&root), indexed);

    let from = path.clone();
    let moving = files.pause(move |access, path| access == Access::Change && path == from);
    rename(&mut platform).unwrap();
    settle(&mut platform, "the file is about to move", |_| {
        moving.has_come()
    });
    let error = type_into(&mut platform, "r/Named/arguments", "later").unwrap_err();
    assert!(error.contains("A workspace edit is in progress"), "{error}");
    drop(moving);
    settle(&mut platform, "the rename completes", |p| {
        tree(p).selected.as_deref() == Some("p1/file:.retrowork/renamed.toml")
    });
    assert!(!path.exists());
    assert_eq!(fs::read_to_string(renamed).unwrap(), indexed);
}

/// What Build, Run and Test would start, as their controls describe it.
fn descriptions(platform: &Platform) -> [String; 3] {
    [COMMAND_BUILD, COMMAND_RUN, COMMAND_TEST]
        .map(|id| platform.command_description(&command(id)).unwrap())
}

#[test]
fn the_run_selector_names_project_and_target_and_marks_what_cannot_run() {
    let directory = project("echo ok\n");
    let mut platform = platform();
    open(&mut platform, directory.path());
    let run_choices = |platform: &Platform| {
        (platform
            .command_choices(&command(COMMAND_SELECT_RUN))
            .unwrap()
            .into_iter())
        .map(|choice| (choice.label, choice.unavailable))
        .collect::<Vec<_>>()
    };
    assert_eq!(
        run_choices(&platform),
        [("Selection: demo".to_owned(), None)]
    );
    assert_eq!(
        descriptions(&platform),
        [
            "Build demo with FAST",
            "Run demo with FAST",
            "Test demo with FAST"
        ]
    );

    workspace(&platform)
        .set_scope(Scope::Target {
            unit: "core".into(),
            target: "lib:core".into(),
        })
        .unwrap();
    assert_eq!(
        run_choices(&platform),
        [(
            "Selection: lib core (demo)".to_owned(),
            Some("core cannot run".to_owned())
        )]
    );
    assert_eq!(
        platform.command_disabled_reason(&command(COMMAND_RUN), None),
        Some("core cannot run".to_owned())
    );
    assert_eq!(descriptions(&platform)[1], "Run lib core (demo) with FAST");

    // A run configuration, here named after the project, names itself and its
    // target; Build and Test keep to the selection.
    create(&mut platform, "new-run", "demo");
    press(&mut platform, "r/demo", "use").unwrap();
    assert_eq!(
        run_choices(&platform),
        [
            (
                "Selection: lib core (demo)".to_owned(),
                Some("core cannot run".to_owned())
            ),
            ("demo".to_owned(), None)
        ]
    );
    assert_eq!(
        descriptions(&platform),
        [
            "Build lib core (demo) with FAST",
            "Run demo: bin tool (demo) with FAST",
            "Test lib core (demo) with FAST"
        ]
    );
    choose(&mut platform, "r/demo/build", 2).unwrap();
    assert_eq!(
        descriptions(&platform)[1],
        "Run demo: bin tool (demo) with SLOW"
    );
    workspace(&platform).set_scope(Scope::Project).unwrap();
    assert_eq!(
        run_choices(&platform),
        [
            ("Selection: demo".to_owned(), None),
            ("demo".to_owned(), None)
        ]
    );
}

#[test]
fn run_refuses_a_missing_named_selection_until_the_user_chooses() {
    let directory = project("echo ok\n");
    fs::write(directory.path().join("run.sh"), "echo launched\n").unwrap();
    let mut platform = platform();
    open(&mut platform, directory.path());
    workspace(&platform)
        .set_scope(Scope::Target {
            unit: "core".into(),
            target: "bin:tool".into(),
        })
        .unwrap();
    create(&mut platform, "new-run", "Named");
    press(&mut platform, "r/Named", "use").unwrap();
    let named = written(&mut platform, directory.path(), |text| {
        text.contains("name = \"Named\"")
    });
    let renamed = named.replace("name = \"Named\"", "name = \"Renamed\"");
    edit_shared(&mut platform, directory.path(), renamed);

    let mark = platform.shell().trace().last_seq();
    let error = execute(&mut platform, COMMAND_RUN).unwrap_err().to_string();
    assert!(
        error.contains("Run configuration `Named` is missing"),
        "{error}"
    );
    assert!(!task_started_since(&platform, mark));
    assert_eq!(
        choices(&platform, COMMAND_SELECT_RUN)[0],
        ("Selection: bin tool (demo)".into(), false)
    );

    press(&mut platform, "selected-target", "use").unwrap();
    execute(&mut platform, COMMAND_RUN).unwrap();
    finish(&mut platform);
    assert!(task_started_since(&platform, mark));
}

#[test]
fn hand_edited_files_with_errors_keep_the_last_valid_configurations() {
    let directory = project("echo \"building $*\"\n");
    let (mut platform, changes) = platform_with_local_state(tempfile::tempdir().unwrap().path());
    open(&mut platform, directory.path());
    let path = directory.path().join(".retrowork/project.toml");
    let valid = fs::read_to_string(&path).unwrap();
    let edited = |text: &str| format!("{valid}{text}");

    // Nobody has told the window yet when the build is asked for.
    let warp = edited("\n[[build]]\nname = \"WARP\"\nspeed = \"warp\"\n");
    replace_shared(directory.path(), &warp);
    let mark = platform.shell().trace().last_seq();
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    // The problem is reported before the task starts with the last valid set.
    let kinds: Vec<String> = (platform.shell().trace().since(mark).into_iter())
        .map(|event| event.kind)
        .filter(|kind| kind.starts_with("configuration.") || kind == "task.started")
        .collect();
    assert_eq!(kinds, ["configuration.invalid", "task.started"]);
    let problem = ".retrowork/project.toml: build configuration `WARP`: unknown speed \"warp\". The last valid configurations stay in effect.";
    assert_eq!(
        lines(&platform)[..3],
        [problem, "Configuration: FAST", "> /bin/sh build.sh project"]
    );
    assert_eq!(
        configurations(&platform).1.problem.as_deref(),
        Some(problem)
    );
    assert_eq!(
        press(&mut platform, "builds", "new-build").unwrap_err(),
        format!("Fix the file first. {problem}")
    );
    // Other kinds of mistakes are named too.
    for (text, reason) in [
        (
            "\n[[build]]\nspeed = \"fast\"\n",
            "a [[build]] table has no `name` string",
        ),
        (
            "\n[[build]]\nname = \"E\"\nspeed = \"fast\"\nenvironment = 3\n",
            "build configuration `E`: `environment` must map names to strings",
        ),
        (
            "\n[[build]]\nname = \"D\"\nspeed = \"fast\"\n[[build]]\nname = \"D\"\nspeed = \"fast\"\n",
            "two build configurations are named `D`",
        ),
        (
            "\n[[run]]\nname = \"r\"\nunit = \"core\"\ntarget = \"lib:core\"\n",
            "run configuration `r`: lib core cannot be launched; choose a binary, an example or a test",
        ),
        (
            "\n[[run]]\nname = \"r\"\nunit = \"core\"\ntarget = \"bin:tool\"\nworking-directory = \"../up\"\n",
            "run configuration `r`: the shared working directory must be relative to the project, without `..`",
        ),
        (
            "\n[[run]]\nname = \"r\"\nunit = \"core\"\ntarget = \"bin:tool\"\nbuild = \"GONE\"\n",
            "run configuration `r`: it uses build configuration `GONE`, which does not exist",
        ),
        (
            "\n[[run]]\nname = \"r\"\nunit = \"core\"\ntarget = \"bin:tool\"\nextra = 1\n",
            "run configuration `r`: unknown field `extra`",
        ),
        (
            "\n[[run]]\nname = \"r\"\nunit = \"core\"\ntarget = \"bin:tool\"\n[[run]]\nname = \"r\"\nunit = \"core\"\ntarget = \"bin:tool\"\n",
            "two run configurations are named `r`",
        ),
        ("\nbroken =", "invalid project configuration"),
    ] {
        edit_shared(&mut platform, directory.path(), edited(text));
        let status = platform.shell().status().to_owned();
        assert!(status.contains(reason), "{reason}: {status}");
    }

    // A fixed file is in effect at once.
    let before = changes.get();
    let turbo = edited("\n[[build]]\nname = \"TURBO\"\nspeed = \"fast\"\n");
    edit_shared(&mut platform, directory.path(), turbo);
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    assert_eq!(lines(&platform)[0], "Configuration: TURBO");
    assert_eq!(changes.get(), before + 1);

    // A project whose file has errors opens with the defaults and says why.
    close(platform);
    fs::write(&path, warp).unwrap();
    let (mut platform, _) = platform_with_local_state(tempfile::tempdir().unwrap().path());
    open(&mut platform, directory.path());
    assert_eq!(
        choices(&platform, COMMAND_SELECT_BUILD),
        [("FAST".to_owned(), true), ("SLOW".to_owned(), false)]
    );
    let text = platform.shell().output().lines();
    assert!(
        text.iter().any(|line| line.text == ".retrowork/project.toml: build configuration `WARP`: unknown speed \"warp\". The default configurations are in effect."),
        "{text:?}"
    );
}

/// A run configuration of a target that the fake project does not always have.
/// It spells out defaults, which a rewrite would leave out.
const FEATURE_RUN: &str = r#"
# Shows the new parser. Ask Kim before you change it.
[[run]] # demo
name = "Feature"   # as in the talk
unit = "core"
target = "bin:feature"
arguments = [
    "--depth", # deep enough
    "3",
]
terminal = false # no input
# FAST cannot show it.
build = "SLOW" # it is large

# What it needs.
[run.environment]
LEVEL = "high" # or low
"#;

#[test]
fn changes_keep_a_run_configuration_whose_target_is_missing() {
    let directory = project("echo ok\n");
    fs::write(directory.path().join("run.sh"), "echo \"running $*\"\n").unwrap();
    let manifest = directory.path().join("fake.project");
    let without = fs::read_to_string(&manifest).unwrap();
    let path = directory.path().join(".retrowork/project.toml");
    let builds = "\n[[build]]\nname = \"FAST\"\nspeed = \"fast\"\n\n[[build]]\nname = \"SLOW\"\nspeed = \"slow\"\n";
    let stable = "\n[[run]]\nname = \"Stable\"\nunit = \"core\"\ntarget = \"bin:tool\"\n";
    let text = shared_file(directory.path());
    fs::write(&path, format!("{text}{builds}{FEATURE_RUN}{stable}")).unwrap();
    let local = tempfile::tempdir().unwrap();
    let (mut platform, _) = platform_with_local_state(local.path());
    open(&mut platform, directory.path());

    // Every kind of change to another configuration leaves its table alone.
    type_into(&mut platform, "b/FAST/environment", "A=1").unwrap();
    type_into(&mut platform, "r/Stable/arguments", "--quick").unwrap();
    type_into(&mut platform, "r/Stable/name", "Steady").unwrap();
    create(&mut platform, "new-run", "Extra");
    press(&mut platform, "r/Steady", "delete").unwrap();
    let text = written(&mut platform, directory.path(), |text| {
        text.contains("name = \"Extra\"") && !text.contains("Steady")
    });
    assert!(text.contains(FEATURE_RUN), "{text}");
    assert!(text.contains("A = \"1\""), "{text}");
    assert!(!text.contains("Stable"), "{text}");

    // The toolbar does not offer it, and the dialog says why.
    let offered = |platform: &Platform| {
        let choices = choices(platform, COMMAND_SELECT_RUN).into_iter();
        choices.skip(1).map(|(name, _)| name).collect::<Vec<_>>()
    };
    assert_eq!(offered(&platform), ["Extra"]);
    let (rows, _) = configurations(&platform);
    assert!(
        rows.contains(&"Feature [target missing]".to_owned()),
        "{rows:?}"
    );
    dialog(&mut platform, ViewEvent::TreeSelect("r/Feature".into())).unwrap();
    let form = configurations(&platform).1;
    let problem = form.problem.unwrap();
    assert!(
        problem.starts_with("The project has no target bin:feature in core now."),
        "{problem}"
    );
    assert!(
        form.actions
            .iter()
            .any(|action| action.id == "use" && !action.enabled)
    );
    assert_eq!(
        press(&mut platform, "r/Feature", "use").unwrap_err(),
        "run configuration `Feature`: the project has no target `bin:feature` in `core`"
    );
    // The build configuration that it uses cannot be deleted under it.
    assert_eq!(
        press(&mut platform, "b/SLOW", "delete").unwrap_err(),
        "run configuration Feature uses SLOW"
    );

    // After a restart the target comes back, and it runs as before.
    close(platform);
    let (mut platform, _) = platform_with_local_state(local.path());
    open(&mut platform, directory.path());
    assert!(shared_file(directory.path()).contains(FEATURE_RUN));
    settle(&mut platform, "the project is watched", |platform| {
        let trace = platform.shell().trace().since(0);
        trace.iter().any(|event| event.kind == "project.refreshed")
    });
    fs::write(&manifest, format!("{without}bin feature\n")).unwrap();
    execute(&mut platform, retrowork_projects::COMMAND_RELOAD).unwrap();
    settle(&mut platform, "the target is back", |platform| {
        offered(platform) == ["Feature", "Extra"]
    });
    select_configuration(&mut platform, COMMAND_SELECT_RUN, "Feature".into()).unwrap();
    execute(&mut platform, COMMAND_RUN).unwrap();
    finish(&mut platform);
    let output = lines(&platform);
    assert_eq!(
        output.last().unwrap(),
        "running target-feature slow --depth 3"
    );

    // It goes again while it is the active one, which Run says.
    fs::write(&manifest, &without).unwrap();
    execute(&mut platform, retrowork_projects::COMMAND_RELOAD).unwrap();
    settle(&mut platform, "the target is gone", |platform| {
        offered(platform) == ["Extra"]
    });
    let (rows, _) = configurations(&platform);
    assert!(
        rows.contains(&"Feature [active, target missing]".to_owned()),
        "{rows:?}"
    );
    let error = refusal(&mut platform, COMMAND_RUN);
    assert!(error.contains("no target `bin:feature`"), "{error}");

    // It can be changed, given another target and deleted meanwhile.
    type_into(&mut platform, "b/SLOW/name", "Slowest").unwrap();
    let renamed = FEATURE_RUN.replace("\"SLOW\"", "\"Slowest\"");
    written(&mut platform, directory.path(), |text| {
        text.contains(&renamed)
    });
    type_into(&mut platform, "r/Feature/arguments", "--depth 4").unwrap();
    press(&mut platform, "r/Feature", "duplicate").unwrap();
    choose(&mut platform, "r/Feature copy/target", 0).unwrap();
    assert_eq!(offered(&platform), ["Extra", "Feature copy"]);
    press(&mut platform, "r/Feature", "delete").unwrap();
    written(&mut platform, directory.path(), |text| {
        !text.contains("bin:feature")
    });
}

const TESTS: &str = r#"
# The tests that everyone runs before a commit.
[[test]]
name = "Commit" # short
units = ["core"]
target = "bin:tool"
arguments = ["--quiet"] # less to read
environment = { LEVEL = "2" }
build = "SLOW"

# Its target is on another branch.
[[test]]
name = "Feature"
units = ["core"]
target = "bin:feature"

[[test]]
name = "Two at once"
units = ["core"]
target = "bin:tool"
module = "tests"
tests = [
    "tests::one", # slow on the old parser
    # Since the outage.
    "tests::two",
]

[test.environment]
LEVEL = "3" # enough to see the queries
AREA = "eu"
"#;

/// A project with [`TESTS`], whose tests tell their arguments and variables.
fn project_with_tests() -> tempfile::TempDir {
    let directory = project("echo ok\n");
    let test = "echo \"PASS $*,$LEVEL,$TOKEN,$(basename \"$PWD\")\"\n";
    fs::write(directory.path().join("test.sh"), test).unwrap();
    let builds = "\n[[build]]\nname = \"FAST\"\nspeed = \"fast\"\n\n[[build]]\nname = \"SLOW\"\nspeed = \"slow\"\n";
    let text = shared_file(directory.path());
    replace_shared(directory.path(), format!("{text}{builds}{TESTS}"));
    directory
}

/// Runs `id` and tells what the only test has printed.
fn tested(platform: &mut Platform, id: &str, args: Option<&serde_json::Value>) -> String {
    platform.execute(&command(id), args).unwrap();
    finish(platform);
    lines(platform).last().unwrap().clone()
}

#[test]
fn test_configurations_are_chosen_edited_and_kept_with_their_comments() {
    let directory = project_with_tests();
    let local = tempfile::tempdir().unwrap();
    let (mut platform, _) = platform_with_local_state(local.path());
    open(&mut platform, directory.path());
    let test = command(COMMAND_TEST);
    let offered = |platform: &Platform| {
        let choices = choices(platform, COMMAND_SELECT_TEST).into_iter();
        choices.map(|(name, _)| name).collect::<Vec<_>>()
    };

    // The selection comes first, and what cannot run is not offered.
    assert_eq!(offered(&platform), ["Selection: demo", "Commit"]);
    let described = |platform: &Platform| platform.command_description(&test).unwrap();
    assert_eq!(described(&platform), "Test demo with FAST");
    assert_eq!(
        tested(&mut platform, COMMAND_TEST, None),
        "PASS project,,,".to_owned() + &folder_name(directory.path())
    );
    let refused = |platform: &mut Platform, name: &str| {
        let refused = select_configuration(platform, COMMAND_SELECT_TEST, name.into());
        refused.unwrap_err().to_string()
    };
    assert_eq!(
        refused(&mut platform, "Feature"),
        "test configuration `Feature`: the project has no target `bin:feature` in `core`"
    );
    assert!(refused(&mut platform, "Two at once").contains("a module and single tests"));

    // The chosen one counts for Test, but not where the user points at something else.
    select_configuration(&mut platform, COMMAND_SELECT_TEST, "Commit".into()).unwrap();
    assert_eq!(platform.shell().status(), "Test configuration: Commit");
    type_into(&mut platform, "t/Commit/local-environment", "TOKEN=secret").unwrap();
    assert_eq!(
        described(&platform),
        "Test Commit: bin tool (demo) with SLOW"
    );
    let commit =
        "PASS target-tool slow --quiet,2,secret,".to_owned() + &folder_name(directory.path());
    assert_eq!(tested(&mut platform, COMMAND_TEST, None), commit);
    assert_eq!(
        lines(&platform)[0],
        "Configuration: SLOW (test configuration Commit)"
    );
    assert!(!lines(&platform)[1].contains("secret"));
    let selection = serde_json::json!({ "selection": true });
    let pointed = tested(&mut platform, COMMAND_TEST, Some(&selection));
    assert!(pointed.starts_with("PASS project,,,"), "{pointed}");
    assert_eq!(descriptions(&platform)[1], "Run demo with FAST");

    // It is still chosen after a restart.
    close(platform);
    let (mut platform, _) = platform_with_local_state(local.path());
    open(&mut platform, directory.path());
    assert_eq!(tested(&mut platform, COMMAND_TEST, None), commit);

    // The dialog lists all of them and says why some cannot run.
    execute(&mut platform, COMMAND_EDIT_CONFIGURATIONS).unwrap();
    let (rows, _) = configurations(&platform);
    assert_eq!(
        rows[5..],
        [
            "Test Configurations",
            "Selected Tests",
            "Commit [active]",
            "Feature [cannot run now]",
            "Two at once [cannot run now]",
        ]
    );
    dialog(&mut platform, ViewEvent::TreeSelect("t/Feature".into())).unwrap();
    assert_eq!(
        configurations(&platform).1.problem.unwrap(),
        "This cannot run now: the project has no target `bin:feature` in `core`. The \
         configuration is kept."
    );
    assert_eq!(
        press(&mut platform, "b/SLOW", "delete").unwrap_err(),
        "test configuration Commit uses SLOW"
    );

    // A change leaves everything else in the file as it was.
    type_into(&mut platform, "t/Commit/arguments", "--loud").unwrap();
    type_into(&mut platform, "t/Commit/module", "tests").unwrap();
    type_into(&mut platform, "b/SLOW/name", "Slowest").unwrap();
    let changed = TESTS
        .replace("[\"--quiet\"]", "[\"--loud\"]")
        .replace("\"SLOW\"", "\"Slowest\"");
    let (above, below) = changed.split_once("\n# Its").unwrap();
    let text = written(&mut platform, directory.path(), |text| {
        text.contains("Slowest") && text.contains("module = \"tests\"\n")
    });
    assert!(text.contains(above), "{text}");
    assert!(text.contains(&format!("\n# Its{below}")), "{text}");
    assert!(!text.contains("secret"), "{text}");

    // So does a change of one entry in a list or among the variables.
    type_into(
        &mut platform,
        "t/Two at once/tests",
        "tests::one tests::two tests::three",
    )
    .unwrap();
    type_into(
        &mut platform,
        "t/Two at once/environment",
        "LEVEL=3 AREA=us",
    )
    .unwrap();
    let below = below
        .replace(
            "    \"tests::two\",\n",
            "    \"tests::two\",\n    \"tests::three\",\n",
        )
        .replace("\"eu\"", "\"us\"");
    let text = written(&mut platform, directory.path(), |text| {
        text.contains("three") && text.contains("us")
    });
    assert!(text.contains(&format!("\n# Its{below}")), "{text}");
    type_into(
        &mut platform,
        "t/Two at once/tests",
        "tests::one tests::three",
    )
    .unwrap();
    let below = below.replace("    # Since the outage.\n    \"tests::two\",\n", "");
    let text = written(&mut platform, directory.path(), |text| {
        !text.contains("::two")
    });
    assert!(text.contains(&format!("\n# Its{below}")), "{text}");

    // Another target has other modules, and all targets have none.
    choose(&mut platform, "t/Commit/target", 2).unwrap();
    assert_eq!(
        text_or_none(&mut platform, "t/Commit/module"),
        Some(String::new())
    );
    choose(&mut platform, "t/Commit/target", 0).unwrap();
    assert_eq!(text_or_none(&mut platform, "t/Commit/module"), None);
    choose(&mut platform, "t/Commit/units", 0).unwrap();
    assert_eq!(described(&platform), "Test Commit: demo with Slowest");

    // A new one has what is selected in Projects.
    let core = "p1/target:core:lib:core";
    let select = ViewEvent::TreeSelect(core.into());
    platform.view_event(&view(VIEW_TREE), select).unwrap();
    create(&mut platform, "new-test", "Mine");
    press(&mut platform, "t/Mine", "use").unwrap();
    assert_eq!(described(&platform), "Test Mine: lib core (demo) with FAST");
    press(&mut platform, "t/Mine", "duplicate").unwrap();
    type_into(&mut platform, "t/Mine/name", "Ours").unwrap();
    assert_eq!(offered(&platform)[1..], ["Commit", "Ours", "Mine copy"]);
    assert!(described(&platform).starts_with("Test Ours: "));
    press(&mut platform, "selected-tests", "use").unwrap();
    assert_eq!(described(&platform), "Test lib core (demo) with FAST");
}

fn folder_name(directory: &Path) -> String {
    directory
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

/// The text of a field, if the form has it now.
fn text_or_none(platform: &mut Platform, item: &str) -> Option<String> {
    let (row, field) = row_and_field(item);
    dialog(platform, ViewEvent::TreeSelect(row.into())).unwrap();
    let sections = configurations(platform).1.sections.into_iter();
    let mut fields = sections.flat_map(|section| section.fields);
    match fields.find(|shown| shown.id == field)?.value {
        FieldValue::Text { text, .. } => Some(text),
        other => panic!("{item} is no text: {other:?}"),
    }
}

#[test]
fn test_refuses_a_chosen_configuration_that_is_gone_until_the_user_chooses() {
    let directory = project_with_tests();
    let (mut platform, _) = platform_with_local_state(tempfile::tempdir().unwrap().path());
    open(&mut platform, directory.path());
    select_configuration(&mut platform, COMMAND_SELECT_TEST, "Commit".into()).unwrap();
    let text = shared_file(directory.path());
    let mark = platform.shell().trace().last_seq();
    let renamed = text.replace("\"Commit\"", "\"Committed\"");
    edit_shared(&mut platform, directory.path(), renamed);
    assert_eq!(
        refusal(&mut platform, COMMAND_TEST),
        "Test configuration `Commit` is missing. Choose a test configuration."
    );
    // A target that is gone is no reason to run something else, either.
    let gone = text.replace("bin:tool", "bin:gone");
    edit_shared(&mut platform, directory.path(), gone);
    let error = refusal(&mut platform, COMMAND_TEST);
    assert!(error.contains("no target `bin:gone`"), "{error}");
    assert!(!task_started_since(&platform, mark));
    // One target can run tests by name in several goes.
    let named = text.replace("module = \"tests\"\n", "");
    edit_shared(&mut platform, directory.path(), named);
    select_configuration(&mut platform, COMMAND_SELECT_TEST, "Two at once".into()).unwrap();
    tested(&mut platform, COMMAND_TEST, None);
    let printed = lines(&platform);
    assert!(
        (printed.iter()).any(|line| line.starts_with("PASS target-tool tests::one tests::two,")),
        "{printed:?}"
    );
    select_configuration(&mut platform, COMMAND_SELECT_TEST, serde_json::Value::Null).unwrap();
    let tested = tested(&mut platform, COMMAND_TEST, None);
    assert!(tested.starts_with("PASS project,"), "{tested}");

    // A table with a word that nobody knows is a mistake in the file.
    let mistaken = text.replace("target = \"bin:tool\"", "targets = \"bin:tool\"");
    edit_shared(&mut platform, directory.path(), mistaken);
    let status = platform.shell().status();
    assert!(
        status.contains("test configuration `Commit`: ") && status.contains("targets"),
        "{status}"
    );
}

#[test]
fn the_run_in_test_results_is_saved_as_a_configuration() {
    let directory = project_with_tests();
    let root = directory.path().canonicalize().unwrap();
    fs::create_dir(root.join("data")).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let elsewhere = elsewhere.path().canonicalize().unwrap();
    let (mut platform, _) = platform_with_local_state(tempfile::tempdir().unwrap().path());
    open(&mut platform, &root);
    let disabled = platform.command_disabled_reason(&command(COMMAND_SAVE_TESTS), None);
    assert_eq!(disabled.unwrap(), "no tests have run in this project yet");
    let save = |platform: &mut Platform, name: &str| {
        execute(platform, COMMAND_SAVE_TESTS).unwrap();
        let question = asked_name(platform);
        platform.answer_name(question.clone(), name.into());
        question
    };

    // What this computer adds to the run stays on it.
    select_configuration(&mut platform, COMMAND_SELECT_TEST, "Commit".into()).unwrap();
    type_into(&mut platform, "t/Commit/local-environment", "TOKEN=secret").unwrap();
    type_into(&mut platform, "t/Commit/directory", "data").unwrap();
    let printed = tested(&mut platform, COMMAND_TEST, None);
    assert_eq!(printed, "PASS target-tool slow --quiet,2,secret,data");
    // The run counts, and not what the configuration has become since.
    type_into(&mut platform, "t/Commit/arguments", "--loud").unwrap();
    type_into(&mut platform, "t/Commit/local-environment", "TOKEN=other").unwrap();
    let question = save(&mut platform, "Mine");
    assert_eq!(question.name, "Commit 2");
    assert_eq!(
        question.detail,
        "Test Commit: bin tool (demo) with SLOW. Kept in .retrowork/project.toml, for everyone \
         who works on the project."
    );
    let text = written(&mut platform, &root, |text| text.contains("\"Mine\""));
    let table = "[[test]]\nname = \"Mine\"\nunits = [\"core\"]\ntarget = \"bin:tool\"\n\
                 arguments = [\"--quiet\"]\nworking-directory = \"data\"\nbuild = \"SLOW\"\n";
    let table = toml::from_str::<toml::Table>(table).unwrap()["test"][0].clone();
    let saved = toml::from_str::<toml::Table>(&text).unwrap()["test"][3].clone();
    let mut expected = table.as_table().unwrap().clone();
    expected.insert(
        "environment".into(),
        toml::from_str::<toml::Table>("LEVEL = \"2\"")
            .unwrap()
            .into(),
    );
    assert_eq!(saved, expected.into());
    assert!(!text.contains("secret"), "{text}");
    select_configuration(&mut platform, COMMAND_SELECT_TEST, "Mine".into()).unwrap();
    assert_eq!(tested(&mut platform, COMMAND_TEST, None), printed);

    // So does a folder of this computer.
    let folder = elsewhere.display().to_string();
    type_into(&mut platform, "t/Mine/local-directory", &folder).unwrap();
    let printed = tested(&mut platform, COMMAND_TEST, None);
    assert!(printed.ends_with(&folder_name(&elsewhere)), "{printed}");
    save(&mut platform, "Elsewhere");
    let text = written(&mut platform, &root, |text| text.contains("Elsewhere"));
    assert!(!text.contains(&folder), "{text}");
    select_configuration(&mut platform, COMMAND_SELECT_TEST, "Elsewhere".into()).unwrap();
    assert_eq!(tested(&mut platform, COMMAND_TEST, None), printed);

    // A name that is taken is asked for once more.
    save(&mut platform, "Commit");
    let again = asked_name(&mut platform);
    assert_eq!(
        again.problem.as_deref(),
        Some("a test configuration is already named Commit")
    );

    // A module is listed again whenever it runs.
    fs::write(
        root.join("list.sh"),
        "echo 'tests::one: test'; echo 'other::two: test'\n",
    )
    .unwrap();
    let argument = serde_json::json!({ "directory": root });
    tested(&mut platform, "test.test-module", Some(&argument));
    save(&mut platform, "Module");
    written(&mut platform, &root, |text| {
        text.contains("name = \"Module\"") && text.contains("module = \"tests\"")
    });
    fs::write(
        root.join("list.sh"),
        "echo 'tests::one: test'; echo 'tests::new: test'\n",
    )
    .unwrap();
    select_configuration(&mut platform, COMMAND_SELECT_TEST, "Module".into()).unwrap();
    let printed = tested(&mut platform, COMMAND_TEST, None);
    assert!(
        printed.starts_with("PASS target-tool tests::new tests::one,"),
        "{printed}"
    );
}

/// What another program did to the shared file just before stays, and so does the
/// change that the user made without having seen it.
#[test]
fn a_change_goes_into_the_file_as_another_program_has_left_it() {
    let directory = project("echo ok\n");
    let (mut platform, _) = platform_with_local_state(tempfile::tempdir().unwrap().path());
    open(&mut platform, directory.path());
    create(&mut platform, "new-run", "Named");
    type_into(&mut platform, "r/Named/arguments", "--old").unwrap();
    type_into(&mut platform, "r/Named/environment", "A=1").unwrap();
    let ours = written(&mut platform, directory.path(), |text| {
        text.contains("A = \"1\"")
    });
    let theirs = ours.replace("{ A = \"1\" }", "{ A = \"2\" } # for the demo");
    replace_shared(directory.path(), theirs);

    type_into(&mut platform, "r/Named/arguments", "--mine").unwrap();
    assert_eq!(text(&mut platform, "r/Named/arguments"), "--mine");
    let both = written(&mut platform, directory.path(), |text| {
        text.contains("--mine")
    });
    assert!(both.contains("{ A = \"2\" } # for the demo"), "{both}");
    settle(&mut platform, "the dialog shows both", |platform| {
        let form = configurations(platform).1;
        let fields = form.sections.iter().flat_map(|section| &section.fields);
        let texts: Vec<_> = fields
            .filter_map(|field| match &field.value {
                FieldValue::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        texts.contains(&"A=2") && texts.contains(&"--mine")
    });
}

/// The window can know an older file than the disk has when the user asks for a launch.
#[test]
fn a_launch_does_not_start_with_an_outdated_configuration() {
    let directory = project("echo \"building $*\"\n");
    fs::write(directory.path().join("run.sh"), "echo \"running $*\"\n").unwrap();
    let mut platform = platform();
    open(&mut platform, directory.path());
    let shared = shared_file(directory.path());
    let run = |arguments: &str| {
        format!(
            "{shared}\n[[run]]\nname = \"Tool\"\nunit = \"core\"\ntarget = \"bin:tool\"\narguments = [\"{arguments}\"]\n"
        )
    };
    edit_shared(&mut platform, directory.path(), run("--old"));
    select_configuration(&mut platform, COMMAND_SELECT_RUN, "Tool".into()).unwrap();

    let mark = platform.shell().trace().last_seq();
    replace_shared(directory.path(), run("--new"));
    assert_eq!(
        refusal(&mut platform, COMMAND_RUN),
        "The launch configuration changed; request the action again"
    );
    assert!(!task_started_since(&platform, mark));
    execute(&mut platform, COMMAND_RUN).unwrap();
    finish(&mut platform);
    assert_eq!(
        lines(&platform).last().unwrap(),
        "running target-tool --new"
    );

    // Another text with the same configuration holds nothing up.
    replace_shared(directory.path(), run("--new") + "# The end\n");
    execute(&mut platform, COMMAND_RUN).unwrap();
    finish(&mut platform);
    assert_eq!(
        lines(&platform).last().unwrap(),
        "running target-tool --new"
    );
}

#[test]
fn local_state_of_another_project_or_in_another_format_is_not_used() {
    let directory = project("echo ok\n");
    let local = tempfile::tempdir().unwrap();
    let (mut platform, _) = platform_with_local_state(local.path());
    open(&mut platform, directory.path());
    select_configuration(&mut platform, COMMAND_SELECT_BUILD, "SLOW".into()).unwrap();
    close(platform);
    let file = fs::read_dir(local.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    for (text, problem) in [
        (
            "root = \"/another\"\nactive-build = \"SLOW\"\n",
            "belongs to another project",
        ),
        ("unknown = 1\n", "is invalid"),
    ] {
        fs::write(&file, text).unwrap();
        let (mut platform, _) = platform_with_local_state(local.path());
        open(&mut platform, directory.path());
        assert_eq!(
            choices(&platform, COMMAND_SELECT_BUILD)[0],
            ("FAST".to_owned(), true)
        );
        let output = platform.shell().output().lines();
        assert!(
            output.iter().any(|line| line.text.contains(problem)),
            "{output:?}"
        );
    }
    // Without a local folder the choice lasts only for the session.
    let mut platform = self::platform();
    open(&mut platform, directory.path());
    select_configuration(&mut platform, COMMAND_SELECT_BUILD, "SLOW".into()).unwrap();
    assert_eq!(
        workspace(&platform).build_configuration().unwrap().name,
        "SLOW"
    );
}

#[test]
fn plain_folders_have_no_configurations() {
    let directory = tempfile::tempdir().unwrap();
    let mut platform = platform();
    platform
        .execute(
            &command(COMMAND_OPEN),
            Some(&serde_json::json!({"directory": directory.path()})),
        )
        .unwrap();
    settle(&mut platform, "the folder is open", |platform| {
        workspace(platform).project().is_some()
    });
    let name = workspace(&platform).project().unwrap().name.clone();
    for id in [
        COMMAND_SELECT_BUILD,
        COMMAND_SELECT_RUN,
        COMMAND_EDIT_CONFIGURATIONS,
    ] {
        assert_eq!(
            platform
                .command_disabled_reason(&command(id), None)
                .unwrap(),
            format!("{name} has no build configurations")
        );
    }
    let content = platform.view_content(&ViewId::literal(VIEW_CONFIGURATIONS));
    assert!(matches!(content, Some(ViewContent::Tree(tree)) if tree.roots.is_empty()));
    assert!(workspace(&platform).build_configuration().is_none());
}

/// Makes `folder` read-only or writable again.
fn set_writable(folder: &Path, writable: bool) {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = if writable { 0o755 } else { 0o555 };
    fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_change_that_cannot_be_stored_is_told_and_taken_back() {
    let directory = project("echo ok\n");
    let local = tempfile::tempdir().unwrap();
    let (mut platform, told) = platform_with_local_state(local.path());
    open(&mut platform, directory.path());
    let state = || -> Option<String> {
        let entry = fs::read_dir(local.path()).unwrap().next()?;
        Some(fs::read_to_string(entry.unwrap().path()).unwrap())
    };
    let has_state = |text: &str| state().is_some_and(|state| state.contains(text));
    let active = |platform: &Platform| workspace(platform).build_configuration().unwrap().name;
    let failed = |platform: &mut Platform, reason: &str| {
        settle(platform, reason, |platform| {
            platform.shell().status().contains(reason)
        });
    };

    // What this computer keeps counts for the session at least.
    set_writable(local.path(), false);
    select_configuration(&mut platform, COMMAND_SELECT_BUILD, "SLOW".into()).unwrap();
    failed(
        &mut platform,
        "The choices for this computer count only until RetroWork closes",
    );
    set_writable(local.path(), true);
    assert_eq!((active(&platform).as_str(), state()), ("SLOW", None));
    execute(&mut platform, COMMAND_CLOSE).unwrap();
    assert!(workspace(&platform).project().is_none());
    open(&mut platform, directory.path());
    assert_eq!((active(&platform).as_str(), state()), ("SLOW", None));
    select_configuration(&mut platform, COMMAND_SELECT_BUILD, "SLOW".into()).unwrap();
    settle(&mut platform, "the choice is kept", |_| {
        has_state("active-build = \"SLOW\"")
    });

    // Another name for the active configuration changes both files. When the shared
    // one cannot be written, both are as before.
    let before = shared_file(directory.path());
    let folder = directory.path().join(".retrowork");
    set_writable(&folder, false);
    type_into(&mut platform, "b/SLOW/name", "Slowest").unwrap();
    assert_eq!(active(&platform), "Slowest");
    let told_before = told.get();
    failed(&mut platform, "Cannot change");
    assert!(told.get() > told_before, "the others hear that it is back");
    assert_eq!(shared_file(directory.path()), before);
    assert_eq!(active(&platform), "SLOW");
    let (rows, _) = configurations(&platform);
    assert!(rows.contains(&"SLOW [active]".to_owned()), "{rows:?}");
    settle(&mut platform, "the choice is as before", |_| {
        has_state("active-build = \"SLOW\"")
    });
    // What the user has chosen since then stays.
    type_into(&mut platform, "b/SLOW/name", "Slowest").unwrap();
    select_configuration(&mut platform, COMMAND_SELECT_BUILD, "FAST".into()).unwrap();
    failed(&mut platform, "Cannot change");
    assert_eq!(active(&platform), "FAST");
    select_configuration(&mut platform, COMMAND_SELECT_BUILD, "SLOW".into()).unwrap();
    set_writable(&folder, true);

    // With both writable again the same change works and lasts.
    type_into(&mut platform, "b/SLOW/name", "Slowest").unwrap();
    assert_eq!(active(&platform), "Slowest");
    close(platform);
    assert!(shared_file(directory.path()).contains("name = \"Slowest\""));
    assert!(has_state("active-build = \"Slowest\""), "{:?}", state());
}

#[test]
fn the_active_project_provides_the_project_settings_file() {
    use retrowork_platform::{SettingSource, settings::PROJECT_SETTINGS_FILE};
    let first = project("echo first");
    let second = project("echo second");
    let mut platform = platform();
    let project_file = |platform: &Platform| platform.settings().file(SettingSource::Project);
    assert_eq!(project_file(&platform), None);
    open(&mut platform, first.path());
    let first_file = workspace(&platform)
        .project()
        .unwrap()
        .root
        .join(PROJECT_SETTINGS_FILE);
    assert_eq!(project_file(&platform), Some(first_file.clone()));
    open(&mut platform, second.path());
    let second_file = workspace(&platform)
        .project()
        .unwrap()
        .root
        .join(PROJECT_SETTINGS_FILE);
    assert_eq!(project_file(&platform), Some(second_file.clone()));

    // Selecting an item of the other project makes it the active one.
    platform
        .view_event(&view(VIEW_TREE), ViewEvent::TreeSelect("p1/project".into()))
        .unwrap();
    assert_eq!(project_file(&platform), Some(first_file.clone()));
    platform
        .view_event(&view(VIEW_TREE), ViewEvent::TreeToggle("p2/project".into()))
        .unwrap();
    assert_eq!(project_file(&platform), Some(second_file));

    // Opening a project that is already open activates it.
    open(&mut platform, first.path());
    assert_eq!(project_file(&platform), Some(first_file.clone()));

    execute(&mut platform, COMMAND_CLOSE).unwrap();
    execute(&mut platform, COMMAND_CLOSE).unwrap();
    assert_eq!(project_file(&platform), None);
}

/// An application whose state, recent projects included, lives in `state`.
/// An `empty` one starts without the last session's projects.
fn restarted(state: &Path, empty: bool) -> Platform {
    let mut builder = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::default())
        .module(FakeModule)
        .state_file(state.join("state.json"));
    if empty {
        builder = builder.start_empty();
    }
    let mut platform = builder.build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    settle(&mut platform, "the last session is reopened", |platform| {
        !workspace(platform).is_discovering()
    });
    platform
}

fn roots(platform: &Platform) -> Vec<PathBuf> {
    workspace(platform)
        .open_projects()
        .into_iter()
        .map(|project| project.root)
        .collect()
}

fn output_lines(platform: &Platform) -> Vec<String> {
    let lines = platform.shell().output().lines();
    lines.iter().map(|line| line.text.clone()).collect()
}

fn canonical(directory: &tempfile::TempDir) -> PathBuf {
    directory.path().canonicalize().unwrap()
}

fn open_recent(platform: &mut Platform, directory: &Path) {
    platform
        .execute(
            &command(retrowork_projects::COMMAND_OPEN_RECENT),
            Some(&serde_json::json!({ "directory": directory })),
        )
        .unwrap();
    settle(platform, "the recent project is open", |platform| {
        !workspace(platform).is_discovering()
    });
}

#[test]
fn open_projects_their_selection_and_the_active_one_come_back_after_a_restart() {
    let first = project("echo first\n");
    let second = project("echo second\n");
    let state = tempfile::tempdir().unwrap();
    let configuration = first.path().join(".retrowork/project.toml");
    let written = fs::read(&configuration).unwrap();
    {
        let mut platform = restarted(state.path(), false);
        open(&mut platform, first.path());
        open(&mut platform, second.path());
        view_select(&mut platform, "p2/unit:core");
        view_select(&mut platform, "p1/target:core:bin:tool");
    }

    let platform = restarted(state.path(), false);
    assert_eq!(roots(&platform), [canonical(&first), canonical(&second)]);
    let projects = workspace(&platform);
    assert_eq!(projects.project().unwrap().root, canonical(&first));
    assert_eq!(
        projects.scope(),
        Scope::Target {
            unit: "core".into(),
            target: "bin:tool".into()
        }
    );
    assert_eq!(
        tree(&platform).selected.as_deref(),
        Some("p1/target:core:bin:tool")
    );
    assert_eq!(platform.shell().status(), "Restored 2 projects");
    assert_eq!(
        projects.recent_projects(),
        [canonical(&second), canonical(&first)],
        "reopening does not reorder the recent projects"
    );
    drop((projects, platform));
    assert_eq!(
        fs::read(&configuration).unwrap(),
        written,
        "restoring never writes the project's configuration"
    );

    // The other project's selection was kept too.
    let mut platform = restarted(state.path(), false);
    view_select(&mut platform, "p2/project");
    assert_eq!(tree(&platform).selected.as_deref(), Some("p2/project"));
    drop(platform);
    let platform = restarted(state.path(), false);
    assert_eq!(
        workspace(&platform).project().unwrap().root,
        canonical(&second)
    );
}

#[test]
fn projects_that_are_gone_or_unconfigured_are_skipped_and_named_without_importing() {
    let kept = project("echo kept\n");
    let removed = project("echo removed\n");
    let unconfigured = project("echo unconfigured\n");
    let state = tempfile::tempdir().unwrap();
    {
        let mut platform = restarted(state.path(), false);
        for directory in [&kept, &removed, &unconfigured] {
            open(&mut platform, directory.path());
        }
        view_select(&mut platform, "p1/unit:core");
    }
    let removed_root = canonical(&removed);
    let unconfigured_root = canonical(&unconfigured);
    fs::remove_dir_all(&removed_root).unwrap();
    fs::remove_dir_all(unconfigured_root.join(".retrowork")).unwrap();
    let mut file: serde_json::Value =
        serde_json::from_slice(&fs::read(state.path().join("state.json")).unwrap()).unwrap();
    file["modules"][retrowork_projects::MODULE_ID]["open"][0]["selected"] =
        serde_json::json!("unit:gone");
    fs::write(
        state.path().join("state.json"),
        serde_json::to_vec(&file).unwrap(),
    )
    .unwrap();

    let mut platform = restarted(state.path(), false);
    assert_eq!(roots(&platform), [canonical(&kept)]);
    let output = output_lines(&platform);
    for (root, reason) in [
        (&removed_root, "is not a directory"),
        (&unconfigured_root, "has no RetroWork configuration"),
    ] {
        let prefix = format!(
            "Could not reopen project {} from the last session: ",
            root.display()
        );
        assert!(
            output
                .iter()
                .any(|line| line.starts_with(&prefix) && line.contains(reason)),
            "{root:?} {reason}: {output:?}"
        );
    }
    assert!(
        output.iter().any(
            |line| line == "The item `unit:gone` selected in the last session no longer exists"
        )
    );
    assert_eq!(
        platform.shell().status(),
        "Restored 1 project; 2 could not be reopened (see Output)"
    );
    assert!(
        !unconfigured_root.join(".retrowork").exists(),
        "restoring never imports a folder"
    );
    assert!(!removed_root.exists(), "restoring never creates a folder");

    // Choosing a recent project that is gone removes it and says so.
    let recent = workspace(&platform).recent_projects();
    assert_eq!(recent.len(), 3);
    let has_failure = |platform: &Platform, root: &Path| {
        let health = platform.view_content(&ViewId::literal(retrowork_projects::VIEW_HEALTH));
        format!("{health:?}").contains(root.file_name().unwrap().to_str().unwrap())
    };
    for root in [&removed_root, &unconfigured_root] {
        assert!(has_failure(&platform, root));
        open_recent(&mut platform, root);
        assert!(
            !has_failure(&platform, root),
            "nothing is left to try again"
        );
        assert!(
            platform
                .shell()
                .status()
                .contains("it was removed from Recent Projects")
        );
    }
    assert!(output_lines(&platform).iter().any(|line| line
        == &format!(
            "{} is no longer a configured project; it was removed from Recent Projects",
            unconfigured_root.display()
        )));
    assert_eq!(workspace(&platform).recent_projects(), [canonical(&kept)]);
    assert!(!unconfigured_root.join(".retrowork").exists());
}

#[test]
fn recent_projects_are_bounded_reopen_a_closed_project_and_survive_an_empty_start() {
    let directories: Vec<_> = (0..retrowork_projects::MAX_RECENT_PROJECTS + 2)
        .map(|_| project("echo ok\n"))
        .collect();
    let state = tempfile::tempdir().unwrap();
    let mut platform = restarted(state.path(), false);
    assert!(
        platform
            .command_disabled_reason(&command(retrowork_projects::COMMAND_OPEN_RECENT), None)
            .is_some_and(|reason| reason.contains("no project was opened yet"))
    );
    for directory in &directories {
        open(&mut platform, directory.path());
        execute(&mut platform, COMMAND_CLOSE).unwrap();
    }
    let newest: Vec<_> = directories.iter().rev().map(canonical).collect();
    assert_eq!(
        workspace(&platform).recent_projects(),
        newest[..retrowork_projects::MAX_RECENT_PROJECTS]
    );
    let listed = platform
        .command_choices(&command(retrowork_projects::COMMAND_OPEN_RECENT))
        .unwrap();
    assert_eq!(listed.len(), retrowork_projects::MAX_RECENT_PROJECTS);
    assert_eq!(listed[1].label, newest[1].display().to_string());
    assert_eq!(
        listed[1].args,
        serde_json::json!({ "directory": newest[1] })
    );

    open_recent(&mut platform, &newest[1]);
    assert_eq!(roots(&platform), [newest[1].clone()]);
    assert_eq!(workspace(&platform).recent_projects()[0], newest[1]);
    drop(platform);

    let platform = restarted(state.path(), true);
    assert!(roots(&platform).is_empty(), "an empty start opens nothing");
    assert_eq!(workspace(&platform).recent_projects()[0], newest[1]);
    drop(platform);
    let platform = restarted(state.path(), false);
    assert!(
        roots(&platform).is_empty(),
        "the empty session was the last one"
    );
    assert_eq!(workspace(&platform).recent_projects()[0], newest[1]);
}

#[test]
fn stopping_a_restore_leaves_the_rest_closed_and_unreadable_sessions_start_empty() {
    let slow = project("echo slow\n");
    fs::write(
        slow.path().join("discovery.sh"),
        "sleep 30; cat fake.project\n",
    )
    .unwrap();
    let other = project("echo other\n");
    let state = tempfile::tempdir().unwrap();
    let saved = serde_json::json!({
        "schema": 1,
        "modules": { retrowork_projects::MODULE_ID: {
            "open": [{ "root": slow.path() }, { "root": other.path() }],
            "recent": [other.path(), other.path(), slow.path()],
        } },
    });
    fs::write(state.path().join("state.json"), saved.to_string()).unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::default())
        .module(FakeModule)
        .state_file(state.path().join("state.json"))
        .build();
    assert!(
        workspace(&platform).is_discovering(),
        "the first frame does not wait"
    );
    assert_eq!(
        workspace(&platform).recent_projects(),
        [other.path(), slow.path()],
        "duplicates are dropped"
    );
    execute(&mut platform, COMMAND_STOP).unwrap();
    settle(&mut platform, "discovery stopped", |platform| {
        !workspace(platform).is_discovering()
    });
    assert!(roots(&platform).is_empty());
    assert!(
        output_lines(&platform)
            .iter()
            .any(|line| line == "Stopped reopening the last session; 2 projects stay closed")
    );
    drop(platform);

    let saved = serde_json::json!({
        "schema": 1,
        "modules": { retrowork_projects::MODULE_ID: { "open": 7 } },
    });
    fs::write(state.path().join("state.json"), saved.to_string()).unwrap();
    let platform = restarted(state.path(), false);
    assert!(roots(&platform).is_empty());
    assert!(workspace(&platform).recent_projects().is_empty());
}

#[test]
fn the_open_item_command_opens_the_selected_file_and_refuses_folders() {
    let directory = project("echo ok");
    fs::create_dir(directory.path().join("src")).unwrap();
    fs::write(directory.path().join("src/lib.rs"), "pub fn example() {}\n").unwrap();
    let mut platform = platform();
    let open_item = command(COMMAND_OPEN_ITEM);
    assert_eq!(
        platform
            .command_disabled_reason(&open_item, None)
            .as_deref(),
        Some("Select a file in Projects")
    );
    open(&mut platform, directory.path());
    view_select(&mut platform, "p1/file:src");
    assert_eq!(
        platform
            .command_disabled_reason(&open_item, None)
            .as_deref(),
        Some("The selected item is not a file")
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
    view_select(&mut platform, "p1/file:src/lib.rs");
    assert_eq!(platform.command_disabled_reason(&open_item, None), None);
    execute(&mut platform, COMMAND_OPEN_ITEM).unwrap();
    assert_eq!(platform.shell().documents()[0].title, "lib.rs");
    // A target opens its source too; a unit is not a file.
    view_select(&mut platform, "p1/target:core:bin:tool");
    execute(&mut platform, COMMAND_OPEN_ITEM).unwrap();
    let titles: Vec<&str> = (platform.shell().documents().iter())
        .map(|document| document.title.as_str())
        .collect();
    assert_eq!(titles, ["lib.rs", "tool.src"]);
    view_select(&mut platform, "p1/unit:core");
    assert_eq!(
        platform
            .command_disabled_reason(&open_item, None)
            .as_deref(),
        Some("The selected item is not a file")
    );
    assert!(execute(&mut platform, COMMAND_OPEN_ITEM).is_err());
}

#[test]
fn project_nodes_and_test_results_offer_their_actions_in_context_menus() {
    use retrowork_projects::{COMMAND_RENAME_FILE, VIEW_FILES};

    let platform = platform();
    let contributions = platform.contributions();
    let items = |view: &'static str| -> Vec<(String, String)> {
        let context = MenuContext::TreeNode(ViewId::literal(view));
        (contributions.context_menu_items(&context).into_iter())
            .map(|item| (item.id.clone(), item.command.to_string()))
            .collect()
    };
    let pair = |item: &str, id: &str| (item.to_owned(), id.to_owned());
    assert_eq!(
        items(VIEW_TREE),
        [
            pair("open", COMMAND_OPEN_ITEM),
            pair("open-declaration", "projects.open-declaration"),
            pair("new-file", "projects.new-file"),
            pair("new-folder", "projects.new-folder"),
            pair("rename-file", COMMAND_RENAME_FILE),
            pair("move-file", "projects.move-file"),
            pair("delete-file", "projects.delete-file"),
            pair("copy-path", "projects.copy-path"),
            pair("copy-relative-path", "projects.copy-relative-path"),
            pair("open-containing-folder", "projects.open-containing-folder"),
            pair("open-in-terminal", "projects.open-in-terminal"),
            pair("file-history", "git.show-file-history"),
            pair("build", COMMAND_BUILD),
            pair("run", COMMAND_RUN),
            pair("test", COMMAND_TEST),
            pair("close-project", COMMAND_CLOSE),
        ]
    );
    assert_eq!(
        items(VIEW_FILES),
        [
            pair("open", COMMAND_OPEN_ITEM),
            pair("new-file", "projects.new-file"),
            pair("new-folder", "projects.new-folder"),
            pair("rename-file", COMMAND_RENAME_FILE),
            pair("move-file", "projects.move-file"),
            pair("delete-file", "projects.delete-file"),
            pair("copy-path", "projects.copy-path"),
            pair("copy-relative-path", "projects.copy-relative-path"),
            pair("open-containing-folder", "projects.open-containing-folder"),
            pair("open-in-terminal", "projects.open-in-terminal"),
            pair("file-history", "git.show-file-history"),
        ]
    );
    assert_eq!(
        items(VIEW_TESTS),
        [
            pair("rerun-tests", COMMAND_RERUN_TESTS),
            pair("rerun-failed-tests", COMMAND_RERUN_FAILED),
        ]
    );
}

#[test]
fn terminal_reports_missing_context_and_failed_launchers_then_retries() {
    let folder = tempfile::tempdir().unwrap();
    let project = project("echo built");
    let settings = folder.path().join("settings.toml");
    let launcher = folder.path().join("launcher");
    let arguments = serde_json::json!([launcher, "{directory}"]);
    fs::write(&launcher, "exit 23\n").unwrap();
    fs::write(
        &settings,
        format!("[terminal]\nexecutable = \"/bin/sh\"\narguments = {arguments}\n"),
    )
    .unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::default())
        .module(FakeModule)
        .user_settings(settings)
        .build();
    let id = "projects.open-in-terminal";
    assert!(
        execute(&mut platform, id)
            .unwrap_err()
            .to_string()
            .contains("Open a project first")
    );
    open(&mut platform, project.path());
    let before = platform.shell().trace().last_seq();
    execute(&mut platform, id).unwrap();
    settle(&mut platform, "the program for a terminal fails", |p| {
        p.shell().trace().since(before).iter().any(|event| {
            event.kind == "terminal.failed" && event.detail.contains("exit status: 23")
        })
    });
    let output = folder.path().join("command");
    let script = format!("printf '%s\\n' \"$@\" > '{}'\n", output.display());
    fs::write(&launcher, script).unwrap();
    let before = platform.shell().trace().last_seq();
    execute(&mut platform, id).unwrap();
    // What runs in the terminal is a shell of the user in the folder of the project.
    let folder = project.path().canonicalize().unwrap();
    let start = format!(
        "{0}\n/bin/sh\n-c\ncd \"$0\" && exec \"$@\"\n{0}\n/usr/bin/env\n",
        folder.display()
    );
    settle(&mut platform, "a terminal gets its command", |_| {
        let text = fs::read_to_string(&output).unwrap_or_default();
        text.starts_with(&start) && text.ends_with("\n-i\n")
    });
    assert_eq!(told(&platform, before, "terminal.started"), 1);
    assert_eq!(told(&platform, before, "terminal.failed"), 0);

    // It can also be a folder whose name is no text.
    let raw = folder.join(OsStr::from_bytes(b"\xff"));
    fs::create_dir(&raw).unwrap();
    let files = ViewId::literal(retrowork_projects::VIEW_FILES);
    let row = |platform: &Platform| {
        let Some(ViewContent::Tree(tree)) = platform.view_content(&files) else {
            panic!("the files are shown");
        };
        let rows = tree.visible().into_iter();
        rows.map(|(_, row)| (row.label.clone(), row.id.clone()))
            .find(|(label, _)| label.contains('\u{fffd}'))
    };
    settle(&mut platform, "the folder is listed", |p| row(p).is_some());
    let select = ViewEvent::TreeSelect(row(&platform).unwrap().1);
    platform
        .view_event(&ViewTarget::View(files.clone()), select)
        .unwrap();
    let args = serde_json::json!({ "tree": true });
    platform.execute(&command(id), Some(&args)).unwrap();
    settle(&mut platform, "a terminal opens there", |_| {
        fs::read(&output)
            .unwrap_or_default()
            .starts_with(raw.as_os_str().as_bytes())
    });
}

#[test]
fn a_project_with_many_folders_is_read_again_only_after_changes() {
    let directory = project("echo ok\n");
    let root = directory.path().canonicalize().unwrap();
    // To watch a folder means to read it, which must not count as a change.
    for index in 0..700 {
        fs::create_dir_all(root.join(format!("many/{index}"))).unwrap();
    }
    let state = tempfile::tempdir().unwrap();
    let asked = state.path().join("asked");
    let discovery = format!("echo asked >> '{}'; cat fake.project", asked.display());
    fs::write(root.join("discovery.sh"), discovery).unwrap();
    let times_asked = || fs::read_to_string(&asked).unwrap().lines().count();
    let mut platform = platform();
    open(&mut platform, &root);
    settle(&mut platform, "the project is watched", |platform| {
        told(platform, 0, "project.refreshed") > 0
    });
    let before = times_asked();
    let changes = ["one.txt", "two.txt", "three.txt"];
    for name in changes {
        fs::write(root.join(name), "").unwrap();
        settle(&mut platform, name, |platform| {
            let files = platform.view_content(&ViewId::literal(retrowork_projects::VIEW_FILES));
            let Some(ViewContent::Tree(tree)) = files else {
                panic!("the files are shown");
            };
            (tree.visible().iter()).any(|(_, row)| row.label == name)
        });
    }
    // Reading that has no end would go on now.
    let end = Instant::now() + Duration::from_secs(1);
    while Instant::now() < end {
        platform.wait(Duration::from_millis(20));
        platform.pump();
    }
    assert_eq!(times_asked() - before, changes.len());
}

/// Recovers after opening published a configuration but discovery later failed.
#[test]
fn retry_discovery_uses_an_already_published_configuration() {
    use retrowork_projects::{VIEW_HEALTH, config::CONFIG_PATH};

    let fixture = project("echo built");
    let config = fixture.path().join(CONFIG_PATH);
    fs::remove_file(&config).unwrap();
    let broken_facts = fixture.path().join("fail-configuration-facts");
    fs::write(&broken_facts, "").unwrap();
    let mut platform = platform();
    platform
        .execute(
            &command(COMMAND_OPEN),
            Some(&serde_json::json!({"directory": fixture.path()})),
        )
        .unwrap();
    settle(&mut platform, "opening fails after publication", |p| {
        !workspace(p).is_discovering()
    });
    let published = fs::read(&config).unwrap();
    assert!(workspace(&platform).project().is_none());
    assert!(tree(&platform).roots[0].severity.is_some());
    fs::remove_file(broken_facts).unwrap();

    platform
        .view_event(
            &view(VIEW_HEALTH),
            ViewEvent::TreeActivate("discovery-1/action".into()),
        )
        .unwrap();
    settle(&mut platform, "retry opens the project", |p| {
        workspace(p).project().is_some()
    });
    assert_eq!(fs::read(config).unwrap(), published);
    assert_eq!(tree(&platform).roots.len(), 1);
    assert!(!tree(&platform).roots[0].severity.is_some());
}

#[test]
fn a_cancelled_retry_and_successful_test_leave_the_last_build_failure_visible() {
    use retrowork_projects::VIEW_HEALTH;

    let fixture = project("exit 2");
    let mut platform = platform();
    open(&mut platform, fixture.path());

    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    let marked = |platform: &Platform| tree(platform).roots[0].severity.is_some();
    assert!(marked(&platform));

    execute(&mut platform, COMMAND_TEST).unwrap();
    finish(&mut platform);
    assert!(marked(&platform));

    let retry = |platform: &mut Platform| {
        platform
            .view_event(
                &view(VIEW_HEALTH),
                ViewEvent::TreeActivate("build-1/action".into()),
            )
            .unwrap();
    };
    fs::write(fixture.path().join("build.sh"), "sleep 30").unwrap();
    retry(&mut platform);
    execute(&mut platform, COMMAND_STOP).unwrap();
    finish(&mut platform);
    assert!(marked(&platform));

    fs::write(fixture.path().join("build.sh"), "echo fixed").unwrap();
    retry(&mut platform);
    finish(&mut platform);
    assert!(lines(&platform).iter().any(|line| line == "fixed"));
    assert!(!marked(&platform));
}

#[test]
fn absolute_open_clears_a_relative_discovery_failure() {
    let fixture = project("echo built");
    let directory = fixture.path().canonicalize().unwrap();
    let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
    let common = cwd
        .ancestors()
        .find(|root| directory.starts_with(root))
        .unwrap();
    let mut relative: PathBuf = cwd
        .strip_prefix(common)
        .unwrap()
        .components()
        .map(|_| "..")
        .collect();
    relative.push(directory.strip_prefix(common).unwrap());

    let failing = directory.join("fail-configuration-facts");
    fs::write(&failing, "").unwrap();
    let mut platform = platform();
    platform
        .execute(
            &command(COMMAND_OPEN),
            Some(&serde_json::json!({"directory": relative})),
        )
        .unwrap();
    settle(&mut platform, "relative discovery fails", |p| {
        !workspace(p).is_discovering()
    });
    assert!(tree(&platform).roots[0].severity.is_some());

    fs::remove_file(failing).unwrap();
    open(&mut platform, &directory);
    assert_eq!(tree(&platform).roots.len(), 1);
    assert!(!tree(&platform).roots[0].severity.is_some());
}

#[test]
fn retry_discovery_through_a_restored_symlink_replaces_then_clears_the_failure() {
    for retry_before_configured in [false, true] {
        retry_restored_symlink(retry_before_configured);
    }
}

fn retry_restored_symlink(retry_before_configured: bool) {
    use retrowork_projects::VIEW_HEALTH;

    let fixture = project("echo built");
    let canonical = canonical(&fixture);
    let state = tempfile::tempdir().unwrap();
    {
        let mut platform = restarted(state.path(), false);
        open(&mut platform, &canonical);
    }
    let link = state.path().join("project-link");
    let target = state.path().join("project-target");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let state_file = state.path().join("state.json");
    let mut saved: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_file).unwrap()).unwrap();
    saved["modules"][retrowork_projects::MODULE_ID]["open"][0]["root"] = serde_json::json!(link);
    fs::write(state_file, serde_json::to_vec(&saved).unwrap()).unwrap();

    let mut platform = restarted(state.path(), false);
    let health = |p: &Platform| {
        let Some(ViewContent::Tree(tree)) = p.view_content(&ViewId::literal(VIEW_HEALTH)) else {
            panic!("expected Project Health")
        };
        tree.roots
    };
    let retry = |p: &mut Platform, action| {
        p.view_event(&view(VIEW_HEALTH), ViewEvent::TreeActivate(action))
            .unwrap();
        settle(p, "retry discovery finishes", |p| {
            !workspace(p).is_discovering()
        });
    };
    assert!(roots(&platform).is_empty());
    assert_eq!(tree(&platform).roots[0].state(), "[error]");
    assert_eq!(tree(&platform).roots[0].label, "project-link");
    let failed = health(&platform);
    assert_eq!(failed.len(), 2);
    assert!(failed[0].label.contains("is not a directory"));
    assert_eq!(failed[1].label, "↻ Retry Discovery");

    // Restoring the directory can still leave it without a usable configuration.
    let action = if retry_before_configured {
        fs::create_dir(&target).unwrap();
        retry(&mut platform, failed[1].id.clone());
        let failed_again = health(&platform);
        assert_eq!(failed_again.len(), 2);
        assert!(
            failed_again[0]
                .label
                .contains("has no RetroWork configuration")
        );
        assert_eq!(failed_again[1].label, "↻ Retry Discovery");
        assert_eq!(tree(&platform).roots.len(), 1);
        assert_eq!(tree(&platform).roots[0].state(), "[error]");
        assert_eq!(tree(&platform).roots[0].label, "project-target");
        fs::remove_dir(&target).unwrap();
        failed_again[1].id.clone()
    } else {
        failed[1].id.clone()
    };
    fs::rename(&canonical, &target).unwrap();
    retry(&mut platform, action);
    assert_eq!(roots(&platform), [target.canonicalize().unwrap()]);
    assert!(health(&platform).is_empty());
    assert_eq!(tree(&platform).roots.len(), 1);
    assert!(!tree(&platform).roots[0].severity.is_some());
}

fn editor_session(platform: &mut Platform, path: &Path) -> document_session::DocumentSession {
    retrowork_editor::open_source_file(platform.shell_mut(), path);
    platform.flush_requests().unwrap();
    let id = platform.shell().active_document().unwrap().id;
    let session = |platform: &Platform| platform.shell().document(id).unwrap().provider.session();
    settle(platform, "the source loads", |platform| {
        session(platform).is_some()
    });
    session(platform).unwrap()
}

/// Writes a save, as its work does, and tells the window.
fn finish_save(platform: &mut Platform, save: PendingSave, path: PathBuf) {
    let saved = save.request().write(here().files());
    let succeeded = saved.is_ok();
    save.finish(saved);
    (platform.shell_mut()).document_save_finished(path, succeeded);
    platform.flush_requests().unwrap();
}

fn answer_launch(platform: &mut Platform, agree: bool) -> String {
    let question = platform
        .shell_mut()
        .take_confirmation()
        .expect("save question");
    assert_eq!(question.question().agree, "Save and Continue");
    let detail = question.question().detail.clone();
    platform.answer_confirmation(&question, agree);
    detail
}

fn task_started_since(platform: &Platform, mark: u64) -> bool {
    platform
        .shell()
        .trace()
        .since(mark)
        .iter()
        .any(|event| event.kind == "task.started")
}

#[test]
fn a_build_reads_what_was_just_typed_without_a_question() {
    let directory = project("cat tool.src > launched\n");
    let mut platform = platform();
    open(&mut platform, directory.path());
    let source = directory.path().join("tool.src");
    editor_session(&mut platform, &source).edit("typed\n".into());
    execute(&mut platform, COMMAND_BUILD).unwrap();
    settle(&mut platform, "the build reads the new text", |_| {
        let launched = fs::read_to_string(directory.path().join("launched"));
        launched.is_ok_and(|text| text == "typed\n")
    });
    finish(&mut platform);
}

#[test]
fn launch_saves_its_manifest_and_source_but_leaves_other_project_edits_alone() {
    let directory = project("cat fake.project tool.src > launched\n");
    let nested_path = directory.path().join("nested");
    fs::create_dir(&nested_path).unwrap();
    retrowork_projects::config::ProjectConfig::new("nested".into(), "fake".into(), vec![])
        .create(here().files(), &nested_path)
        .unwrap();
    for name in ["fake.project", "tool.src"] {
        fs::copy(directory.path().join(name), nested_path.join(name)).unwrap();
    }
    let mut platform = asking_platform();
    open(&mut platform, &nested_path);
    let unrelated = editor_session(&mut platform, &nested_path.join("tool.src"));
    unrelated.edit("other edits\n".into());
    open(&mut platform, directory.path());
    let manifest = directory.path().join("fake.project");
    editor_session(&mut platform, &manifest).edit("bin tool\nlib core\nlib extra\n".into());
    let source = directory.path().join("tool.src");
    editor_session(&mut platform, &source).edit("chosen edit\n".into());

    let mark = platform.shell().trace().last_seq();
    execute(&mut platform, COMMAND_BUILD).unwrap();
    let detail = answer_launch(&mut platform, false);
    assert!(detail.contains("fake.project\ntool.src"), "{detail}");
    assert!(!detail.contains("nested"), "{detail}");
    assert_eq!(fs::read_to_string(&source).unwrap(), "tool source\n");
    assert!(!task_started_since(&platform, mark));
    assert!(!directory.path().join("launched").exists());

    execute(&mut platform, COMMAND_BUILD).unwrap();
    answer_launch(&mut platform, true);
    settle(
        &mut platform,
        "the build starts after both saves",
        |platform| task_started_since(platform, mark),
    );
    finish(&mut platform);
    assert_eq!(
        fs::read_to_string(directory.path().join("launched")).unwrap(),
        "bin tool\nlib core\nlib extra\nchosen edit\n"
    );
    assert!(unrelated.status().dirty);
    assert_eq!(
        fs::read_to_string(nested_path.join("tool.src")).unwrap(),
        "tool source\n"
    );
}

#[test]
fn delayed_save_launches_only_after_the_chosen_revision_reaches_disk() {
    for interruption in [
        "stop",
        "edit",
        "conflict",
        "configuration",
        "arguments",
        "none",
    ] {
        let directory = project("cat tool.src > launched\n");
        let source = directory.path().join("tool.src");
        let marker = directory.path().join("launched");
        let mut platform = asking_platform();
        open(&mut platform, directory.path());
        let action = if interruption == "arguments" {
            press(&mut platform, "runs", "new-run").unwrap();
            press(&mut platform, "r/tool", "use").unwrap();
            COMMAND_RUN
        } else {
            COMMAND_BUILD
        };
        let session = editor_session(&mut platform, &source);

        session.edit("earlier revision\n".into());
        let save = session.save().unwrap();
        session.edit("chosen revision\n".into());
        let mark = platform.shell().trace().last_seq();
        execute(&mut platform, action).unwrap();
        answer_launch(&mut platform, true);
        assert!(platform.shell().status().contains("Waiting for files"));
        assert!(!task_started_since(&platform, mark), "{interruption}");
        assert!(!marker.exists(), "{interruption}");

        match interruption {
            "stop" => execute(&mut platform, COMMAND_STOP).unwrap(),
            "edit" => session.edit("newer revision\n".into()),
            "conflict" => fs::write(&source, "changed outside\n").unwrap(),
            "configuration" => {
                select_configuration(&mut platform, COMMAND_SELECT_BUILD, "SLOW".into()).unwrap();
            }
            "arguments" => {
                type_into(&mut platform, "r/tool/arguments", "new").unwrap();
            }
            _ => {}
        }
        finish_save(&mut platform, save, source.clone());

        match interruption {
            "stop" => assert!(platform.shell().status().contains("Launch cancelled")),
            "edit" => assert!(
                platform
                    .shell()
                    .status()
                    .contains("changed after launch was requested")
            ),
            "conflict" => {
                assert!(
                    platform.shell().status().contains("file changed on disk"),
                    "{}",
                    platform.shell().status()
                );
                assert!(session.status().dirty);
                assert_eq!(fs::read_to_string(&source).unwrap(), "changed outside\n");
            }
            "configuration" | "arguments" => {
                settle(
                    &mut platform,
                    "the old configuration is refused",
                    |platform| {
                        platform
                            .shell()
                            .status()
                            .contains("launch configuration changed")
                    },
                );
            }
            _ => {
                settle(&mut platform, "the build starts", |platform| {
                    task_started_since(platform, mark)
                });
                finish(&mut platform);
                assert_eq!(fs::read_to_string(&marker).unwrap(), "chosen revision\n");
                continue;
            }
        }
        assert!(!task_started_since(&platform, mark), "{interruption}");
        assert!(!marker.exists(), "{interruption}");
    }
}

#[test]
fn unrelated_save_completion_does_not_advance_a_batch_and_late_edit_blocks_launch() {
    let directory = project("cat main.src tool.src > launched\n");
    let mut platform = asking_platform();
    open(&mut platform, directory.path());
    let first_path = directory.path().join("main.src");
    let last_path = directory.path().join("tool.src");
    let first = editor_session(&mut platform, &first_path);
    let last = editor_session(&mut platform, &last_path);
    first.edit("first approved\n".into());
    last.edit("last approved\n".into());
    let first_save = first.save().unwrap();
    let last_save = last.save().unwrap();

    let mark = platform.shell().trace().last_seq();
    execute(&mut platform, COMMAND_BUILD).unwrap();
    answer_launch(&mut platform, true);
    let waiting = |platform: &Platform| {
        platform
            .shell()
            .trace()
            .since(mark)
            .iter()
            .filter(|event| event.kind == "launch.waiting-for-saves")
            .count()
    };
    let attempts = waiting(&platform);
    let unrelated = directory.path().join("unrelated.rs");
    (platform.shell_mut()).document_save_finished(unrelated, true);
    platform.flush_requests().unwrap();
    assert_eq!(waiting(&platform), attempts);
    assert!(!task_started_since(&platform, mark));

    finish_save(&mut platform, first_save, first_path);
    first.edit("late edit\n".into());
    finish_save(&mut platform, last_save, last_path);
    settle(&mut platform, "the launch is refused", |platform| {
        let status = platform.shell().status();
        status.contains("changed after launch was requested")
    });
    assert!(!task_started_since(&platform, mark));
    let marker = directory.path().join("launched");
    assert!(!marker.exists());

    execute(&mut platform, COMMAND_BUILD).unwrap();
    answer_launch(&mut platform, true);
    settle(&mut platform, "the new build starts", |platform| {
        task_started_since(platform, mark)
    });
    finish(&mut platform);
    assert_eq!(
        fs::read_to_string(marker).unwrap(),
        "late edit\nlast approved\n"
    );
}

#[test]
fn deferred_build_spawn_failure_can_retry_the_original_target() {
    let directory = project("echo built \"$1\"\n");
    let program = directory.path().join("missing-tool");
    let mut platform = asking_platform();
    open(&mut platform, directory.path());
    execute(&mut platform, COMMAND_BUILD).unwrap();
    finish(&mut platform);
    let original = lines(&platform);
    workspace(&platform)
        .set_scope(Scope::Target {
            unit: "core".into(),
            target: "bin:tool".into(),
        })
        .unwrap();
    editor_session(&mut platform, &directory.path().join("tool.src"))
        .edit("saved for build\n".into());

    let mark = platform.shell().trace().last_seq();
    platform
        .execute(
            &command(COMMAND_BUILD),
            Some(&serde_json::json!({
                "arguments": [format!("program={}", program.display())]
            })),
        )
        .unwrap();
    answer_launch(&mut platform, true);
    settle(
        &mut platform,
        "the deferred spawn error is reported",
        |platform| {
            platform
                .shell()
                .trace()
                .since(mark)
                .iter()
                .any(|event| event.kind == "launch.blocked")
        },
    );
    assert!(!task_started_since(&platform, mark));
    assert_eq!(
        fs::read_to_string(directory.path().join("tool.src")).unwrap(),
        "saved for build\n"
    );
    assert_eq!(lines(&platform), original);
    let Some(ViewContent::Tree(health)) =
        platform.view_content(&ViewId::literal(retrowork_projects::VIEW_HEALTH))
    else {
        panic!("Project Health must be a tree")
    };
    assert!(
        health
            .roots
            .iter()
            .any(|node| node.id == "build-1/action" && node.label.ends_with("Retry Build"))
    );

    workspace(&platform).set_scope(Scope::Project).unwrap();
    std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
    platform
        .view_event(
            &view(retrowork_projects::VIEW_HEALTH),
            ViewEvent::TreeActivate("build-1/action".into()),
        )
        .unwrap();
    finish(&mut platform);
    assert!(
        lines(&platform)
            .iter()
            .any(|line| line == "built target-tool")
    );
}

#[test]
fn saving_a_workspace_file_elsewhere_does_not_admit_stale_source() {
    let directory = project("cat tool.src > launched\n");
    let elsewhere = tempfile::tempdir().unwrap();
    let original = directory.path().join("tool.src");
    let destination = elsewhere.path().join("elsewhere.src");
    let mut platform = asking_platform();
    open(&mut platform, directory.path());
    let session = editor_session(&mut platform, &original);
    session.edit("moving away\n".into());
    let id = platform.shell().active_document().unwrap().id;
    let change = platform
        .shell_mut()
        .reserve_resource(
            id,
            destination.display().to_string(),
            "elsewhere.src".into(),
            None,
        )
        .unwrap();
    let save = session.save_as(destination.clone()).unwrap();

    let mark = platform.shell().trace().last_seq();
    execute(&mut platform, COMMAND_BUILD).unwrap();
    assert!(answer_launch(&mut platform, true).contains("tool.src"));
    assert!(!task_started_since(&platform, mark));

    (platform.shell_mut()).finish_resource_change(change, true);
    finish_save(&mut platform, save, destination.clone());
    assert!(
        platform
            .shell()
            .status()
            .contains("changed after launch was requested")
    );
    assert!(!task_started_since(&platform, mark));
    assert!(!directory.path().join("launched").exists());
    assert_eq!(fs::read_to_string(original).unwrap(), "tool source\n");
    assert_eq!(fs::read_to_string(destination).unwrap(), "moving away\n");
}

#[test]
fn a_reload_waits_for_the_one_that_is_under_way() {
    let directory = project("echo ok");
    let signs = tempfile::tempdir().unwrap();
    let (reading, go) = (signs.path().join("reading"), signs.path().join("go"));
    let mut platform = platform();
    open(&mut platform, directory.path());
    let script = format!(
        "cat fake.project; touch '{}'; until [ -e '{}' ]; do sleep 0.01; done",
        reading.display(),
        go.display()
    );
    // The new file has the project read again.
    fs::write(directory.path().join("discovery.sh"), script).unwrap();
    settle(&mut platform, "the project is read", |_| reading.exists());
    fs::write(directory.path().join("fake.project"), "lib added\n").unwrap();
    execute(&mut platform, retrowork_projects::COMMAND_RELOAD).unwrap();
    fs::write(&go, "").unwrap();
    settle(&mut platform, "the new target is there", |platform| {
        let project = workspace(platform).project().unwrap();
        project.units[0].targets[0].id == "lib:added"
    });
}

#[test]
fn reload_keeps_a_running_session_and_recovers_after_an_invalid_model() {
    let directory = project(
        "echo 'W tool.src:1 retained diagnostic'; while [ ! -f release ]; do sleep 0.02; done\n",
    );
    let manifest = directory.path().join("fake.project");
    fs::write(&manifest, "bin tool\nbin obsolete\n").unwrap();
    let config = directory.path().join(".retrowork/project.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        r#"
[[run]]
name = "Stable"
unit = "core"
target = "bin:tool"

[[run]]
name = "Obsolete"
unit = "core"
target = "bin:obsolete"
"#,
    );
    fs::write(&config, &text).unwrap();
    let local = tempfile::tempdir().unwrap();
    let (mut platform, _) = platform_with_local_state(local.path());
    open(&mut platform, directory.path());
    let work = workspace(&platform);
    platform
        .execute(
            &command(COMMAND_SELECT_RUN),
            Some(&serde_json::json!({ "name": "Stable" })),
        )
        .unwrap();
    let target = Scope::Target {
        unit: "core".into(),
        target: "bin:tool".into(),
    };
    work.set_scope(target.clone()).unwrap();
    let document = editor_session(&mut platform, &directory.path().join("tool.src"));
    execute(&mut platform, COMMAND_BUILD).unwrap();
    settle(&mut platform, "the running build diagnostic", |_| {
        work.is_running() && work.problems().len() == 1
    });
    // Once its folder is watched, a project is read again.
    settle(&mut platform, "the project is watched", |platform| {
        let trace = platform.shell().trace().since(0);
        trace.iter().any(|event| event.kind == "project.refreshed")
    });
    let original = work.project().unwrap();
    let failed = |platform: &Platform| {
        let project = tree(platform).roots.remove(0);
        (project.detail.expect("a kind of project")).ends_with("see Project Health")
    };

    fs::write(&manifest, "invalid\n").unwrap();
    execute(&mut platform, retrowork_projects::COMMAND_RELOAD).unwrap();
    settle(&mut platform, "the reload failure", failed);
    assert!(Arc::ptr_eq(&work.project().unwrap(), &original));
    assert_eq!(work.scope(), target);
    assert!(work.is_running());

    // Queue another request while edits are settling. Both requests belong to
    // this session, and the final valid model must win.
    fs::write(&manifest, "bin tool\nlib added\n").unwrap();
    execute(&mut platform, retrowork_projects::COMMAND_RELOAD).unwrap();
    execute(&mut platform, retrowork_projects::COMMAND_RELOAD).unwrap();
    settle(
        &mut platform,
        "reconciliation keeps the session and replaces metadata",
        |platform| {
            !failed(platform)
                && work.project().unwrap().units[0]
                    .targets
                    .iter()
                    .any(|target| target.id == "lib:added")
        },
    );
    assert_eq!(work.scope(), target);
    assert_eq!(document.path(), directory.path().join("tool.src"));
    let live_choices = platform
        .command_choices(&command(COMMAND_SELECT_RUN))
        .unwrap();
    assert!(
        live_choices
            .iter()
            .any(|choice| choice.id == "Stable" && choice.selected)
    );
    assert!(!live_choices.iter().any(|choice| choice.id == "Obsolete"));
    assert!(work.is_running());
    assert_eq!(work.problems()[0].message, "retained diagnostic");
    fs::write(directory.path().join("release"), "").unwrap();
    finish(&mut platform);

    execute(&mut platform, COMMAND_CLOSE).unwrap();
    platform.shell().output().clear();
    open(&mut platform, directory.path());
    assert!(choices(&platform, COMMAND_SELECT_RUN).contains(&("Stable".into(), true)));
    assert!(
        !choices(&platform, COMMAND_SELECT_RUN)
            .iter()
            .any(|(name, _)| name == "Obsolete")
    );
    assert!(
        platform
            .shell()
            .output()
            .lines()
            .iter()
            .any(|line| line.text == ".retrowork/project.toml: run configuration `Obsolete`: the project has no target `bin:obsolete` in `core`. It is kept.")
    );
    assert_eq!(fs::read_to_string(config).unwrap(), text);
}

/// Tests that check the words `checked` and `use x`. The code builds only if
/// `let x` belongs to `use x`, and if it says `needed`. A program that the build
/// needs fails without `fed`, and the tests crash without `steady`.
const CHECKS: &str = r#"
if ! grep -q fed tool.src; then
    echo "the generator is ill" >&2
    exit 1
fi
use=$(grep -n "use x" main.src | cut -d: -f1)
if [ "$use" ] && ! grep -q "let x" tool.src; then
    echo "E main.src:$use there is no x"
    exit 1
fi
if ! grep -q needed tool.src; then
    echo "E tool.src:2 something is needed"
    exit 1
fi
result=0
check() {
    if [ "$2" ]; then
        echo "PASS $1"
    else
        echo "FAIL $1 main.src:1"
        result=1
    fi
}
check first "$(grep checked main.src)"
if ! grep -q steady tool.src; then
    kill -9 $$
fi
check uses_x "$use"
exit $result
"#;

/// The files that the review in front shows.
fn reviewed_files(platform: &Platform) -> Vec<Arc<ReviewFile>> {
    let document = platform.shell().front_document().unwrap().id;
    match platform.document_content(document) {
        Some(ViewContent::Review(model)) => model.files.to_vec(),
        other => panic!("not a review: {other:?}"),
    }
}

/// Makes a repository with all files of `root` in its first commit.
fn commit(root: &Path) {
    let author = ["user.name=Test", "user.email=test@example.invalid"];
    let author = author.map(|setting| ["-c", setting]).concat();
    for args in [
        &["init", "-q"][..],
        &["add", "."],
        &["commit", "-qm", "Base"],
    ] {
        let git = std::process::Command::new("git")
            .args(&author)
            .args(args)
            .current_dir(root)
            .status();
        assert!(git.unwrap().success());
    }
}

/// The rule is about the change at the caret alone, against the staged text in
/// an editor and against the chosen text in a review.
#[test]
fn a_change_at_the_caret_becomes_a_rule_for_other_code() {
    let directory = project("");
    let root = canonical(&directory);
    let main = root.join("main.src");
    fs::write(&main, "one\ntwo\nthree\nfour\nfive\n").unwrap();
    commit(&root);
    let mut platform = platform();
    open(&mut platform, &root);
    let session = editor_session(&mut platform, &main);
    session.edit("one\n2\nthree\n4\n5\n".into());
    let is_in_menu = |platform: &Platform, line| {
        session.set_cursor(TextPoint::new(line, 1));
        !platform.command_hidden_in_context(&command("git.repeat-change"), None, false)
    };
    settle(&mut platform, "the changed lines are marked", |platform| {
        !is_in_menu(platform, 3)
    });
    assert!(is_in_menu(&platform, 2));
    let repeat = |platform: &mut Platform, line| {
        session.set_cursor(TextPoint::new(line, 1));
        platform.shell_mut().set_status("");
        execute(platform, "git.repeat-change").unwrap();
        settle(platform, "the change is read", |platform| {
            !platform.shell().status().is_empty()
        });
        platform.shell().status().to_owned()
    };
    assert_eq!(repeat(&mut platform, 2), "asked for two -> 2");
    let nothing = repeat(&mut platform, 3);
    assert!(
        nothing.contains("Put the caret in changed lines"),
        "{nothing}"
    );
    let unclear = repeat(&mut platform, 4);
    assert!(unclear.contains("There is no rule"), "{unclear}");
}

#[test]
fn the_tests_run_without_each_change_of_a_review() {
    let directory = project("");
    let root = canonical(&directory);
    let write = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();
    write("tool.src", "tool source\nend\nlast\n");
    write("checks.src", "a check\n");
    write("test.sh", CHECKS);
    commit(&root);
    let saved = "first\nsecond\n# why\nthird\nmore\nfourth\nuse x\n";
    write("main.src", saved);
    write(
        "tool.src",
        "fed\ntool source\nlet x\nend\nneeded\nlast\nsteady\n",
    );
    write("checks.src", "a better check\n");

    let mut platform = platform();
    open(&mut platform, &root);
    // The first change is not on disk yet.
    let session = editor_session(&mut platform, &root.join("main.src"));
    session.edit(saved.replace("first", "first checked").into());
    let kind = DocumentKind::literal("git.review");
    (platform.shell_mut()).open_document(kind.clone(), root.to_string_lossy());
    platform.flush_requests().unwrap();
    settle(&mut platform, "the review is read", |platform| {
        reviewed_files(platform).len() == 3
    });
    execute(&mut platform, "git.try-changes").unwrap();
    let again = execute(&mut platform, "git.try-changes").unwrap_err();
    assert!(again.to_string().contains("run already"), "{again}");
    let is_done = |platform: &Platform| {
        platform
            .command_disabled_reason(&command("git.stop-trying-changes"), None)
            .is_some()
    };
    settle(&mut platform, "each change was tried", is_done);
    let status = |platform: &Platform| platform.shell().status().to_owned();
    assert_eq!(status(&platform), "No test notices 1 of 7 changes");

    let fails = |test: &str| Without::Fails([test.to_owned()].into());
    let mut said = Vec::new();
    for file in reviewed_files(&platform) {
        for tried in file.tried.iter().flat_map(|tried| &tried.changes) {
            let change = (file.path.clone(), tried.change.new.start);
            said.push((change, tried.others, tried.without.clone()));
        }
    }
    let at = |file: &str, line| (file.to_owned(), line);
    assert_eq!(
        said,
        [
            (at("main.src", 0), 0, fails("first")),
            (at("main.src", 4), 0, Without::Passes),
            (at("main.src", 6), 0, fails("uses_x")),
            (at("tool.src", 0), 0, Without::Breaks),
            // Without its definition the use has to go as well.
            (at("tool.src", 2), 1, fails("uses_x")),
            (at("tool.src", 4), 0, Without::Breaks),
            (at("tool.src", 6), 0, Without::Crashes),
        ]
    );
    assert_eq!(fs::read_to_string(root.join("main.src")).unwrap(), saved);
    execute(&mut platform, "projects.next-uncovered-line").unwrap();
    assert_eq!(status(&platform), "Unnoticed change 1 of 1");

    // Tests that fail anyway tell nothing.
    for (script, problem) in [
        (
            "echo 'FAIL old main.src:1'; exit 1",
            "old fails already with all changes",
        ),
        (
            "echo 'E main.src:1 no'; exit 1",
            "The code does not build: no",
        ),
        ("echo 'the tool is ill' >&2; exit 1", "the tool is ill"),
        ("echo no tests", "The changed packages have no tests"),
    ] {
        write("test.sh", script);
        execute(&mut platform, "git.try-changes").unwrap();
        settle(&mut platform, "that is told", is_done);
        assert_eq!(status(&platform), problem);
    }
    write("test.sh", "sleep 60");
    execute(&mut platform, "git.try-changes").unwrap();
    execute(&mut platform, "git.stop-trying-changes").unwrap();
    assert_eq!(status(&platform), "You stopped the tests");
    assert!(is_done(&platform));

    // Comments are nothing that a test can notice.
    session.edit("first\nsecond\n# why\nthird\nfourth\n".into());
    let tool = editor_session(&mut platform, &root.join("tool.src"));
    tool.edit("tool source\nend\nlast\n".into());
    (platform.shell_mut()).open_document(kind, root.to_string_lossy());
    platform.flush_requests().unwrap();
    execute(&mut platform, "git.try-changes").unwrap();
    settle(&mut platform, "that is told", is_done);
    assert_eq!(
        status(&platform),
        "There is no change that a test could notice"
    );
}

/// A repository can have more than the project. Its tests are not built with
/// the rest.
#[test]
fn files_of_no_package_are_not_tried() {
    let directory = tempfile::tempdir().unwrap();
    let root = canonical(&directory);
    fs::rename(project("").keep(), root.join("inner")).unwrap();
    let write = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();
    write("outside.src", "old\n");
    write(
        "inner/test.sh",
        "grep -q new main.src && echo 'PASS new' || exit 1",
    );
    commit(&root);
    let mut platform = platform();
    open(&mut platform, &root.join("inner"));
    let mut try_with = |main: &str| {
        write("outside.src", "new\n");
        write("inner/main.src", main);
        let kind = DocumentKind::literal("git.review");
        (platform.shell_mut()).open_document(kind, root.to_string_lossy());
        platform.flush_requests().unwrap();
        let count = 1 + usize::from(main.contains("new"));
        settle(&mut platform, "the review is read", |platform| {
            reviewed_files(platform).len() == count
        });
        platform.shell_mut().set_status("");
        execute(&mut platform, "git.try-changes").unwrap();
        settle(&mut platform, "that is told", |platform| {
            let command = command("git.stop-trying-changes");
            (platform.command_disabled_reason(&command, None)).is_some()
        });
        platform.shell().status().to_owned()
    };
    assert_eq!(
        try_with("first\nsecond\nthird\nfourth\nnew\n"),
        "The tests notice the change. One more file is in no package of the project."
    );
    assert_eq!(
        try_with("first\nsecond\nthird\nfourth\n"),
        "The changes are in no package of the project"
    );
}

/// Gives Projects code that panics in one place.
struct BadLanguage(&'static str);

impl BadLanguage {
    fn reach(&self, place: &str) {
        assert_ne!(self.0, place, "a fault");
    }
}

impl Module for BadLanguage {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.bad", "Bad Language", Version::new(1, 0, 0))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let workspace: Rc<ProjectWorkspace> = cx.require_service()?;
        let its = || Self(self.0);
        let bad = its();
        workspace.register_health(cx, move |_| {
            bad.reach("health");
            Vec::new()
        })?;
        let (bad, paths) = (its(), its());
        let trees = retrowork_projects::SourceTrees {
            tree: Rc::new(move |_, _| {
                bad.reach("tree");
                Rc::default()
            }),
            diagnostic_paths: Rc::new(move |_, _| {
                paths.reach("paths");
                Rc::default()
            }),
        };
        workspace.register_source_trees(cx, "fake", trees)?;
        let bad = its();
        let observer = Rc::new(move |_: &mut retrowork_platform::CommandContext<'_>| {
            bad.reach("configurations")
        });
        workspace.observe_configurations(cx, observer)?;
        workspace.register_code(cx, Rc::new(its()))
    }
}

impl retrowork_projects::RunsCode for BadLanguage {
    fn runs(&self, _: &Project) -> &'static [&'static str] {
        self.reach("code");
        &[]
    }

    fn is_chosen(&self, _: &Path) -> bool {
        false
    }

    fn off(&self, _: &Path) -> Vec<&'static str> {
        Vec::new()
    }

    fn switch_on(
        &self,
        _: &Path,
        _: &mut retrowork_platform::CommandContext<'_>,
    ) -> Result<(), CommandError> {
        Ok(())
    }
}

#[test]
fn a_language_that_panics_leaves_projects_working() {
    for place in ["health", "tree", "paths", "configurations", "code"] {
        let directory = project("echo built\n");
        let mut platform = Platform::builder()
            .module(retrowork_editor::EditorModule)
            .module(ProjectsModule::default())
            .module(FakeModule)
            .module(BadLanguage(place))
            .build();
        open(&mut platform, directory.path());
        let root = &tree(&platform).roots[0];
        let target = |node: &retrowork_platform::TreeNode| {
            node.id.contains("target:").then(|| node.id.clone())
        };
        fn find(
            node: &retrowork_platform::TreeNode,
            is: &impl Fn(&retrowork_platform::TreeNode) -> Option<String>,
        ) -> Option<String> {
            is(node).or_else(|| node.children.iter().find_map(|child| find(child, is)))
        }
        let target = find(root, &target).expect("a target is shown");
        let toggle = ViewEvent::TreeToggle(target);
        platform.view_event(&view(VIEW_TREE), toggle).unwrap();
        assert!(!tree(&platform).roots.is_empty());
        platform.execute(&command(COMMAND_BUILD), None).unwrap();
        settle(&mut platform, "built", |platform| {
            (output(platform).lines.iter()).any(|line| line.text == "built")
        });
        let modules = platform.modules();
        let failed = modules.iter().filter(|module| !module.is_active());
        let failed: Vec<_> = failed.map(|module| &*module.manifest.name).collect();
        assert_eq!(failed, ["Bad Language"], "{place}");
    }
}
