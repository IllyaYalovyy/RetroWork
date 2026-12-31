//! The Tests of This Line module through the platform's public API, with a build
//! tool that only pretends to run tests.

use retrowork_host::{
    files::Files,
    place::Place,
    work::{Cancellation, Works},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use retrowork_editor::{DOCUMENT_SOURCE, EditorModule};
use retrowork_host::task::{Captured, OutputLine, ProcessSpec};
use retrowork_line_tests::{COMMAND_RUN, COMMAND_SHOW, LineTestsModule, VIEW_TESTS};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandId, Dependency, DocumentKind, Module,
    ModuleManifest, Platform, TextPoint, ViewContent, ViewEvent, ViewId, ViewTarget,
    document_session::DocumentSession,
};
use retrowork_projects::{
    ActionDefinition, ActionId, COMMAND_OPEN, CoveringNews, CoveringTest, FindCoveringTests,
    Language, Location, OutputReader, Project, ProjectProvider, ProjectRegistry, ProjectsModule,
    Request, Scope, Target, TargetKind, Unit, VIEW_OUTPUT,
    model::{PackageDependency, WorkspaceDetails},
    share_language, share_provider,
};
use semver::Version;
use serde_json::json;

/// A line with a colon is code. The tests that run it are behind that.
const SHOP: &str = "\
the shop
price: few many flow sums
cheap: few
dear: many
greeting:
test few
test many
";

/// The targets with tests, by their packages: the names of the tests, and the file.
const TESTS: [(&str, &str, &str, &[&str]); 3] = [
    ("shop", "lib", "shop/lib.txt", &["few", "many", "lost"]),
    ("shop", "flow", "shop/flow.txt", &["flow"]),
    ("till", "till", "till/lib.txt", &["sums"]),
];

/// Every folder is a project with the package `shop`, and `till` that uses it.
struct Made;

impl ProjectProvider for Made {
    // The action for coverage belongs to a provider with this id.
    fn id(&self) -> &'static str {
        "cargo"
    }
    fn name(&self) -> &'static str {
        "Made"
    }
    fn actions(&self) -> &'static [ActionDefinition] {
        &[
            ActionDefinition {
                id: "test",
                title: "Test",
            },
            ActionDefinition {
                id: "cargo.coverage",
                title: "Test with Coverage",
            },
        ]
    }
    fn detect(&self, _: &Files, directory: &Path) -> bool {
        directory.join("shop").is_dir()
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
        let names = ["shop", "till"];
        let shop = PackageDependency {
            name: "shop".into(),
            version: String::new(),
            source: String::new(),
            features: Vec::new(),
            kind: "normal".into(),
            package: Some("shop".into()),
            file: None,
        };
        let targets = |package| {
            let targets = TESTS.iter().filter(move |(owner, ..)| *owner == package);
            let target = |(_, name, file, _): &(&str, &str, &str, _)| Target {
                id: (*name).into(),
                name: (*name).into(),
                kind: match *name {
                    "flow" => TargetKind::Test,
                    _ => TargetKind::Library,
                },
                source: Some(directory.join(file)),
            };
            targets.map(target).collect()
        };
        Ok(Project {
            provider: "cargo".into(),
            name: "goods".into(),
            root: directory.to_owned(),
            units: names
                .map(|name| Unit {
                    id: name.into(),
                    name: name.into(),
                    version: None,
                    manifest: directory.join(name).join("build"),
                    targets: targets(name),
                    features: Vec::new(),
                })
                .into(),
            workspace: Some(WorkspaceDetails {
                package_ids: names.map(|name| (name.into(), name.into())).into(),
                members: [("till".into(), vec![shop])].into(),
                ..WorkspaceDetails::default()
            }),
        })
    }
    fn availability(&self, _: &Project, _: &ActionId, _: &Scope) -> Result<(), String> {
        Ok(())
    }
    fn reads_sources(&self, _: &ActionId) -> bool {
        true
    }
    fn plan(&self, project: &Project, request: &Request<'_>) -> Result<ProcessSpec, String> {
        let mut spec = ProcessSpec::new("echo", &project.root);
        if *request.action == ActionId::COVERAGE {
            spec = spec.args(request.scope.units());
        }
        Ok(spec.args(request.arguments))
    }
    fn select_tests(
        &self,
        _: &[String],
        _: &Scope,
        tests: &[String],
    ) -> Result<Vec<String>, String> {
        Ok(tests.to_vec())
    }
    fn output_reader<'a>(&'a self, _: &'a Files, _: &'a Project) -> Box<dyn OutputReader + 'a> {
        Box::new(|_: &OutputLine| Vec::new())
    }

    /// Says after the first test that it goes on only once `hold` is gone. Nothing
    /// is built as long as the source has the word `broken`.
    fn covering_tests(
        &self,
        _: &Place,
        asked: &FindCoveringTests,
        stop: &Cancellation,
        tell: &(dyn Fn(CoveringNews) + Sync),
    ) -> Result<(), String> {
        assert!(asked.file.ends_with("shop/lib.txt"), "{:?}", asked.file);
        let (root, units) = (&asked.project.root, &asked.spec.args);
        let path = root.join("shop/lib.txt");
        let text = fs::read_to_string(&path).unwrap();
        tell(CoveringNews::Building("Compiling shop".into()));
        if text.contains("broken") {
            return Err("The code does not compile: nobody knows `broken`".into());
        }
        let targets = TESTS
            .iter()
            .filter(|(unit, ..)| units.iter().any(|it| it == unit));
        let tests: Vec<_> = targets
            .flat_map(|(unit, target, _, tests)| tests.iter().map(move |test| (unit, target, test)))
            .collect();
        tell(CoveringNews::Built {
            tests: tests.len(),
            sources: vec![(path.canonicalize().unwrap(), text.clone())],
        });
        for (unit, target, test) in tests {
            let code = text.lines().enumerate().filter_map(|(row, line)| {
                let (_, tests) = line.split_once(':')?;
                Some((row..row + 1, tests.split(' ').any(|name| name == *test)))
            });
            let lines = vec![(path.canonicalize().unwrap(), code.collect())];
            tell(CoveringNews::Ran(CoveringTest {
                name: (*test).into(),
                scope: Scope::Target {
                    unit: (*unit).into(),
                    target: (*target).into(),
                },
                passed: *test != "many",
                lines: match *test {
                    "lost" => Err("it ended without a word".into()),
                    _ => Ok(lines),
                },
            }));
            while root.join("hold").exists() && !stop.is_cancelled() {
                thread::sleep(Duration::from_millis(5));
            }
            if stop.is_cancelled() {
                return Err("This was stopped".into());
            }
        }
        Ok(())
    }
}

struct MadeModule;

impl Module for MadeModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.made", "Made", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }
    fn works(&self, works: &mut Works) {
        share_provider(works, Arc::new(Made));
        let language = Language {
            tested_code: str::to_owned,
            test_files: |_, _| Default::default(),
            rule: |_, _| None,
            test_place: |_, main, name, read| {
                let declared = format!("test {name}");
                let row = read(main)?.lines().position(|line| line == declared)?;
                Some(Location {
                    file: main.to_owned(),
                    line: row + 1,
                    column: 1,
                })
            },
            module_parts: |_, _, _| Vec::new(),
        };
        share_language(works, "txt", language);
    }
    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        (cx.require_service::<ProjectRegistry>()?).register(cx, Arc::new(Made))
    }
}

struct Fixture {
    root: PathBuf,
    platform: Platform,
    _folder: tempfile::TempDir,
}

impl Fixture {
    /// Opens the project, with the caret in the first line of the shop.
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap().join("goods");
        for (name, text) in [
            ("shop/lib.txt", SHOP),
            ("shop/flow.txt", "\n\ntest flow\n"),
            ("till/lib.txt", "test sums\n"),
        ] {
            fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
            fs::write(root.join(name), text).unwrap();
        }
        let mut platform = Platform::builder()
            .module(EditorModule)
            .module(ProjectsModule::default())
            .module(MadeModule)
            .module(LineTestsModule)
            .build();
        for module in platform.modules().iter() {
            assert!(module.is_active(), "{module:?}");
        }
        let open = json!({ "directory": root });
        (platform.execute(&CommandId::literal(COMMAND_OPEN), Some(&open))).unwrap();
        let mut fixture = Self {
            root,
            platform,
            _folder: folder,
        };
        fixture.open("shop/lib.txt");
        fixture.settle("the project is open", |fixture| {
            fixture.reason(COMMAND_SHOW).is_none()
        });
        fixture
    }

    fn open(&mut self, name: &str) {
        let path = self.root.join(name);
        (self.platform.shell_mut()).open_document(
            DocumentKind::literal(DOCUMENT_SOURCE),
            path.to_str().unwrap(),
        );
        self.platform.flush_requests().unwrap();
        self.settle("the file is open", |fixture| {
            fixture
                .session()
                .is_some_and(|session| session.path() == path)
        });
    }

    fn session(&self) -> Option<DocumentSession> {
        self.platform.shell().active_document()?.provider.session()
    }

    /// Why the command cannot run now.
    fn reason(&self, command: &'static str) -> Option<String> {
        self.platform
            .command_disabled_reason(&CommandId::literal(command), None)
    }

    fn execute(&mut self, command: &'static str) {
        self.platform
            .execute(&CommandId::literal(command), None)
            .unwrap();
    }

    /// Selects the text from the start of one line to the start of another one, as
    /// people count them. Puts the caret there if they are the same.
    fn select(&mut self, from: usize, to: usize) {
        let session = self.session().unwrap();
        let text = session.text().to_string();
        let start = |line: usize| {
            text.split_inclusive('\n')
                .take(line - 1)
                .map(str::len)
                .sum()
        };
        session.set_selection(TextPoint::new(to, 1), start(from)..start(to));
    }

    fn edit(&mut self, text: &str) {
        let session = self.session().unwrap();
        session
            .replace(session.revision(), text.into(), None)
            .unwrap();
    }

    fn send(&mut self, event: ViewEvent) {
        let view = ViewTarget::View(ViewId::literal(VIEW_TESTS));
        self.platform.view_event(&view, event).unwrap();
        self.platform.flush_requests().unwrap();
    }

    fn follow(&mut self, link: &str) {
        let text = self.view().1;
        let address = (text.split_once(&format!("[{link}](")))
            .and_then(|(_, rest)| rest.split_once(')'))
            .unwrap_or_else(|| panic!("no link {link:?} in {text:?}"));
        self.send(ViewEvent::OpenLink(address.0.to_owned()));
    }

    /// The rows of the list, and the text around them.
    fn view(&self) -> (Vec<String>, String) {
        match self
            .platform
            .view_content(&ViewId::literal(VIEW_TESTS))
            .unwrap()
        {
            ViewContent::TableText(table, text) => {
                let rows = table.rows.iter().map(|row| row.cells.join(", "));
                let text = text.text.replace('\\', "");
                (rows.collect(), format!("{}\n{text}", table.summary))
            }
            ViewContent::Markdown(text) => {
                let header = text.header.map_or(text.empty_hint, |header| header.text);
                let text = text.text.replace('\\', "");
                (Vec::new(), format!("{header}\n{text}"))
            }
            other => panic!("{other:?}"),
        }
    }

    /// The first line of the view.
    fn summary(&self) -> String {
        self.view().1.lines().next().unwrap().to_owned()
    }

    #[track_caller]
    fn settle(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out: {what}: {:?} {:?}",
                self.view(),
                self.platform.shell().status()
            );
            self.platform.pump();
            self.platform.flush_requests().unwrap();
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[track_caller]
    fn expect(&mut self, text: &str) {
        self.settle(text, |fixture| fixture.view().1.contains(text));
    }

    /// Looks for the tests of the package itself and waits until all of them ran.
    fn look(&mut self) {
        self.select(2, 2);
        self.execute(COMMAND_SHOW);
        self.expect("3 tests run line 2 of lib.txt\n");
        assert_eq!(self.platform.shell().status(), "");
    }
}

#[test]
fn the_list_follows_the_caret_and_the_selection() {
    let mut fixture = Fixture::new();
    fixture.select(2, 2);
    let (rows, text) = fixture.view();
    assert!(rows.is_empty() && text.starts_with("Tests that run line 2 of lib.txt\n"));
    assert!(text.contains("[Look for the tests]"), "{text}");
    assert!(
        fixture
            .reason(COMMAND_RUN)
            .unwrap()
            .contains("No test is known")
    );

    fixture.look();
    assert!(fixture.platform.shell().is_view_shown(VIEW_TESTS));
    let (rows, text) = fixture.view();
    // Those that run the least code are first.
    let all = [
        "flow, test flow, passes",
        "few, lib lib, passes",
        "many, lib lib, fails",
    ];
    assert_eq!(rows, all);
    assert!(text.contains("flow runs 1 line of shop."), "{text}");
    assert!(
        text.contains("what 1 test runs. lost: it ended without a word"),
        "{text}"
    );
    fixture.send(ViewEvent::RowSelect(2));
    let text = fixture.view().1;
    assert!(
        text.contains("many runs 2 lines of shop. It fails when it runs by itself."),
        "{text}"
    );

    fixture.select(4, 4);
    assert_eq!(fixture.summary(), "1 test runs line 4 of lib.txt");
    fixture.select(3, 5);
    assert_eq!(fixture.summary(), "2 tests run lines 3 to 4 of lib.txt");
    fixture.select(5, 5);
    assert_eq!(fixture.summary(), "No test of shop runs line 5 of lib.txt");
    fixture.select(1, 1);
    assert_eq!(
        fixture.summary(),
        "There is no code to run in line 1 of lib.txt"
    );

    // The tests of the package that uses it are looked at on request.
    fixture.select(2, 2);
    fixture.follow("Look in the 1 package that uses shop");
    fixture.expect("4 tests run line 2 of lib.txt\n");
    assert_eq!(fixture.view().0[1], "sums, lib till, passes");
    fixture.select(5, 5);
    let nobody = "No test of shop or of what uses it runs line 5 of lib.txt";
    assert_eq!(fixture.summary(), nobody);
    assert!(
        fixture
            .view()
            .1
            .contains("[Look again in the 1 package that uses shop]")
    );

    // Another file of the package has nothing to run. One outside is not known.
    fixture.open("shop/flow.txt");
    let other = "The tests were built before line 1 of flow.txt was written";
    assert_eq!(fixture.summary(), other);
}

#[test]
fn edited_lines_keep_the_tests_that_ran_before() {
    let mut fixture = Fixture::new();
    fixture.look();
    fixture.edit(&SHOP.replace("price", "new\nprice"));
    fixture.select(3, 3);
    assert_eq!(
        fixture.summary(),
        "3 tests ran line 3 of lib.txt before the file changed"
    );
    fixture.select(2, 2);
    let new = "The tests were built before line 2 of lib.txt was written";
    assert_eq!(fixture.summary(), new);
    fixture.edit(&SHOP.replace("cheap", "cheaper"));
    fixture.select(3, 3);
    let edited = "1 test ran the code at line 3 of lib.txt before it changed";
    assert_eq!(fixture.summary(), edited);
    // Something new between two lines that a test ran belongs to that test.
    fixture.edit(&SHOP.replace("cheap", "new\ncheap"));
    fixture.select(3, 3);
    assert_eq!(fixture.summary(), edited);

    // The file is saved before the tests are built again.
    fixture.follow("Look again");
    fixture.select(2, 2);
    fixture.expect("3 tests run line 2 of lib.txt\n");
    let saved = fs::read_to_string(fixture.root.join("shop/lib.txt")).unwrap();
    assert!(saved.contains("new\ncheap"), "{saved}");
}

#[test]
fn a_search_shows_what_it_knows_until_it_is_stopped() {
    let mut fixture = Fixture::new();
    let hold = fixture.root.join("hold");
    fs::write(&hold, "").unwrap();
    fixture.select(2, 2);
    fixture.execute(COMMAND_SHOW);
    fixture.expect("1 test runs line 2 of lib.txt so far\n");
    let text = fixture.view().1;
    assert!(text.contains("1 of 4 tests ran"), "{text}");
    // The command shows it again and starts nothing.
    fixture.execute(COMMAND_SHOW);
    fixture.follow("Stop");
    fixture.expect("This was stopped");
    let (rows, text) = fixture.view();
    assert_eq!(rows, ["few, lib lib, passes"]);
    assert!(
        text.contains("This was stopped. 1 of 4 tests ran"),
        "{text}"
    );

    // What was known stays while the tests are built again, and also if the code
    // does not compile any more.
    fixture.edit(&SHOP.replace("dear", "broken"));
    fixture.follow("Look again");
    fixture.expect("nobody knows");
    assert_eq!(
        fixture.summary(),
        "1 test ran line 2 of lib.txt before the file changed"
    );

    // The program ends while a search runs.
    fixture.edit(SHOP);
    fixture.follow("Look again");
    fixture.expect("1 of 4 tests ran");
    drop(fixture);
}

#[test]
fn listed_tests_are_opened_and_run() {
    let mut fixture = Fixture::new();
    fixture.look();
    // The list stays while the caret is in the test that was opened from it.
    fixture.send(ViewEvent::RowActivate(0));
    let test = fixture.root.join("shop/flow.txt");
    fixture.settle("the test is open", |fixture| {
        (fixture.session()).is_some_and(|session| session.path() == test)
    });
    fixture.settle("the caret is in it", |fixture| {
        fixture.session().unwrap().cursor() == TextPoint::new(3, 1)
    });
    assert_eq!(fixture.summary(), "3 tests run line 2 of lib.txt");
    assert_eq!(fixture.view().0.len(), 3);
    fixture.select(1, 1);
    assert!(fixture.view().0.is_empty());

    fixture.open("shop/lib.txt");
    fixture.select(2, 2);
    fixture.execute(COMMAND_RUN);
    fixture.settle("the tests ran", |fixture| {
        let output = fixture.platform.view_content(&ViewId::literal(VIEW_OUTPUT));
        let Some(ViewContent::Text(output)) = output else {
            return false;
        };
        (output.lines.iter()).any(|line| line.text == "> echo few flow many")
    });
}

#[test]
fn a_file_without_a_project_has_no_tests() {
    let mut fixture = Fixture::new();
    let other = tempfile::NamedTempFile::with_suffix(".txt").unwrap();
    fixture.open(other.path().to_str().unwrap());
    let reason = "Open a source file of a project first";
    assert_eq!(fixture.reason(COMMAND_SHOW).as_deref(), Some(reason));
    assert_eq!(fixture.reason(COMMAND_RUN).as_deref(), Some(reason));
    assert!(
        fixture
            .view()
            .1
            .starts_with("Put the caret in code of a project")
    );
}
