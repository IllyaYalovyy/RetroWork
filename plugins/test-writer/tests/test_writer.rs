//! The Write Tests module through the platform's public API, with scripts in
//! the places of the program that asks a model and of the build tool.

use retrowork_host::{files::Files, work::Works};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_assistant::AssistantModule;
use retrowork_editor::{DOCUMENT_SOURCE, EditorModule};
use retrowork_host::task::{Captured, OutputLine, ProcessSpec};
use retrowork_language_server::LanguageServerModule;
use retrowork_platform::{
    ActivationContext, ActivationError, CommandError, CommandId, Dependency, DocumentKind, Module,
    ModuleManifest, Platform, TextLine, TextPoint, Tone, ViewContent, ViewEvent, ViewId,
    ViewTarget, document_session::DocumentSession, markdown_text, test_support::write_script,
};
use retrowork_projects::{
    ActionDefinition, ActionId, COMMAND_OPEN, Diagnostic, Interpretation, Location, OutputReader,
    Project, ProjectProvider, ProjectRegistry, ProjectsModule, Request, STANDARD_ACTIONS, Scope,
    Severity, TestEvent, TestOutcome, Unit, share_provider,
};
use retrowork_test_writer::{COMMAND_WRITE, TestWriterModule, VIEW_TESTS};
use semver::Version;
use serde_json::{Value, json};

/// Builds and runs the tests whose names it gets. A line of `lib.rs` with
/// `broken` does not compile. A test whose name begins with `wrong` fails. Another
/// one with the same name, which the project had before, always passes.
const RUN: &str = r#"
echo x > built
if grep -q broken lib.rs; then
    grep -n broken lib.rs | sed 's/:.*//; s/^/ERROR /'
    exit 1
fi
for name in "$@"; do
    grep -q "fn $name()" *.rs || continue
    case $name in
        wrong*) echo "FAILED $name"; echo "WHY $name"; echo "1 is not 2";;
        *) echo "PASSED $name";;
    esac
    echo "PASSED ${name%_in_a_trial}"
done
"#;

const TEXT: &str = "\
/// The first part of a text.
pub fn cut(text: &str) -> &str {
    text
}
";

/// A folder with `run.sh` is a project.
struct Script;

impl ProjectProvider for Script {
    fn id(&self) -> &'static str {
        "script"
    }
    fn name(&self) -> &'static str {
        "Script"
    }
    fn actions(&self) -> &'static [ActionDefinition] {
        STANDARD_ACTIONS
    }
    fn detect(&self, _: &Files, directory: &Path) -> bool {
        directory.join("run.sh").is_file()
    }
    fn opens_without_configuration(&self) -> bool {
        true
    }
    fn discovery(&self, directory: &Path) -> ProcessSpec {
        ProcessSpec::new("true", directory)
    }
    fn parse_discovery(
        &self,
        _: &Files,
        directory: &Path,
        _: &Captured,
    ) -> Result<Project, String> {
        Ok(Project {
            provider: "script".into(),
            name: "parts".into(),
            root: directory.to_owned(),
            units: vec![Unit {
                id: "parts".into(),
                name: "parts".into(),
                version: None,
                manifest: directory.join("run.sh"),
                targets: Vec::new(),
                features: Vec::new(),
            }],
            workspace: None,
        })
    }
    fn availability(&self, _: &Project, _: &ActionId, _: &Scope) -> Result<(), String> {
        Ok(())
    }
    fn plan(&self, project: &Project, request: &Request<'_>) -> Result<ProcessSpec, String> {
        let names = request.arguments.to_vec();
        Ok(ProcessSpec::new("sh", &project.root)
            .args(["run.sh"])
            .args(names))
    }
    fn output_reader<'a>(
        &'a self,
        _: &'a Files,
        project: &'a Project,
    ) -> Box<dyn OutputReader + 'a> {
        let mut failed = None;
        Box::new(move |line: &OutputLine| {
            let finished = |name: &str, outcome| TestEvent::Finished {
                name: format!("tests::{name}"),
                outcome,
                location: None,
            };
            let (word, rest) = line.text.split_once(' ').unwrap_or_default();
            let event = match word {
                "PASSED" => finished(rest, TestOutcome::Passed),
                "FAILED" => finished(rest, TestOutcome::Failed),
                "WHY" => {
                    failed = Some(format!("tests::{rest}"));
                    return Vec::new();
                }
                "ERROR" => {
                    return vec![Interpretation::Diagnostic(Diagnostic {
                        severity: Severity::Error,
                        message: "nobody knows `broken`".into(),
                        location: Some(Location {
                            file: project.root.join("lib.rs"),
                            line: rest.parse().unwrap(),
                            column: 1,
                        }),
                        end: None,
                        details: Default::default(),
                    })];
                }
                // The line after `WHY` tells why the test failed.
                _ => match failed.take() {
                    Some(test) => TestEvent::Output {
                        test,
                        lines: vec![TextLine::output(line, Tone::Normal)],
                    },
                    None => return Vec::new(),
                },
            };
            vec![Interpretation::Test(event)]
        })
    }
}

struct ScriptModule;

impl Module for ScriptModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.script", "Script", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }
    fn works(&self, works: &mut Works) {
        share_provider(works, Arc::new(Script));
    }
    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        (cx.require_service::<ProjectRegistry>()?).register(cx, Arc::new(Script))
    }
}

struct Fixture {
    folder: tempfile::TempDir,
    platform: Platform,
}

impl Fixture {
    /// Opens a project with one file, in which the caret is in `cut`. The user
    /// has chosen `provider`.
    fn new(provider: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("parts");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("lib.rs"), TEXT).unwrap();
        fs::write(root.join("run.sh"), RUN).unwrap();
        let program = folder.path().join("claude");
        let answer = format!(
            "cd {}\nread -r question\necho \"$question\" >> questions\n\
             until [ -e answer ]; do sleep 0.05; done\ncat answer\n",
            folder.path().display()
        );
        write_script(&program, &answer);
        let settings =
            format!("[assistant]\nclaude-program = {program:?}\nprovider = {provider:?}\n");
        fs::write(folder.path().join("settings.toml"), settings).unwrap();
        let mut platform = Platform::builder()
            .user_settings(folder.path().join("settings.toml"))
            .module(EditorModule)
            .module(ProjectsModule::with_local_state(Some(
                folder.path().join("projects"),
            )))
            .module(ScriptModule)
            .module(LanguageServerModule)
            .module(AssistantModule)
            .module(TestWriterModule)
            .build();
        assert!(platform.modules().iter().all(|module| module.is_active()));
        let open = json!({ "directory": root });
        (platform.execute(&CommandId::literal(COMMAND_OPEN), Some(&open))).unwrap();
        let mut fixture = Self { folder, platform };
        fixture.open("parts/lib.rs");
        fixture
    }

    /// Opens a file of the project, with the caret in `cut`.
    fn open(&mut self, name: &str) {
        let path = self.path(name);
        (self.platform.shell_mut()).open_document(
            DocumentKind::literal(DOCUMENT_SOURCE),
            path.to_str().unwrap(),
        );
        self.platform.flush_requests().unwrap();
        self.settle("the project and the file are open", |fixture| {
            let document = fixture.platform.shell().active_document();
            let session = document.and_then(|document| document.provider.session());
            let write = CommandId::literal(COMMAND_WRITE);
            session.is_some_and(|session| session.path() == path)
                && fixture
                    .platform
                    .command_disabled_reason(&write, None)
                    .is_none()
        });
        self.caret("text\n");
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    /// Sets the imports and the tests that the model writes, each with what it
    /// checks.
    fn answer(&self, imports: &[&str], tests: &[(&str, &str)]) {
        let tests: Vec<Value> = (tests.iter())
            .map(|(checks, code)| json!({ "checks": checks, "code": code }))
            .collect();
        let outcome = json!({
            "type": "result",
            "structured_output": { "imports": imports, "tests": tests },
            "total_cost_usd": 0.05,
        });
        fs::write(self.path("answer"), format!("{outcome}\n")).unwrap();
    }

    fn session(&self) -> DocumentSession {
        let document = self.platform.shell().active_document().unwrap();
        document.provider.session().unwrap()
    }

    fn text(&self) -> String {
        self.session().text().to_string()
    }

    /// Puts the caret behind the first `before`, as an editor does.
    fn caret(&mut self, before: &str) {
        let text = self.text();
        let at = text.find(before).unwrap() + before.len();
        let line = text[..at].rfind('\n').map_or(0, |end| end + 1);
        let point = TextPoint::new(text[..at].matches('\n').count() + 1, at - line + 1);
        self.session().set_selection(point, at..at);
    }

    fn write(&mut self) -> Result<(), CommandError> {
        self.platform
            .execute(&CommandId::literal(COMMAND_WRITE), None)
    }

    fn send(&mut self, event: ViewEvent) {
        let view = ViewTarget::View(ViewId::literal(VIEW_TESTS));
        self.platform.view_event(&view, event).unwrap();
    }

    fn follow(&mut self, link: &str) {
        let text = self.view().1;
        let address = (text.split_once(&format!("[{link}](")))
            .and_then(|(_, rest)| rest.split_once(')'))
            .unwrap_or_else(|| panic!("no link {link:?} in {text:?}"));
        self.send(ViewEvent::OpenLink(address.0.to_owned()));
    }

    /// The rows of the list, and all the text around them.
    fn view(&self) -> (Vec<String>, String) {
        let view = ViewId::literal(VIEW_TESTS);
        match self.platform.view_content(&view).unwrap() {
            ViewContent::TableText(table, text) => {
                let rows = table.rows.iter().map(|row| row.cells.join(": "));
                (rows.collect(), format!("{}\n{}", table.summary, text.text))
            }
            ViewContent::Markdown(text) => {
                let header = text.header.map_or(text.empty_hint, |header| header.text);
                (Vec::new(), format!("{header}\n{}", text.text))
            }
            other => panic!("{other:?}"),
        }
    }

    #[track_caller]
    fn settle(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out: {what}: {:?}",
                self.view()
            );
            self.platform.pump();
            self.platform.flush_requests().unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[track_caller]
    fn expect(&mut self, text: &str) {
        self.settle(text, |fixture| fixture.view().1.contains(text));
    }
}

/// What the assistant was asked for, as its source in Output tells.
fn purposes(fixture: &Fixture) -> Vec<String> {
    let view = ViewId::literal(retrowork_assistant::VIEW_REQUESTS);
    let Some(ViewContent::Text(model)) = fixture.platform.view_content(&view) else {
        panic!("the requests are lines of text");
    };
    (model.lines.iter().chain(&model.unfinished))
        .filter(|line| line.text.contains(" · Claude ("))
        .filter_map(|line| line.text.split(" · ").nth(1).map(str::to_owned))
        .collect()
}

#[test]
fn tests_run_before_the_user_sees_them_and_get_into_the_file_on_request() {
    let mut fixture = Fixture::new("claude");
    fixture.answer(
        &["use std::rc::Rc;", "use broken::Import;"],
        &[
            (
                "Nothing stays nothing",
                "#[test]\nfn nothing() {\n    Rc::new(cut(\"\"));\n}",
            ),
            (
                "It does not compile",
                "#[test]\nfn odd() {\n    broken();\n}",
            ),
            (
                "One is two",
                "#[test]\nfn wrong_end() {\n    cut(\"ab\");\n}",
            ),
            ("It is no test", "fn helper() {}"),
            ("A word stays", "#[test]\nfn a_word() {\n    cut(\"a\");\n}"),
        ],
    );
    fixture.write().unwrap();
    fixture.expect("Tests for cut, by Claude (sonnet), worth $0.050");
    let rows = [
        "Nothing stays nothing: passes",
        "One is two: fails",
        "A word stays: passes",
        "It does not compile: did not run",
        "It is no test: did not run",
    ];
    assert_eq!(fixture.view().0, rows);
    let question = fs::read_to_string(fixture.path("questions")).unwrap();
    assert!(
        question.contains("Write tests for `cut` in `lib.rs`, line 1"),
        "{question}"
    );
    for (row, text) in [
        (0, "Rc::new(cut(\"\"));"),
        (1, "1 is not 2"),
        (3, &markdown_text("nobody knows `broken`")),
        (4, "There is code without a test"),
    ] {
        fixture.send(ViewEvent::RowSelect(row));
        assert!(
            fixture.view().1.contains(text),
            "{text}: {:?}",
            fixture.view().1
        );
    }
    // Nothing of that has touched the project.
    assert_eq!(fixture.text(), TEXT);
    assert!(!fixture.path("parts/built").exists());
    assert_eq!(
        fs::read_dir(fixture.path("projects/trials"))
            .unwrap()
            .count(),
        0
    );

    fixture.send(ViewEvent::RowActivate(2));
    let test = "    #[test]\n    fn a_word() {\n        cut(\"a\");\n    }\n";
    let module = "\n#[cfg(test)]\nmod tests {\n    use super::*;\n";
    assert_eq!(fixture.text(), format!("{TEXT}{module}\n{test}}}\n"));
    assert_eq!(fixture.view().0[2], "A word stays: inserted");
    fixture.send(ViewEvent::RowSelect(0));
    fixture.follow("Insert this test");
    let text = fixture.text();
    assert!(
        text.contains("    use std::rc::Rc;\n") && text.contains("fn nothing()"),
        "{text}"
    );
    assert_eq!(
        fs::read_to_string(fixture.path("parts/lib.rs")).unwrap(),
        TEXT
    );

    fixture.caret("fn a_word() {");
    let refused = fixture.write().unwrap_err().to_string();
    assert!(
        refused.contains("Put the caret in a function that is not a test"),
        "{refused}"
    );
}

#[test]
fn nothing_is_asked_about_a_hidden_file() {
    let mut fixture = Fixture::new("claude");
    fs::create_dir(fixture.path("parts/.secret")).unwrap();
    fs::write(fixture.path("parts/.secret/lib.rs"), TEXT).unwrap();
    fixture.open("parts/.secret/lib.rs");
    fixture.write().unwrap();
    fixture.expect("Claude gets no hidden files");
    assert!(!fixture.path("questions").exists());
}

#[test]
fn all_that_pass_are_inserted_at_once() {
    let mut fixture = Fixture::new("claude");
    let test = |name: &str| format!("#[test]\nfn {name}() {{}}");
    let tests = ["one", "wrong", "two"].map(test);
    fixture.answer(&[], &tests.each_ref().map(|code| ("", code.as_str())));
    fixture.write().unwrap();
    fixture.expect("Insert all that pass");
    fixture.follow("Insert all that pass");
    let text = fixture.text();
    assert!(text.contains("fn one()") && text.contains("fn two()") && !text.contains("wrong"));
    // Others are asked for, and what is not saved goes along.
    fixture.answer(&[], &[("", &test("one"))]);
    fixture.follow("Ask for others");
    fixture.expect(&markdown_text("There is a `one` already"));
    let questions = fs::read_to_string(fixture.path("questions")).unwrap();
    assert_eq!(questions.lines().count(), 2);
}

/// The file with the tests is not open, so it is opened for them.
#[test]
fn tests_go_into_the_file_that_the_others_are_in() {
    let mut fixture = Fixture::new("claude");
    let tests = "use super::*;\n\n#[test]\nfn old() {}\n";
    fs::write(fixture.path("parts/tests.rs"), tests).unwrap();
    let session = fixture.session();
    let declare = |fixture: &mut Fixture, module: &str| {
        let text = format!("{TEXT}\n#[cfg(test)]\n{module}\n");
        (session.replace(session.revision(), text.as_str().into(), None)).unwrap();
        fixture.caret("text\n");
    };
    // What is outside of the project stays as it is.
    fs::write(fixture.path("outside.rs"), tests).unwrap();
    declare(&mut fixture, "#[path = \"../outside.rs\"]\nmod tests;");
    fixture.write().unwrap();
    fixture.settle("the tests are outside", |fixture| {
        let status = fixture.platform.shell().status();
        status.contains("outside of the project")
    });
    declare(&mut fixture, "mod tests;");
    let new = "#[test]\nfn new() {\n    cut(\"\");\n}";
    fixture.answer(
        &["use std::rc::Rc;"],
        &[("New", new), ("Old", "#[test]\nfn old() {}")],
    );
    fixture.write().unwrap();
    fixture.expect("Insert this test");
    assert_eq!(fixture.view().0, ["New: passes", "Old: did not run"]);
    let question = fs::read_to_string(fixture.path("questions")).unwrap();
    assert!(
        question.contains("use super::*;") && question.contains("mod tests;"),
        "{question}"
    );

    fixture.follow("Insert this test");
    fixture.settle("the test is in its file", |fixture| {
        let document = fixture.platform.shell().active_document();
        let session = document.and_then(|document| document.provider.session());
        session.is_some_and(|session| {
            session.path().ends_with("tests.rs") && session.text().to_string().contains("fn new()")
        })
    });
    let import = "use std::rc::Rc;";
    let expected = tests.replace("\n\n", &format!("\n{import}\n\n"));
    assert_eq!(fixture.text(), format!("{expected}\n{new}\n"));
    assert_eq!(fixture.view().0[0], "New: inserted");
}

#[test]
fn the_user_chooses_who_writes_and_can_stop() {
    let mut fixture = Fixture::new("none");
    fixture.write().unwrap();
    fixture.expect("Use Claude");
    assert!(!fixture.path("questions").exists());
    fixture.follow("Use Claude");
    fixture.expect("Claude (sonnet) reads the code…");
    fixture.follow("Stop");
    fixture.expect("You stopped this");
    assert_eq!(purposes(&fixture), ["Tests for a function"]);

    // The icon in the status bar does the same.
    fixture.follow("Try again");
    fixture.expect("Claude (sonnet) reads the code…");
    let stop = CommandId::literal(retrowork_assistant::COMMAND_STOP);
    fixture.platform.execute(&stop, None).unwrap();
    fixture.expect("You stopped this");
}

#[test]
fn a_project_that_does_not_compile_is_named_as_the_reason() {
    let mut fixture = Fixture::new("claude");
    let session = fixture.session();
    let text = TEXT.replace("    text", "    broken(text)");
    (session.replace(session.revision(), text.into(), None)).unwrap();
    fixture.caret("broken(text)\n");
    fixture.answer(&[], &[("It works", "#[test]\nfn works() {}")]);
    fixture.write().unwrap();
    fixture.expect("The project does not compile");
    fixture.expect("Try again");
}
