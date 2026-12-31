//! A build tool that runs shell scripts, and what the tests do with its projects in a
//! window. The tests of the modules that need projects share it.

use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_host::{
    files::Files,
    task::{Captured, OutputLine, ProcessSpec},
    work::Works,
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandError, CommandId, Dependency, DocumentId,
    FieldInput, Module, ModuleManifest, Platform, Shell, TextLine, TextPoint, Tone, ViewEvent,
    ViewId, ViewTarget, document_session, here,
};
use retrowork_projects::{
    ActionId, BuildConfiguration, Diagnostic, DiagnosticDetails, Fix, FixPart, Interpretation,
    Language, Location, OutputReader, Project, ProjectProvider, ProjectRegistry, ProjectWorkspace,
    Request, Scope, SettingField, SettingKind, Severity, SourceItem, SourceRunnable, SourceTest,
    SourceTests, Target, TargetKind, TestEvent, TestOutcome, Tools, Unit, VIEW_CONFIGURATIONS,
    VIEW_TREE, share_language, share_provider,
};
use semver::Version;

/// A directory is a project when it has `fake.project`. Each line of that
/// file names a target as `<kind> <name>`. Actions run `<action>.sh` with the
/// scope as its argument. Output lines `E <file>:<line> <message>` and
/// `W …` are diagnostics; `RUNS <count>`, `PASS <test>`, `FAIL <test> <file>:<line>`,
/// are test events, and all lines after `OUT <test>` are what that test printed. It cannot select single tests, but those
/// of a module that `list.sh` prints as `<test>: test`, which are arguments after the scope. An
/// argument `program=<path>` replaces the shell that runs the scripts. Build
/// configurations hold a `speed`, one of those `/bin/echo` lists; `slow` is
/// given to the script as an argument after the scope.
pub struct FakeProvider;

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
    fn output_reader<'a>(
        &'a self,
        _: &'a Files,
        project: &'a Project,
    ) -> Box<dyn OutputReader + 'a> {
        let mut printing = None;
        Box::new(move |line: &OutputLine| interpret(project, line, &mut printing))
    }
}

/// What a line means. `printing` is the test that the lines belong to.
fn interpret(
    project: &Project,
    line: &OutputLine,
    printing: &mut Option<String>,
) -> Vec<Interpretation> {
    assert_ne!(line.text, "NONSENSE", "nobody can read this");
    let mut items = vec![Interpretation::Line(TextLine::output(line, Tone::Normal))];
    let test = match line.text.split_once(' ') {
        _ if printing.is_some() => printing.clone().map(|test| TestEvent::Output {
            test,
            lines: vec![TextLine::output(line, Tone::Normal)],
        }),
        Some(("SUITE", name)) => Some(TestEvent::Suite {
            name: name.into(),
            detail: String::new(),
            scope: Some(tested()),
        }),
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
        Some(("OUT", name)) => {
            *printing = Some(name.into());
            None
        }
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

/// The target that has all tests.
fn tested() -> Scope {
    Scope::Target {
        unit: "core".into(),
        target: "bin:tool".into(),
    }
}

/// Knows what sources have in these lines: `mod <name>` is a module, and `test <name>` a test
/// of the module `tests`. All belong to one target.
struct FakeTests(Rc<ProjectWorkspace>);

impl FakeTests {
    fn item(&self, shell: &Shell, document: DocumentId, line: &str) -> Option<SourceItem> {
        let document = shell.document(document)?;
        let file = document.backing_file()?;
        let mut projects = self.0.open_projects().into_iter();
        let runnable = match line.split_once(' ')? {
            ("mod", name) => SourceRunnable::TestModule(name.into()),
            ("test", "panics") => panic!("nobody can read this test"),
            ("test", name) => SourceRunnable::Test(format!("tests::{name}"), Vec::new()),
            _ => return None,
        };
        let arguments = match &runnable {
            SourceRunnable::Test(name, _) => vec![name.clone()],
            _ => Vec::new(),
        };
        Some(SourceItem {
            runnable,
            root: projects
                .find(|project| file.starts_with(&project.root))?
                .root,
            scope: tested(),
            arguments,
        })
    }
}

fn text_of(shell: &Shell, document: DocumentId) -> String {
    let session = shell.document(document).unwrap().provider.session();
    session.unwrap().text().to_string()
}

impl SourceTests for FakeTests {
    fn revision(&self, _: &Shell, _: DocumentId) -> Result<u64, String> {
        Ok(0)
    }
    fn in_file(&self, shell: &Shell, document: DocumentId) -> Result<Vec<SourceTest>, String> {
        let text = text_of(shell, document);
        let tests = (1..).zip(text.lines()).filter_map(|(line, text)| {
            let item = self.item(shell, document, text)?;
            matches!(item.runnable, SourceRunnable::Test(..)).then_some(SourceTest {
                line,
                item: Ok(item),
            })
        });
        Ok(tests.collect())
    }
    fn at(
        &self,
        shell: &Shell,
        document: DocumentId,
        place: TextPoint,
    ) -> Result<SourceItem, String> {
        let text = text_of(shell, document);
        (text.lines().nth(place.line - 1))
            .and_then(|line| self.item(shell, document, line))
            .ok_or_else(|| "no test is here".into())
    }
}

pub struct FakeModule;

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
        workspace.register_source_tests(cx, "src", Rc::new(FakeTests(workspace.clone())))?;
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

/// A fake project whose build script prints `build_script`.
pub fn project(build_script: &str) -> tempfile::TempDir {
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

pub fn view(id: &str) -> ViewTarget {
    ViewTarget::View(ViewId::new(id).unwrap())
}

pub fn command(id: &str) -> CommandId {
    CommandId::new(id).unwrap()
}

/// Runs inbox completions until `condition` holds. Some tools leave the
/// processors to other programs, so they can need long on a busy machine.
pub fn settle(platform: &mut Platform, what: &str, condition: impl Fn(&Platform) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !condition(platform) {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        platform.wait(Duration::from_millis(50));
        platform.pump();
    }
}

pub fn workspace(platform: &Platform) -> Rc<ProjectWorkspace> {
    platform.services().get::<ProjectWorkspace>().unwrap()
}

/// Opens a folder from the field of the Projects view.
pub fn open(platform: &mut Platform, directory: &Path) {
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

pub fn execute(platform: &mut Platform, id: &str) -> Result<(), CommandError> {
    platform.execute(&command(id), None)
}

pub fn canonical(directory: &tempfile::TempDir) -> PathBuf {
    directory.path().canonicalize().unwrap()
}

pub fn editor_session(platform: &mut Platform, path: &Path) -> document_session::DocumentSession {
    retrowork_editor::open_source_file(platform.shell_mut(), path);
    platform.flush_requests().unwrap();
    let id = platform.shell().active_document().unwrap().id;
    let session = |platform: &Platform| platform.shell().document(id).unwrap().provider.session();
    settle(platform, "the source loads", |platform| {
        session(platform).is_some()
    });
    session(platform).unwrap()
}

pub fn dialog(platform: &mut Platform, event: ViewEvent) -> Result<(), String> {
    platform
        .view_event(&view(VIEW_CONFIGURATIONS), event)
        .map_err(|error| error.to_string())
}

/// Selects a row of the configurations dialog and presses a button.
pub fn press(platform: &mut Platform, row: &str, action: &str) -> Result<(), String> {
    dialog(platform, ViewEvent::TreeSelect(row.into()))?;
    let (action, text) = (action.into(), String::new());
    dialog(platform, ViewEvent::InputAction { action, text })
}

/// Creates a configuration with the button `action` and names it.
pub fn create(platform: &mut Platform, action: &str, name: &str) {
    press(platform, "runs", action).unwrap();
    let name = FieldInput::Text(name.into());
    dialog(platform, ViewEvent::FieldChanged("name".into(), name)).unwrap();
}

/// The row and the field of `item`, such as `b/FAST/set/speed`.
pub fn row_and_field(item: &str) -> (&str, &str) {
    let (end, _) = item.match_indices('/').nth(1).unwrap();
    (&item[..end], &item[end + 1..])
}

pub fn change(platform: &mut Platform, item: &str, input: FieldInput) -> Result<(), String> {
    let (row, field) = row_and_field(item);
    dialog(platform, ViewEvent::TreeSelect(row.into()))?;
    dialog(platform, ViewEvent::FieldChanged(field.into(), input))
}

pub fn type_into(platform: &mut Platform, item: &str, text: &str) -> Result<(), String> {
    change(platform, item, FieldInput::Text(text.into()))
}

pub fn shared_file(directory: &Path) -> String {
    fs::read_to_string(directory.join(".retrowork/project.toml")).unwrap()
}

/// The shared file as soon as the window has written it so that `is_written` is true.
pub fn written(
    platform: &mut Platform,
    directory: &Path,
    is_written: impl Fn(&str) -> bool,
) -> String {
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
