//! Cargo support against real `cargo` on copies of the fixture projects in
//! `fixtures/projects`. The fixtures use only local dependencies, so nothing is
//! downloaded; Cargo runs offline.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use retrowork_cargo::{CargoModule, CargoProvider};
use retrowork_host::{
    files::{Access, Files, Guarded},
    place::Place,
    task::{Captured, OutputLine, ProcessSpec, capture},
    work::{Cancellation, Works},
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandId, Dependency, FieldInput, FieldValue, Module,
    ModuleManifest, Platform, RowKind, TextModel, TextPoint, TreeModel, TreeNode, ViewContent,
    ViewEvent, ViewId, ViewTarget, here,
    test_support::write_script,
    trial::{Trial, TrialSpace},
    workspace_edit::{Captured as CapturedFile, Target},
};
use retrowork_projects::{
    ActionId, BuildConfiguration, COMMAND_BUILD, COMMAND_RERUN_FAILED, COMMAND_RERUN_TESTS,
    COMMAND_RUN, COMMAND_SAVE_TESTS, COMMAND_SELECT_BUILD, COMMAND_SELECT_RUN, COMMAND_SELECT_TEST,
    COMMAND_STOP, COMMAND_TEST, CoveringNews, FindCoveringTests, Interpretation, Project,
    ProjectProvider, ProjectRegistry, ProjectWorkspace, ProjectsModule, Request, Scope,
    SettingField, Severity, TargetKind, TestOutcome, Tools, VIEW_CONFIGURATIONS, VIEW_FILES,
    VIEW_OUTPUT, VIEW_TESTS, VIEW_TREE, share_provider,
    trial::{Limits, TestPlan},
};
use semver::Version;

/// Variables of the test run that must not reach the Cargo under test: the
/// coverage tool instruments this process, and a shared target directory
/// would mix fixture builds with this workspace's.
const ISOLATED: &[&str] = &[
    "RUSTFLAGS",
    "CARGO_ENCODED_RUSTFLAGS",
    "RUSTDOCFLAGS",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "CARGO_TARGET_DIR",
    "CARGO_BUILD_TARGET_DIR",
    "LLVM_PROFILE_FILE",
    "CARGO_LLVM_COV",
    "CARGO_LLVM_COV_BUILD_DIR",
    "CARGO_LLVM_COV_SHOW_ENV",
    "CARGO_LLVM_COV_TARGET_DIR",
    "__CARGO_LLVM_COV_RUSTC_WRAPPER",
    "__CARGO_LLVM_COV_RUSTC_WRAPPER_COVERAGE_TARGET",
    "__CARGO_LLVM_COV_RUSTC_WRAPPER_CRATE_NAMES",
    "__CARGO_LLVM_COV_RUSTC_WRAPPER_HOST",
    "__CARGO_LLVM_COV_RUSTC_WRAPPER_PRE_EXISTING",
    "__CARGO_LLVM_COV_RUSTC_WRAPPER_RUSTFLAGS",
];

fn isolate(mut spec: ProcessSpec) -> ProcessSpec {
    spec.env_remove
        .extend(ISOLATED.iter().map(|name| (*name).to_owned()));
    spec.env.insert("CARGO_NET_OFFLINE".into(), "true".into());
    spec
}

/// Runs all tests of the package `sum` at `root`.
fn plan(root: &Path) -> TestPlan {
    TestPlan {
        spec: isolate(ProcessSpec::new("cargo", root).args(["test", "--message-format=json"])),
        project: Arc::new(Project {
            provider: "cargo".into(),
            name: "sum".into(),
            root: root.into(),
            units: Vec::new(),
            workspace: None,
        }),
    }
}

/// Prepares a trial for tests in `root` that takes up space in `space`.
fn trial(root: &Path, space: &Path) -> Trial {
    let mut works = Works::default();
    share_provider(&mut works, Arc::new(CargoProvider));
    works.share(TrialSpace(space.into()));
    Trial::new(&Place::this_computer(works), root).unwrap()
}

/// As in most containers.
#[test]
fn a_system_that_keeps_no_tests_apart_is_named_as_the_reason() {
    let folder = tempfile::tempdir().unwrap();
    let [root, tools] = ["sum", "tools"].map(|name| {
        let folder = folder.path().join(name);
        fs::create_dir(&folder).unwrap();
        folder
    });
    let refuses = "echo 'unshare: unshare failed: Operation not permitted' >&2; exit 1";
    write_script(&tools.join("unshare"), refuses);
    let mut plan = plan(&root);
    let tools = format!("{}:/usr/bin:/bin", tools.display());
    plan.spec.env.insert("PATH".into(), tools);
    let limits = Limits {
        build: Duration::from_secs(60),
        tests: Duration::from_secs(60),
    };
    let ended = plan.run(&trial(&root, folder.path()), limits, &Default::default());
    let reason = "Tests cannot run apart from your files on this system: unshare failed: \
                  Operation not permitted";
    assert_eq!(ended.unwrap_err(), reason);
}

/// Runs the tests of a file as if it had another text. The file and what was
/// built from it stay as they are.
#[test]
fn tests_run_with_another_text_than_the_file_has() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap().join("sum");
    fs::create_dir_all(root.join("src")).unwrap();
    let manifest = "[package]\nname = \"sum\"\nedition = \"2024\"\n";
    fs::write(root.join("Cargo.toml"), manifest).unwrap();
    let code = |sum: &str| {
        format!(
            "pub fn sum(a: u8, b: u8) -> u8 {{\n    {sum}\n}}\n\n#[test]\nfn adds() {{\n    \
             println!(\"now\");\n    assert_eq!(sum(1, 2), 3);\n}}\n\n#[test]\nfn is_there() {{}}\n"
        )
    };
    let file = root.join("src/lib.rs");
    fs::write(&file, code("a + b")).unwrap();
    let plan = plan(&root);
    let trial = trial(&root, folder.path());
    let mut limits = Limits {
        build: Duration::from_secs(60),
        tests: Duration::from_secs(60),
    };
    let run_for = |sum: &str, limits| {
        trial.set(Path::new("src/lib.rs"), &code(sum)).unwrap();
        plan.run(&trial, limits, &Default::default()).unwrap()
    };
    let run = |sum: &str| run_for(sum, limits);
    let good = run("a + b");
    assert!(good.succeeded && good.errors.is_empty(), "{good:?}");
    assert!(good.took.is_some() && !good.hangs);
    assert_eq!(good.tests.len(), 2);
    let wrong = run("a - b");
    let failed: Vec<_> = (wrong.tests.iter())
        .filter(|test| test.outcome == TestOutcome::Failed)
        .collect();
    assert_eq!(failed.len(), 1, "{wrong:?}");
    assert_eq!(failed[0].name, "adds");
    assert!(failed[0].output.contains("now"), "{}", failed[0].output);
    let broken = run("a + c");
    assert!(!broken.succeeded && broken.tests.is_empty() && broken.took.is_none());
    let place = broken.errors[0].location.as_ref().unwrap();
    assert_eq!((place.line, &place.file), (2, &file));
    // All tests of a program end with it.
    let crashed = run("{ let _ = (a, b); std::process::abort() }");
    assert!(!crashed.succeeded && crashed.errors.is_empty() && crashed.took.is_some());
    assert!(crashed.last_words.contains("SIGABRT"), "{crashed:?}");
    limits.tests = Duration::from_millis(200);
    let endless = run_for("{ let _ = (a, b); loop {} }", limits);
    assert!(endless.hangs && !endless.succeeded, "{endless:?}");
    assert!(!root.join("target").exists());
    assert_eq!(fs::read_to_string(&file).unwrap(), code("a + b"));
}

/// The files of a package `shop`, whose program a test starts, and of `till`, which
/// uses it.
const SHOP: [(&str, &str); 7] = [
    (
        "Cargo.toml",
        "[workspace]\nmembers = [\"shop\", \"till\"]\nresolver = \"3\"\n",
    ),
    (
        "shop/Cargo.toml",
        "[package]\nname = \"shop\"\nedition = \"2024\"\n",
    ),
    (
        "shop/src/lib.rs",
        r#"pub fn price(count: u32) -> u32 {
    if count > 9 {
        return count * 9;
    }
    count * 10
}

pub fn greeting() -> &'static str {
    "Hello"
}

#[cfg(test)]
mod tests {
    use super::price;

    #[test]
    fn few() {
        assert_eq!(price(2), 20);
    }

    #[test]
    fn many() {
        assert_eq!(price(10), 100);
    }

    #[test]
    #[ignore]
    fn nobody_runs_this() {}
}
"#,
    ),
    (
        "shop/src/main.rs",
        "fn main() {\n    println!(\"{}\", shop::greeting());\n}\n",
    ),
    (
        "shop/tests/program.rs",
        r#"#[test]
fn greets() {
    let mut program = std::process::Command::new(env!("CARGO_BIN_EXE_shop"));
    assert_eq!(program.output().unwrap().stdout, b"Hello\n");
}
"#,
    ),
    (
        "till/Cargo.toml",
        "[package]\nname = \"till\"\nedition = \"2024\"\n\n[dependencies]\nshop = { path = \"../shop\" }\n",
    ),
    (
        "till/src/lib.rs",
        "#[test]\nfn sums() {\n    assert_eq!(shop::price(1) + shop::price(2), 30);\n}\n",
    ),
];

/// Each test runs by itself and tells which lines it ran. Those that a program of
/// the package ran for it are among them.
#[test]
fn each_test_tells_the_lines_that_it_runs() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    for (name, text) in SHOP {
        fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
        fs::write(root.join(name), text).unwrap();
    }
    let here = here();
    let mut ask = |spec: &ProcessSpec| {
        capture(
            &here,
            &isolate(spec.clone()),
            10 << 20,
            Duration::from_secs(60),
        )
    };
    let mut tools = Tools::new(here.files(), &mut ask);
    let provider = CargoProvider;
    let discovery = tools.query(&provider.discovery(&root)).unwrap();
    let project = Arc::new((provider.parse_discovery(here.files(), &root, &discovery)).unwrap());
    let facts = provider.configuration_facts(&project, &mut tools).unwrap();
    let unit = |name: &str| {
        let unit = project.units.iter().find(|unit| unit.name == name);
        unit.unwrap().id.clone()
    };
    let source = root.join("shop/src/lib.rs");
    let covering = |package: &str, stop: &Cancellation| {
        let scope = Scope::Units(vec![unit(package)]);
        let request = Request {
            action: &ActionId::COVERAGE,
            scope: &scope,
            arguments: &[],
            build: None,
            working_directory: None,
            in_terminal: false,
            facts: &facts,
        };
        let asked = FindCoveringTests {
            project: Arc::clone(&project),
            build: None,
            facts: facts.clone(),
            spec: isolate(provider.plan(&project, &request).unwrap()),
            file: source.clone(),
        };
        let news = Mutex::new(Vec::new());
        let ended = provider.covering_tests(&here, &asked, stop, &|told| {
            news.lock().unwrap().push(told);
        });
        (ended, news.into_inner().unwrap())
    };
    // Whether each test passed, and which lines of the library it ran without
    // those of the tests. Lines are counted from zero.
    let ran = |news: &[CoveringNews]| -> BTreeMap<String, (bool, Vec<usize>)> {
        let tests = news.iter().filter_map(|news| match news {
            CoveringNews::Ran(test) => Some(test),
            _ => None,
        });
        tests
            .map(|test| {
                let files = test.lines.as_ref().unwrap().iter();
                let runs = files
                    .filter(|(path, _)| *path == source)
                    .flat_map(|(_, runs)| runs);
                let lines = runs
                    .filter(|(_, ran)| *ran)
                    .flat_map(|(lines, _)| lines.clone());
                let lines = lines.filter(|line| *line < 10).collect();
                (test.name.clone(), (test.passed, lines))
            })
            .collect()
    };

    let going_on = Cancellation::default();
    let (ended, news) = covering("shop", &going_on);
    ended.unwrap();
    let building = |news: &CoveringNews| matches!(news, CoveringNews::Building(doing) if doing.contains("shop"));
    assert!(news.iter().any(building), "{news:?}");
    let built = news.iter().find_map(|news| match news {
        CoveringNews::Built { tests, sources } => Some((*tests, sources)),
        _ => None,
    });
    let (count, sources) = built.unwrap();
    assert_eq!(count, 3);
    let files: Vec<_> = sources.iter().map(|(path, _)| path.clone()).collect();
    let expected = [
        "shop/src/lib.rs",
        "shop/src/main.rs",
        "shop/tests/program.rs",
    ];
    assert_eq!(files, expected.map(|name| root.join(name)));
    let tests = ran(&news);
    let names: Vec<_> = tests.keys().map(String::as_str).collect();
    assert_eq!(names, ["greets", "tests::few", "tests::many"]);
    let (passed, few) = &tests["tests::few"];
    assert!(*passed && few.contains(&1) && few.contains(&4), "{few:?}");
    assert!(!few.contains(&2) && !few.contains(&8), "{few:?}");
    let (passed, many) = &tests["tests::many"];
    assert!(
        !passed && many.contains(&2) && !many.contains(&4),
        "{many:?}"
    );
    let (passed, greets) = &tests["greets"];
    assert!(
        *passed && greets.contains(&8) && !greets.contains(&1),
        "{greets:?}"
    );

    // The tests of another package run the same code.
    let (ended, news) = covering("till", &going_on);
    ended.unwrap();
    let tests = ran(&news);
    assert_eq!(tests.len(), 1);
    assert!(tests["sums"].0 && tests["sums"].1.contains(&4), "{tests:?}");

    let stopped = Cancellation::default();
    stopped.cancel();
    let (ended, news) = covering("shop", &stopped);
    assert_eq!(ended.unwrap_err(), "This was stopped");
    assert!(ran(&news).is_empty());

    let broken = fs::read_to_string(&source)
        .unwrap()
        .replace("count * 10", "all * 10");
    fs::write(&source, broken).unwrap();
    let error = covering("shop", &going_on).0.unwrap_err();
    assert!(error.starts_with("The code does not compile: "), "{error}");
    assert!(error.ends_with("(lib.rs:5)"), "{error}");
}

/// The real provider, with the test's environment isolation added.
struct Isolated(CargoProvider, IsolatedCargo);

/// Holds a dirty launch inside its membership scan until the test releases it.
struct HeldScan {
    entered: std::sync::mpsc::Sender<retrowork_host::work::Cancellation>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    finished: std::sync::mpsc::Sender<Result<(), String>>,
}

impl ProjectProvider for Isolated {
    fn actions(&self) -> &'static [retrowork_projects::ActionDefinition] {
        if self.1.coverage_export.is_some() {
            self.0.actions()
        } else {
            retrowork_projects::STANDARD_ACTIONS
        }
    }
    fn id(&self) -> &'static str {
        self.0.id()
    }
    fn name(&self) -> &'static str {
        self.0.name()
    }
    fn detect(&self, files: &Files, directory: &Path) -> bool {
        self.0.detect(files, directory)
    }
    fn opens_without_configuration(&self) -> bool {
        self.0.opens_without_configuration()
    }
    fn affects_discovery(&self, path: &Path) -> bool {
        self.0.affects_discovery(path)
    }
    fn workspace_manifest(&self, root: &Path) -> Option<PathBuf> {
        self.0.workspace_manifest(root)
    }
    fn manifest_candidates(
        &self,
        files: &Files,
        root: &Path,
        open_paths: &[PathBuf],
        unsaved_paths: &std::collections::BTreeSet<PathBuf>,
        cancellation: &retrowork_host::work::Cancellation,
    ) -> Result<Option<std::collections::BTreeSet<PathBuf>>, String> {
        if let Some(scan) = &self.1.held_scan {
            if unsaved_paths.is_empty() {
                return Err("Clean launch requested a membership scan".into());
            }
            scan.entered.send(cancellation.clone()).unwrap();
            scan.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
        }
        let result =
            self.0
                .manifest_candidates(files, root, open_paths, unsaved_paths, cancellation);
        if let Some(scan) = &self.1.held_scan {
            scan.finished
                .send(result.as_ref().map(|_| ()).map_err(Clone::clone))
                .unwrap();
        }
        result
    }
    fn discovery(&self, directory: &Path) -> ProcessSpec {
        if let Some(count) = &self.1.discovery_calls {
            count.fetch_add(1, Ordering::Relaxed);
        }
        let mut spec = isolate(self.0.discovery(directory));
        if let Some(home) = &self.1.cargo_home {
            spec.env.insert("CARGO_HOME".into(), home.clone());
        }
        spec
    }
    fn parse_discovery(
        &self,
        files: &Files,
        directory: &Path,
        output: &Captured,
    ) -> Result<Project, String> {
        self.0.parse_discovery(files, directory, output)
    }
    fn enrich_discovery(
        &self,
        project: &mut Project,
        invocation: ProcessSpec,
        tools: &mut Tools<'_>,
    ) {
        self.0.enrich_discovery(project, invocation, tools);
    }
    fn logical_roots(&self, project: &Project) -> Vec<retrowork_projects::config::LogicalRoot> {
        self.0.logical_roots(project)
    }
    fn availability(
        &self,
        project: &Project,
        action: &ActionId,
        scope: &Scope,
    ) -> Result<(), String> {
        self.0.availability(project, action, scope)
    }
    fn plan(&self, project: &Project, request: &Request<'_>) -> Result<ProcessSpec, String> {
        self.0.plan(project, request).map(isolate)
    }
    fn typed(&self, spec: &ProcessSpec) -> ProcessSpec {
        self.0.typed(spec)
    }
    fn reads_sources(&self, action: &ActionId) -> bool {
        *action == ActionId::COVERAGE
    }
    fn prepare_coverage(
        &self,
        files: &Files,
        project: &Project,
        build: Option<&BuildConfiguration>,
        spec: &mut ProcessSpec,
    ) -> Result<retrowork_projects::CoverageRead, String> {
        let report = self.0.prepare_coverage(files, project, build, spec)?;
        let output = spec
            .args
            .windows(2)
            .find(|pair| pair[0] == "--output-path")
            .ok_or("Coverage output path missing")?[1]
            .clone();
        let export = self
            .1
            .coverage_export
            .as_ref()
            .ok_or("Coverage fixture missing")?;
        *spec = ProcessSpec::new("sh", &spec.cwd).args([
            "-c",
            r#"while test -f "$1.hold"; do sleep 0.02; done; cp -- "$1" "$2""#,
            "coverage-fixture",
            export
                .to_str()
                .ok_or("Coverage fixture path is not UTF-8")?,
            &output,
        ]);
        Ok(report)
    }
    fn interpret(
        &self,
        files: &Files,
        project: &Project,
        line: &OutputLine,
    ) -> Vec<Interpretation> {
        self.0.interpret(files, project, line)
    }
    fn reports_test_executables(&self) -> bool {
        self.0.reports_test_executables()
    }
    fn select_tests(
        &self,
        arguments: &[String],
        scope: &Scope,
        tests: &[String],
    ) -> Result<Vec<String>, String> {
        self.0.select_tests(arguments, scope, tests)
    }
    fn default_build_configurations(&self, project: &Project) -> Vec<BuildConfiguration> {
        self.0.default_build_configurations(project)
    }
    fn configuration_facts(
        &self,
        project: &Project,
        tools: &mut Tools<'_>,
    ) -> Result<serde_json::Value, String> {
        let files = tools.files();
        let mut query = |spec: &ProcessSpec| tools.query(&isolate(spec.clone()));
        (self.0).configuration_facts(project, &mut Tools::new(files, &mut query))
    }
    fn build_settings(&self, project: &Project, facts: &serde_json::Value) -> Vec<SettingField> {
        self.0.build_settings(project, facts)
    }
    fn check_build_configuration(
        &self,
        project: &Project,
        facts: &serde_json::Value,
        configuration: &BuildConfiguration,
    ) -> Result<(), String> {
        self.0
            .check_build_configuration(project, facts, configuration)
    }
}

#[derive(Clone, Default)]
struct IsolatedCargo {
    discovery_calls: Option<Arc<AtomicUsize>>,
    held_scan: Option<Arc<HeldScan>>,
    cargo_home: Option<String>,
    coverage_export: Option<PathBuf>,
}

impl Module for IsolatedCargo {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.cargo", "Cargo under test", Version::new(1, 0, 0))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }
    fn works(&self, works: &mut Works) {
        share_provider(works, Arc::new(Isolated(CargoProvider, self.clone())));
    }
    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.require_service::<ProjectRegistry>()?
            .register(cx, Arc::new(Isolated(CargoProvider, self.clone())))
    }
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            if entry.file_name() != "target" {
                copy_dir(&entry.path(), &target);
            }
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A private copy of fixture `name`.
fn fixture(name: &str) -> (tempfile::TempDir, PathBuf) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/projects")
        .join(name);
    let directory = tempfile::tempdir().unwrap();
    let copy = directory.path().join(name);
    copy_dir(&source, &copy);
    (directory, copy.canonicalize().unwrap())
}

fn settle(
    platform: &mut Platform,
    what: &str,
    limit: Duration,
    condition: impl Fn(&Platform) -> bool,
) {
    let deadline = Instant::now() + limit;
    while !condition(platform) {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        platform.wait(Duration::from_millis(50));
        platform.pump();
    }
}

fn workspace(platform: &Platform) -> std::rc::Rc<ProjectWorkspace> {
    platform.services().get::<ProjectWorkspace>().unwrap()
}

fn opened(directory: &Path) -> Platform {
    let mut platform = cargo_platform().build();
    open_project(&mut platform, directory);
    platform
}

/// Settings of a user who wants to be asked before a launch saves files.
const ASK_BEFORE_SAVING: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/settings/ask-before-saving.toml"
);

fn cargo_platform() -> retrowork_platform::PlatformBuilder {
    Platform::builder()
        .user_settings(ASK_BEFORE_SAVING)
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::default())
        .module(retrowork_git::GitModule)
        .module(IsolatedCargo::default())
}

/// Opens a folder from the field of the Projects view.
fn open_project(platform: &mut Platform, directory: &Path) {
    platform.shell_mut().show_view(ViewId::literal(VIEW_TREE));
    platform.flush_requests().unwrap();
    platform
        .view_event(
            &ViewTarget::View(ViewId::literal(VIEW_TREE)),
            ViewEvent::InputSubmitted(directory.display().to_string()),
        )
        .unwrap();
    settle(
        platform,
        "cargo metadata finishes",
        Duration::from_secs(60),
        |platform| {
            workspace(platform)
                .project()
                .is_some_and(|project| project.root == directory)
        },
    );
}

#[test]
fn checkout_open_writes_no_metadata_until_a_configuration_is_saved() {
    let (temp, root) = fixture("dependencies");
    let metadata = root.join(".retrowork");
    fs::remove_dir_all(&metadata).unwrap();
    fs::remove_file(root.join("Cargo.lock")).unwrap();
    let manifests = ["Cargo.toml", "app/Cargo.toml", "support/Cargo.toml"]
        .map(|path| (root.join(path), fs::read(root.join(path)).unwrap()));
    let open = |platform: &mut Platform| {
        platform
            .execute(
                &CommandId::literal(retrowork_projects::COMMAND_OPEN),
                Some(&serde_json::json!({ "directory": root })),
            )
            .unwrap();
        settle(
            platform,
            "discovery finishes",
            Duration::from_secs(60),
            |p| !workspace(p).is_discovering(),
        );
    };
    let files = Guarded::disk();
    let start = || {
        cargo_platform()
            .files(Arc::new(files.clone()))
            .state_file(temp.path().join("state.json"))
            .build()
    };
    let mut platform = start();
    open(&mut platform);
    let project = workspace(&platform).project().unwrap();
    assert!(project.unit("support").is_some());
    assert!(!metadata.exists());
    assert!(!root.join("Cargo.lock").exists());
    for (path, before) in manifests {
        assert_eq!(fs::read(path).unwrap(), before);
    }
    select(&mut platform, "unit:support");
    platform
        .begin_shutdown()
        .unwrap()
        .shutdown(Duration::from_secs(10))
        .unwrap();
    drop(platform);

    let mut platform = start();
    settle(
        &mut platform,
        "the checkout is restored",
        Duration::from_secs(60),
        |p| !workspace(p).is_discovering(),
    );
    assert_eq!(platform.shell().status(), "Restored 1 project");
    assert_eq!(workspace(&platform).project().unwrap().root, root);
    assert_eq!(workspace(&platform).scope(), Scope::Unit("support".into()));
    assert!(!metadata.exists());
    assert!(!root.join("Cargo.lock").exists());

    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_RELOAD),
            None,
        )
        .unwrap();
    settle(
        &mut platform,
        "the restored checkout reloads",
        Duration::from_secs(60),
        |p| p.shell().status() == "Reloaded dependencies",
    );
    assert!(
        !platform
            .shell()
            .output()
            .lines()
            .iter()
            .any(|line| line.text.contains("no RetroWork configuration"))
    );
    assert!(!metadata.exists());

    // The first one finds the disk full. It is taken back, and can be made again.
    let folder = metadata.clone();
    let writes = files.pause(move |access, path| {
        access == Access::Change && path.starts_with(&folder) && path.is_file()
    });
    let mark = platform.shell().trace().last_seq();
    create(&mut platform, "new-build", "Third");
    writes.wait(Duration::from_secs(10));
    writes.fail(io::ErrorKind::StorageFull.into());
    settle(
        &mut platform,
        "the failure is told",
        Duration::from_secs(10),
        |p| p.shell().status().starts_with("Cannot change"),
    );
    let status = platform.shell().status();
    let reason = io::Error::from(io::ErrorKind::StorageFull).to_string();
    assert!(status.ends_with(&reason), "{status}");
    let events = platform.shell().trace().since(mark);
    assert!(
        (events.iter()).all(|event| event.kind != "configuration.invalid"),
        "{events:?}"
    );
    assert_eq!(fs::read_dir(&metadata).unwrap().count(), 0);

    create(&mut platform, "new-build", "Third");
    let saved = || retrowork_projects::config::ProjectConfig::load(here().files(), &root).ok();
    settle(
        &mut platform,
        "the configuration is saved",
        Duration::from_secs(10),
        |_| saved().is_some_and(|saved| saved.build.len() == 3),
    );
    let saved = saved().unwrap();
    assert_eq!(saved.provider, "cargo");
    assert_eq!(saved.build.len(), 3);
    open(&mut platform);
    assert_eq!(workspace(&platform).open_projects().len(), 1);
}

#[test]
fn reopening_a_checkout_applies_its_new_shared_name_and_keeps_its_selection() {
    use retrowork_projects::config::{CONFIG_PATH, ProjectConfig};

    let (_temp, root) = fixture("dependencies");
    fs::remove_file(root.join(CONFIG_PATH)).unwrap();
    let mut platform = opened(&root);
    let projects = workspace(&platform);
    assert_eq!(projects.project().unwrap().name, "dependencies");
    select(&mut platform, "unit:support");

    let (_other_temp, other) = fixture("workspace");
    open_project(&mut platform, &other);
    assert_eq!(projects.project().unwrap().root, other);

    let name = "Team Dependencies";
    ProjectConfig::new(name.into(), "cargo".into(), Vec::new())
        .create(here().files(), &root)
        .unwrap();
    for _ in 0..2 {
        open_project(&mut platform, &root);
        settle(
            &mut platform,
            "reopening finishes",
            Duration::from_secs(60),
            |_| !projects.is_discovering(),
        );
        assert_eq!(platform.shell().status(), "Project is already open");
        assert_eq!(projects.scope(), Scope::Unit("support".into()));
        assert_eq!(projects.open_projects().len(), 2);
        let tree = |platform: &Platform| match platform.view_content(&ViewId::literal(VIEW_TREE)) {
            Some(ViewContent::Tree(tree)) => tree,
            _ => panic!("Projects tree is missing"),
        };
        assert_eq!(tree(&platform).selected.as_deref(), Some("p1/unit:support"));
        settle(
            &mut platform,
            "the project has its shared name",
            Duration::from_secs(20),
            |platform| tree(platform).roots[0].display_label() == "Team Dependencies (Cargo)",
        );
    }

    // Returning to an open project needs neither a valid manifest nor valid metadata.
    let manifest = root.join("Cargo.toml");
    for (path, warned) in [(manifest, false), (root.join(CONFIG_PATH), true)] {
        open_project(&mut platform, &other);
        settle(
            &mut platform,
            "the other project is active",
            Duration::from_secs(60),
            |_| !projects.is_discovering(),
        );
        fs::write(&path, "[unfinished\n").unwrap();
        open_project(&mut platform, &root);
        settle(
            &mut platform,
            "the open project is active",
            Duration::from_secs(60),
            |_| !projects.is_discovering(),
        );
        assert_eq!(projects.project().unwrap().root, root);
        assert_eq!(projects.scope(), Scope::Unit("support".into()));
        assert_eq!(fs::read_to_string(&path).unwrap(), "[unfinished\n");
        let is_told = |platform: &Platform| {
            let status = platform.shell().status();
            status.contains("invalid project configuration")
        };
        if warned {
            let limit = Duration::from_secs(20);
            settle(&mut platform, "the user is warned", limit, is_told);
        } else {
            assert!(!is_told(&platform));
        }
        let events = platform.shell().trace().since(0);
        assert!(!events.iter().any(|event| event.kind == "project.failed"));
    }
}

#[test]
fn absent_path_does_not_run_checkout_tools_during_open_or_configuration_probes() {
    use std::{os::unix::fs::PermissionsExt, process::Command};

    const CHECKOUT: &str = "RETROWORK_TEST_NO_PATH_CHECKOUT";
    if let Some(root) = std::env::var_os(CHECKOUT).map(PathBuf::from) {
        assert!(std::env::var_os("PATH").is_none());
        let mut platform = Platform::builder()
            .module(retrowork_editor::EditorModule)
            .module(ProjectsModule::default())
            .module(CargoModule)
            .build();
        platform
            .execute(
                &CommandId::literal(retrowork_projects::COMMAND_OPEN),
                Some(&serde_json::json!({ "directory": root })),
            )
            .unwrap();
        settle(&mut platform, "open fails", Duration::from_secs(5), |p| {
            !workspace(p).is_discovering()
        });
        assert!(platform.shell().status().contains("cargo is missing"));
        assert!(workspace(&platform).project().is_none());

        let project = Project {
            root: root.clone(),
            name: "dependencies".into(),
            provider: "cargo".into(),
            units: Vec::new(),
            workspace: None,
        };
        let here = here();
        let mut no_query = |spec: &ProcessSpec| panic!("unexpected probe: {spec:?}");
        let mut no_tools = Tools::new(here.files(), &mut no_query);
        let facts = CargoProvider
            .configuration_facts(&project, &mut no_tools)
            .unwrap();
        let facts = CargoProvider
            .refresh_configuration_facts(&project, &facts, &mut no_tools)
            .unwrap();
        assert!(
            facts["host_error"]
                .as_str()
                .unwrap()
                .contains("rustc is missing")
        );
        assert!(
            retrowork_cargo::Toolchain::from_facts(&facts)
                .unwrap()
                .summary()
                .contains("PATH is unset")
        );
        assert!(!root.join("checkout-tool-ran").exists());

        // A caller that explicitly selected a Cargo binary can still query it.
        let spec = ProcessSpec::new(root.join("selected-cargo").to_str().unwrap(), &root);
        assert_eq!(
            retrowork_cargo::locate_workspace(&here, spec, &Default::default()).unwrap(),
            root
        );
        return;
    }

    let (_temp, root) = fixture("dependencies");
    fs::remove_dir_all(root.join(".retrowork")).unwrap();
    let write_tool = |name: &str, body: &str| {
        let path = root.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    };
    for name in ["cargo", "rustc", "rustup"] {
        write_tool(name, "echo ran > checkout-tool-ran; exit 1");
    }
    write_tool(
        "selected-cargo",
        r#"printf '{"root":"%s/Cargo.toml"}\n' "$PWD""#,
    );
    for with_rustup in [true, false] {
        if !with_rustup {
            fs::remove_file(root.join("rustup")).unwrap();
        }
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "absent_path_does_not_run_checkout_tools_during_open_or_configuration_probes",
            ])
            .env(CHECKOUT, &root)
            .env_remove("PATH")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn select(platform: &mut Platform, node: &str) {
    platform
        .view_event(
            &ViewTarget::View(ViewId::literal(VIEW_TREE)),
            ViewEvent::TreeSelect(format!("p1/{node}")),
        )
        .unwrap();
}

/// Runs `command` to completion and returns the output header and lines.
fn act(platform: &mut Platform, command: &str) -> (String, Vec<String>) {
    run_action(platform, command, None);
    match platform.view_content(&ViewId::literal(VIEW_OUTPUT)) {
        Some(ViewContent::Text(text)) => (
            text.header.unwrap().text,
            text.lines.iter().map(|line| line.text.clone()).collect(),
        ),
        other => panic!("not text: {other:?}"),
    }
}

/// Waits for both asynchronous preparation and the action it starts.
fn run_action(platform: &mut Platform, command: &str, args: Option<&serde_json::Value>) {
    let mark = platform.shell().trace().last_seq();
    platform
        .execute(&CommandId::new(command).unwrap(), args)
        .unwrap();
    settle(
        platform,
        "cargo finishes",
        Duration::from_secs(180),
        |platform| {
            platform.shell().trace().since(mark).iter().any(|event| {
                assert_ne!(event.kind, "launch.blocked", "{}", event.detail);
                event.kind == "task.finished"
            })
        },
    );
}

#[test]
fn the_workspace_fixture_is_discovered_with_all_packages_and_targets() {
    let (_keep, root) = fixture("workspace");
    let platform = opened(&root);
    let project = workspace(&platform).project().unwrap();
    assert_eq!(project.name, "workspace");
    assert_eq!(project.root, root);
    let units: Vec<String> = project
        .units
        .iter()
        .map(|unit| {
            let targets: Vec<String> = unit
                .targets
                .iter()
                .map(|target| format!("{} {}", target.kind.label(), target.name))
                .collect();
            format!("{}: {}", unit.name, targets.join(", "))
        })
        .collect();
    assert_eq!(
        units,
        [
            "app: bin app, test generated_greeting, build script build-script-build",
            "checks: lib checks",
            "greeter: lib greeter, test greeting",
            "slow: bin slow, test waits",
        ]
    );
    assert_eq!(project.unit("checks").unwrap().features, ["fixed"]);
    assert!(project.unit("app").unwrap().features.is_empty());
    let app = project.unit("app").unwrap();
    assert_eq!(app.targets[0].kind, TargetKind::Binary);
    assert_eq!(app.targets[0].source, Some(root.join("app/src/main.rs")));
}

#[test]
fn the_packages_of_a_large_workspace_start_closed() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let write = |path: String, text: String| {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    write(
        "Cargo.toml".into(),
        "[workspace]\nmembers = [\"p*\"]\nresolver = \"3\"\n".into(),
    );
    for name in ["p1", "p2", "p3", "p4", "p5", "p6"] {
        write(
            format!("{name}/Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
        );
        write(format!("{name}/src/lib.rs"), String::new());
    }
    let mut platform = opened(&root);
    let open = |platform: &Platform| -> Vec<String> {
        let tree = platform.view_content(&ViewId::literal(VIEW_TREE));
        let Some(ViewContent::Tree(tree)) = tree else {
            panic!("the Projects tree is a tree");
        };
        (tree.visible().into_iter())
            .filter(|(_, row)| row.kind == Some(RowKind::Package) && row.expanded)
            .map(|(_, row)| row.label.clone())
            .collect()
    };
    assert!(open(&platform).is_empty());

    // The one that the user works in opens.
    retrowork_editor::open_source_file(platform.shell_mut(), &root.join("p3/src/lib.rs"));
    platform.flush_requests().unwrap();
    assert_eq!(open(&platform), ["p3"]);
}

#[test]
fn a_change_is_tested_in_its_package_and_in_those_that_use_it() {
    let (_keep, root) = fixture("workspace");
    let git = |arguments: &str| {
        let status = std::process::Command::new("git")
            .envs(["GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM"].map(|name| (name, "/dev/null")))
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(arguments.split(' '))
            .current_dir(&root)
            .status();
        assert!(status.unwrap().success(), "git {arguments}");
    };
    git("init -q -b main");
    git("add .");
    git("commit -q -m Base");
    let mut platform = opened(&root);
    let changed = |platform: &Platform| labels(platform, "git.changes").join("\n");
    settle(
        &mut platform,
        "Git is read",
        Duration::from_secs(20),
        |platform| !changed(platform).is_empty(),
    );
    let test = CommandId::literal("git.test-changes");
    let nothing = platform.execute(&test, None).unwrap_err().to_string();
    assert!(nothing.contains("no changes"), "{nothing}");

    // The package `app` is built with `greeter`. The others are not.
    let source = root.join("greeter/src/lib.rs");
    let text = fs::read_to_string(&source).unwrap();
    fs::write(&source, format!("{text}\n// changed\n")).unwrap();
    settle(
        &mut platform,
        "Git sees the change",
        Duration::from_secs(20),
        |platform| changed(platform).contains("lib.rs"),
    );
    let (header, lines) = act(&mut platform, test.as_str());
    assert!(
        header.contains("Test app, greeter: succeeded"),
        "{header}: {lines:#?}"
    );
    let started = "cargo test -p app -p greeter ";
    assert!(
        lines.iter().any(|line| line.contains(started)),
        "{lines:#?}"
    );
}

#[test]
fn project_targets_with_the_same_name_run_the_selected_package() {
    let (_keep, root) = fixture("module-tree");
    let mut platform = opened(&root);
    for (unit, message, other) in [
        (
            "module-tree",
            "root package executable",
            "sibling package executable",
        ),
        (
            "sibling",
            "sibling package executable",
            "root package executable",
        ),
    ] {
        select(&mut platform, &format!("target:{unit}:bin:module-tree"));
        assert_eq!(
            workspace(&platform).scope(),
            Scope::Target {
                unit: unit.into(),
                target: "bin:module-tree".into(),
            }
        );
        let (header, lines) = act(&mut platform, COMMAND_RUN);
        assert!(header.contains("succeeded"), "{header}: {lines:?}");
        assert!(
            lines
                .iter()
                .any(|line| line.contains(&format!("cargo run -p {unit} --bin module-tree"))),
            "{lines:?}"
        );
        assert!(lines.iter().any(|line| line == message), "{lines:?}");
        assert!(lines.iter().all(|line| line != other), "{lines:?}");
    }
}

#[test]
fn projects_and_files_share_documents_and_report_diagnostics() {
    use retrowork_platform::ViewLocation;

    let (_keep, root) = fixture("module-tree");
    fs::create_dir(root.join("target")).unwrap();
    fs::write(root.join("target/ignored.txt"), "output").unwrap();
    let mut platform = opened(&root);
    let projects = ViewId::literal(VIEW_TREE);
    let files = ViewId::literal(VIEW_FILES);
    assert_eq!(
        platform.shell().active_view(ViewLocation::Left),
        Some(&projects)
    );
    let tree = labels(&platform, VIEW_TREE);
    assert!(tree.iter().any(|name| name == "module_tree"));
    assert!(tree.iter().any(|name| name == "demo"));
    assert!(
        tree.iter()
            .all(|name| name != "src" && name != "Cargo.toml")
    );

    let path = root.join("src/lib.rs");
    platform
        .view_event(
            &ViewTarget::View(projects),
            ViewEvent::TreeActivate("p1/target:module-tree:lib:module_tree".into()),
        )
        .unwrap();
    let source = source_session(&mut platform, &path);
    source.edit("mod missing;".into());
    workspace(&platform).set_background_problems(
        &root,
        "test",
        vec![retrowork_projects::Diagnostic {
            severity: Severity::Error,
            message: "unresolved module".into(),
            location: Some(retrowork_projects::Location {
                file: path.clone(),
                line: 1,
                column: 1,
            }),
            end: None,
            details: Default::default(),
        }],
    );

    let tree = ViewTarget::View(files.clone());
    settle(
        &mut platform,
        "the project folder is open",
        Duration::from_secs(10),
        |platform| labels(platform, VIEW_FILES).contains(&"src".to_owned()),
    );
    for (node, child) in [("src", "lib.rs"), ("target", "ignored.txt")] {
        platform
            .view_event(
                &tree,
                ViewEvent::TreeToggle(format!("p1/files/file:{node}")),
            )
            .unwrap();
        settle(
            &mut platform,
            "directory loaded",
            Duration::from_secs(10),
            |platform| {
                labels(platform, VIEW_FILES)
                    .iter()
                    .any(|label| label == child)
            },
        );
    }
    assert!(
        labels(&platform, VIEW_FILES)
            .iter()
            .any(|label| label == ".gitignore")
    );
    assert!(
        labels(&platform, VIEW_FILES)
            .iter()
            .any(|label| label == "workspace-notes.txt")
    );
    for (view, expected) in [
        (VIEW_TREE, "p1/target:module-tree:lib:module_tree"),
        (VIEW_FILES, "p1/files/file:src/lib.rs"),
        (VIEW_FILES, "p1/files/file:src"),
    ] {
        let Some(ViewContent::Tree(tree)) = platform.view_content(&ViewId::literal(view)) else {
            panic!("expected a tree");
        };
        assert!(
            tree.visible()
                .iter()
                .any(|(_, row)| row.id == expected && row.state() == "[error]"),
            "{expected}"
        );
    }
    platform
        .view_event(
            &tree,
            ViewEvent::TreeActivate("p1/files/file:src/lib.rs".into()),
        )
        .unwrap();
    assert_eq!(platform.shell().documents().len(), 1);
    let active = platform.shell().active_document().unwrap();
    assert_eq!(
        active.provider.session().unwrap().text().to_string(),
        "mod missing;"
    );
    assert!(active.provider.session().unwrap().status().dirty);
}

#[test]
fn build_run_and_test_report_their_outcome() {
    let (_keep, root) = fixture("workspace");
    let mut platform = opened(&root);

    let (header, lines) = act(&mut platform, COMMAND_BUILD);
    assert!(
        header.starts_with("Build workspace: succeeded after"),
        "{header}\n{lines:#?}"
    );
    assert_eq!(
        lines[..2],
        [
            "Configuration: Debug",
            "> CARGO_NET_OFFLINE=true cargo build --profile=dev"
        ]
    );
    assert!(
        lines.iter().any(|line| line.contains("Finished")),
        "{lines:#?}"
    );

    select(&mut platform, "target:app:bin:app");
    let (header, lines) = act(&mut platform, COMMAND_RUN);
    assert!(
        header.starts_with("Run bin app: succeeded after"),
        "{header}"
    );
    assert!(
        lines.contains(&"Hello, RetroWork!".to_owned()),
        "{lines:#?}"
    );

    select(&mut platform, "unit:greeter");
    let (header, lines) = act(&mut platform, COMMAND_TEST);
    assert!(
        header.starts_with("Test greeter: succeeded after"),
        "{header}\n{lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("test result: ok. 1 passed"))
    );

    select(&mut platform, "unit:checks");
    let (header, lines) = act(&mut platform, COMMAND_TEST);
    assert!(
        header.starts_with("Test checks: failed (exit code 101) after"),
        "{header}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("test result: FAILED. 1 passed; 1 failed")),
        "{lines:#?}"
    );
}

#[test]
fn debug_build_reports_only_the_requested_test_harness_with_symbols() {
    let (_keep, root) = fixture("debug-tests");
    fs::create_dir(root.join(".cargo")).unwrap();
    fs::write(
        root.join(".cargo/config.toml"),
        "[build]\ntarget-dir = \"custom artifacts\"\n",
    )
    .unwrap();
    let platform = opened(&root);
    let project = workspace(&platform).project().unwrap();
    let unit = &project.units[0];
    let target = unit
        .targets
        .iter()
        .find(|target| target.kind == TargetKind::Library)
        .unwrap();
    let scope = Scope::Target {
        unit: unit.id.clone(),
        target: target.id.clone(),
    };
    let build = BuildConfiguration {
        name: "Release".into(),
        environment: Default::default(),
        settings: [("profile".into(), serde_json::json!("release"))]
            .into_iter()
            .collect(),
    };
    let spec = CargoProvider
        .plan(
            &project,
            &Request {
                action: &ActionId::DEBUG_TEST,
                scope: &scope,
                arguments: &[],
                build: Some(&build),
                working_directory: None,
                facts: &serde_json::Value::Null,
                in_terminal: false,
            },
        )
        .unwrap();
    let result = capture(&here(), &isolate(spec), 64 * 1024, Duration::from_secs(45)).unwrap();
    assert!(result.outcome.succeeded(), "{}", result.stderr);
    assert!(!root.join("selected-ran").exists(), "build ran the test");
    let artifacts: Vec<_> = result
        .stdout
        .lines()
        .filter_map(|text| {
            let line = OutputLine {
                stream: retrowork_host::task::Stream::Stdout,
                text: text.into(),
                styles: Vec::new(),
                truncated: false,
            };
            let artifact =
                CargoProvider.debug_artifact(&ActionId::DEBUG_TEST, &project, &scope, &line)?;
            let json: serde_json::Value = serde_json::from_str(text).unwrap();
            assert_eq!(json["profile"]["debuginfo"], 2);
            Some(artifact)
        })
        .collect();
    let [artifact] = artifacts.as_slice() else {
        panic!("expected one harness, got {artifacts:?}")
    };
    assert!(artifact.starts_with(root.join("custom artifacts/release")));
    let result = capture(
        &here(),
        &ProcessSpec::new(artifact.to_str().unwrap(), &root).args(["tests::selected", "--exact"]),
        4096,
        Duration::from_secs(10),
    )
    .unwrap();
    assert!(result.outcome.succeeded(), "{}", result.stderr);
    assert_eq!(
        fs::read_to_string(root.join("selected-ran")).unwrap(),
        "selected"
    );
    assert!(!root.join("sibling-ran").exists());
}

#[test]
fn workspace_clean_preview_leaves_an_existing_build_artifact() {
    let (_keep, root) = fixture("workspace");
    let mut platform = opened(&root);
    let (header, _) = act(&mut platform, COMMAND_BUILD);
    assert!(header.starts_with("Build workspace: succeeded"), "{header}");
    let artifact = root.join("target/debug/app");
    assert!(artifact.is_file());

    let project = workspace(&platform).project().unwrap();
    let action = ActionId::new("cargo.clean").unwrap();
    let clean = |arguments: &[&str]| {
        let configuration = BuildConfiguration {
            name: "Clean".into(),
            environment: Default::default(),
            settings: [("cargo-arguments".into(), serde_json::json!(arguments))]
                .into_iter()
                .collect(),
        };
        let spec = CargoProvider
            .plan(
                &project,
                &Request {
                    action: &action,
                    scope: &Scope::Project,
                    arguments: &[],
                    build: Some(&configuration),
                    working_directory: None,
                    facts: &serde_json::Value::Null,
                    in_terminal: false,
                },
            )
            .unwrap();
        let result = capture(&here(), &isolate(spec), 64 * 1024, Duration::from_secs(30)).unwrap();
        assert!(result.outcome.succeeded(), "{}", result.stderr);
    };
    for preview in ["--dry-run", "-n", "-qn", "--dry-run"] {
        clean(&[preview]);
        assert!(artifact.is_file(), "{preview} removed the built binary");
    }

    clean(&[]);
    assert!(!artifact.exists());
}

#[test]
fn compiler_errors_become_located_problems() {
    let (_keep, root) = fixture("broken");
    let mut platform = opened(&root);
    let (header, lines) = act(&mut platform, COMMAND_BUILD);
    assert!(
        header.starts_with("Build broken: failed (exit code 101) after"),
        "{header}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("error[E0308]: mismatched types")),
        "{lines:#?}"
    );
    let problems = workspace(&platform).problems();
    let errors: Vec<_> = problems
        .iter()
        .filter(|problem| problem.severity == Severity::Error)
        .collect();
    assert_eq!(errors.len(), 1, "{problems:#?}");
    assert_eq!(errors[0].message, "mismatched types");
    let location = errors[0].location.as_ref().unwrap();
    assert_eq!(location.file, root.join("src/main.rs"));
    assert_eq!(location.line, 3);
    assert!(header.contains("1 error"), "{header}");
}

#[test]
fn stopping_a_running_program_ends_it() {
    let (_keep, root) = fixture("workspace");
    let mut platform = opened(&root);
    select(&mut platform, "target:slow:bin:slow");
    platform
        .execute(&CommandId::literal(COMMAND_RUN), None)
        .unwrap();
    settle(
        &mut platform,
        "the program ticks",
        Duration::from_secs(180),
        |platform| match platform.view_content(&ViewId::literal(VIEW_OUTPUT)) {
            Some(ViewContent::Text(text)) => text.lines.iter().any(|line| line.text == "tick 2"),
            _ => false,
        },
    );
    platform
        .execute(&CommandId::literal(COMMAND_STOP), None)
        .unwrap();
    settle(
        &mut platform,
        "the run ends",
        Duration::from_secs(10),
        |platform| !workspace(platform).is_running(),
    );
    let header = match platform.view_content(&ViewId::literal(VIEW_OUTPUT)) {
        Some(ViewContent::Text(text)) => text.header.unwrap().text,
        other => panic!("{other:?}"),
    };
    assert!(
        header.starts_with("Run bin slow: cancelled after"),
        "{header}"
    );
}

#[test]
fn workspace_dependencies_build_scripts_and_target_actions_work_together() {
    let (_keep, root) = fixture("dependencies");
    let mut platform = opened(&root);
    let project = workspace(&platform).project().unwrap();
    assert_eq!(
        project
            .units
            .iter()
            .map(|unit| unit.name.as_str())
            .collect::<Vec<_>>(),
        ["nondefault", "support", "workspace-app"]
    );
    let (header, lines) = act(&mut platform, COMMAND_BUILD);
    assert!(header.contains("succeeded"), "{header} {lines:?}");
    select(&mut platform, "unit:nondefault");
    let (header, lines) = act(&mut platform, COMMAND_BUILD);
    assert!(header.contains("failed"), "{header} {lines:?}");
    for (node, expected) in [
        ("unit:workspace-app", "local dependency ready"),
        (
            "target:workspace-app:bin:alternate",
            "alternate local dependency",
        ),
        (
            "target:workspace-app:example:greeting",
            "example local dependency",
        ),
    ] {
        select(&mut platform, node);
        let (header, lines) = act(&mut platform, COMMAND_RUN);
        assert!(header.contains("succeeded"), "{header} {lines:?}");
        assert!(lines.iter().any(|line| line == expected), "{lines:?}");
    }
    select(&mut platform, "target:workspace-app:test:workspace");
    let (header, lines) = act(&mut platform, COMMAND_TEST);
    assert!(header.contains("succeeded"), "{header} {lines:?}");
    assert!(
        lines.iter().any(|line| line.contains("1 passed")),
        "{lines:?}"
    );
}

#[test]
fn projects_follow_a_dependency_source_to_its_row() {
    const DEPENDENCY: &str = "p1/package:support/dependencies/0";
    let (_keep, root) = fixture("dependencies");
    let mut platform = opened(&root);
    let shows = |platform: &Platform, row: &str| {
        let Some(ViewContent::Tree(tree)) = platform.view_content(&ViewId::literal(VIEW_TREE))
        else {
            panic!("expected Projects tree");
        };
        tree.selected.as_deref() == Some(row)
            && tree.visible().iter().any(|(_, node)| node.id == row)
    };
    let member = root.join("support/src/lib.rs");
    let dependency = root.join("vendor/src/lib.rs");
    for (path, row) in [
        (&dependency, DEPENDENCY),
        (&member, "p1/target:support:lib:support"),
        (&dependency, DEPENDENCY),
    ] {
        retrowork_editor::open_source_file(platform.shell_mut(), path);
        platform.flush_requests().unwrap();
        assert!(shows(&platform, row), "{row}");
    }

    // A new dependency graph closes the lists. The current file's list opens.
    let manifest = root.join("Cargo.toml");
    let contents = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, contents.replace(", \"nondefault\"", "")).unwrap();
    let reload = CommandId::literal(retrowork_projects::COMMAND_RELOAD);
    platform.execute(&reload, None).unwrap();
    settle(
        &mut platform,
        "the package leaves the workspace",
        Duration::from_secs(60),
        |p| workspace(p).project().unwrap().units.len() == 2,
    );
    assert!(shows(&platform, DEPENDENCY));
}

#[test]
fn dependency_commands_require_consent_and_reload_the_edited_manifest() {
    let (_keep, root) = fixture("dependencies");
    let manifest = root.join("app/Cargo.toml");
    let initial = fs::read_to_string(&manifest).unwrap();
    let workspace_manifest = fs::read(root.join("Cargo.toml")).unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::default())
        .module(CargoModule)
        .build();
    open_project(&mut platform, &root);
    let remove = CommandId::literal("cargo.remove-dependency");
    assert!(platform.execute(&remove, None).is_err());
    select(&mut platform, "package:workspace-app/dependencies");

    let dialog = ViewId::literal("cargo.dependencies");
    let submit = |platform: &mut Platform, action: &str, text: &str| {
        platform.view_event(
            &ViewTarget::View(dialog.clone()),
            ViewEvent::InputAction {
                action: action.into(),
                text: text.into(),
            },
        )
    };
    let mark = platform.shell().trace().last_seq();
    platform
        .execute(&CommandId::literal("cargo.add-dependency"), None)
        .unwrap();
    assert!(submit(&mut platform, "continue", "support@").is_err());
    submit(&mut platform, "continue", "support@1").unwrap();
    assert!(matches!(
        platform.view_content(&dialog),
        Some(ViewContent::InputForm(_, form)) if form.placeholder == "Features (optional)"
    ));
    submit(&mut platform, "build", "extra").unwrap();
    // Nobody is asked about a form that is closed meanwhile, even if there is another.
    platform.close_dialog();
    platform.settle(Duration::from_secs(20));
    assert!(platform.shell_mut().take_confirmation().is_none());
    for submitted in [true, false] {
        platform
            .execute(&CommandId::literal("cargo.add-dependency"), None)
            .unwrap();
        submit(&mut platform, "continue", "support@1").unwrap();
        if submitted {
            submit(&mut platform, "build", "extra").unwrap();
            platform.close_dialog();
        }
    }
    platform.settle(Duration::from_secs(20));
    assert!(platform.shell_mut().take_confirmation().is_none());
    assert!(platform.shell().is_view_shown(dialog.as_str()));
    submit(&mut platform, "build", "extra").unwrap();
    let add = launch_question(&mut platform);
    assert!(
        add.question()
            .detail
            .contains("--build --features=extra -- support@1")
    );
    platform.answer_confirmation(&add, false);

    let open_manifest = source_session(&mut platform, &manifest);
    let manifest_tab = platform.shell().active_document().unwrap().id;
    platform.document_content(manifest_tab);
    let edited = format!("# keep this comment\n{initial}");
    open_manifest.edit(edited.as_str().into());
    platform
        .execute(&CommandId::literal("cargo.update-dependencies"), None)
        .unwrap();
    submit(&mut platform, "preview", "").unwrap();
    settle(
        &mut platform,
        "the dialog asks to save the manifest",
        Duration::from_secs(10),
        |platform| {
            let Some(ViewContent::InputForm(lines, _)) = platform.view_content(&dialog) else {
                panic!("the dialog is open");
            };
            (lines.iter()).any(|line| line.text.contains("Save or discard the edits"))
        },
    );
    assert!(platform.shell_mut().take_confirmation().is_none());
    assert_eq!(fs::read_to_string(&manifest).unwrap(), initial);
    platform
        .execute(&CommandId::literal(retrowork_editor::COMMAND_SAVE), None)
        .unwrap();
    settle(
        &mut platform,
        "manifest saves",
        Duration::from_secs(10),
        |_| !open_manifest.status().dirty && !open_manifest.status().saving,
    );

    platform.execute(&remove, None).unwrap();
    submit(&mut platform, "dev", "support").unwrap();
    let preview = launch_question(&mut platform);
    assert_eq!(preview.question().kind, "dependency-command");
    assert!(
        preview
            .question()
            .detail
            .contains("remove --color never --manifest-path Cargo.toml --dev -- support")
    );
    assert!(
        platform
            .shell()
            .trace()
            .since(mark)
            .iter()
            .all(|event| event.kind != "task.started")
    );
    assert_eq!(fs::read_to_string(&manifest).unwrap(), edited);

    let mark = platform.shell().trace().last_seq();
    platform.answer_confirmation(&preview, true);
    settle(
        &mut platform,
        "dependency removal refreshes the project",
        Duration::from_secs(60),
        |platform| {
            let events = platform.shell().trace().since(mark);
            let Some((index, event)) = events
                .iter()
                .enumerate()
                .find(|(_, event)| event.kind == "task.finished")
            else {
                return false;
            };
            assert!(
                event
                    .detail
                    .contains("Remove Dependency workspace-app: succeeded"),
                "{}",
                event.detail
            );
            events[index + 1..]
                .iter()
                .any(|event| event.kind == "project.refreshed")
        },
    );
    let updated = fs::read_to_string(&manifest).unwrap();
    assert!(updated.starts_with("# keep this comment\n"));
    assert_eq!(updated.matches("support =").count(), 2);
    assert_eq!(
        fs::read(root.join("Cargo.toml")).unwrap(),
        workspace_manifest
    );
    settle(
        &mut platform,
        "the open manifest matches the file after dependency removal",
        Duration::from_secs(10),
        |platform| {
            // Rendering resumes file observations deferred during the Cargo write.
            platform.document_content(manifest_tab);
            open_manifest.text() == updated.as_str()
        },
    );
    assert!(!open_manifest.edits_protected());
}

#[test]
fn dependency_reload_keeps_workspace_targets_and_recovers_the_offline_graph() {
    let (_keep, root) = fixture("dependencies");
    let library = root.join("vendor/src/lib.rs");
    let linked = root.join("linked-library.rs");
    fs::rename(&library, &linked).unwrap();
    std::os::unix::fs::symlink(&linked, &library).unwrap();
    let lockfile = root.join("Cargo.lock");
    let lock = fs::read(&lockfile).unwrap();
    fs::remove_file(&lockfile).unwrap();
    let mut platform = opened(&root);
    let project = workspace(&platform).project().unwrap();
    let details = project.workspace.as_ref().unwrap();
    assert!(
        details
            .warning
            .as_deref()
            .unwrap()
            .contains("Cargo.lock is missing")
    );
    assert_eq!(
        details
            .default_members
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["workspace-app"]
    );
    assert!(
        details.members["workspace-app"]
            .iter()
            .all(|edge| edge.package.is_none())
    );
    assert!(!lockfile.exists());
    let targets = project.units.clone();

    fs::write(&lockfile, &lock).unwrap();
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_RELOAD),
            None,
        )
        .unwrap();
    settle(
        &mut platform,
        "the locked dependency graph",
        Duration::from_secs(60),
        |platform| {
            workspace(platform)
                .project()
                .unwrap()
                .workspace
                .as_ref()
                .unwrap()
                .warning
                .is_none()
        },
    );
    let project = workspace(&platform).project().unwrap();
    assert_eq!(project.units, targets);
    let details = project.workspace.as_ref().unwrap();
    let support = &details.members["workspace-app"];
    assert_eq!(
        support
            .iter()
            .map(|edge| edge.kind.as_str())
            .collect::<Vec<_>>(),
        ["build", "dev", "normal"]
    );
    assert!(support.iter().all(|edge| edge.version == "0.1.0"));
    let vendor = &details.graph[support[0].package.as_deref().unwrap()][0];
    assert_eq!(vendor.features, ["default", "messages"]);
    assert!(vendor.source.starts_with("path "));
    assert_eq!(fs::read(&lockfile).unwrap(), lock);

    let tree = ViewTarget::View(ViewId::literal(VIEW_TREE));
    let branch = "p1/package:workspace-app/dependencies";
    assert!(
        !labels(&platform, VIEW_TREE)
            .iter()
            .any(|label| label.starts_with("support 0.1.0"))
    );
    platform
        .view_event(&tree, ViewEvent::TreeToggle(branch.into()))
        .unwrap();
    assert!(
        labels(&platform, VIEW_TREE)
            .iter()
            .any(|label| label.starts_with("support 0.1.0"))
    );
    assert!(
        !labels(&platform, VIEW_TREE)
            .iter()
            .any(|label| label.starts_with("vendor 0.1.0"))
    );
    platform
        .view_event(&tree, ViewEvent::TreeToggle(format!("{branch}/2")))
        .unwrap();
    assert!(
        labels(&platform, VIEW_TREE)
            .iter()
            .any(|label| label.starts_with("vendor 0.1.0"))
    );
    let file = vendor.file.as_ref().unwrap();
    assert_eq!(file, &linked);
    platform
        .view_event(&tree, ViewEvent::TreeActivate(format!("{branch}/2/0")))
        .unwrap();
    settle(
        &mut platform,
        "the dependency tab loads",
        Duration::from_secs(10),
        |platform| {
            platform
                .shell()
                .active_document()
                .is_some_and(|doc| doc.provider.analysis_session().is_some())
        },
    );
    let active = platform.shell().active_document().unwrap();
    assert_eq!(active.backing_file(), Some(file.as_path()));
    assert!(active.provider.session().is_none());
    let analysis = active.provider.analysis_session().unwrap();
    let before = fs::read_to_string(file).unwrap();
    analysis.edit("forbidden".into());
    assert_eq!(analysis.text(), before.as_str());
    assert!(analysis.save().is_err());
    let captured = CapturedFile::read(here().files(), file.clone(), 4096);
    let refused = Target::new(platform.shell(), captured).err().unwrap();
    assert!(
        (refused.to_string()).contains("dependency source is read-only"),
        "{refused}"
    );
    assert_eq!(fs::read_to_string(file).unwrap(), before);
    let projects = workspace(&platform);
    let saved = retrowork_platform::SessionState::save(projects.as_ref());
    assert_eq!(saved["open"][0]["selected"], "unit:workspace-app");
}

#[test]
fn relative_cargo_home_protects_workspace_caches_without_a_lockfile() {
    let (_keep, root) = fixture("dependencies");
    assert_ne!(std::env::current_dir().unwrap(), root);
    fs::remove_file(root.join("Cargo.lock")).unwrap();
    let files = [
        "cache/git/checkouts/library/revision/lib.rs",
        "cache/registry/src/index/library/lib.rs",
    ]
    .map(|file| root.join(file));
    for file in &files {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "pub fn cached() {}\n").unwrap();
    }

    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::default())
        .module(IsolatedCargo {
            cargo_home: Some("cache".into()),
            ..Default::default()
        })
        .build();
    open_project(&mut platform, &root);
    let project = workspace(&platform).project().unwrap();
    assert!(
        project
            .workspace
            .as_ref()
            .unwrap()
            .warning
            .as_deref()
            .unwrap()
            .contains("Cargo.lock is missing")
    );
    for file in &files {
        assert!(
            platform
                .shell()
                .read_only_source_roots()
                .any(|cache| file.starts_with(cache))
        );
        assert_eq!(platform.shell().dependency_workspace(file), None);
        retrowork_editor::open_source_file(platform.shell_mut(), file);
        platform.flush_requests().unwrap();
        settle(
            &mut platform,
            "the cached source loads read-only",
            Duration::from_secs(10),
            |p| {
                p.shell()
                    .active_document()
                    .unwrap()
                    .provider
                    .analysis_session()
                    .is_some_and(|session| session.is_read_only())
            },
        );
        assert!(
            platform
                .execute(&CommandId::literal(retrowork_editor::COMMAND_SAVE), None)
                .is_err()
        );
    }
}

#[test]
fn promoting_a_dependency_restores_editing_in_its_existing_tab() {
    let (_keep, root) = fixture("dependencies");
    let path = root.join("vendor/src/lib.rs");
    let read_only = root.join("vendor/src/detail.rs");
    let mut permissions = fs::metadata(&read_only).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&read_only, permissions).unwrap();

    let mut platform = cargo_platform().build();
    let buffer = source_session(&mut platform, &path);
    let tab = platform.shell().active_document().unwrap().id;
    let original = fs::read_to_string(&path).unwrap();
    let draft = format!("{original}\n// Unsaved edit\n");
    buffer.edit(draft.clone().into());

    open_project(&mut platform, &root);
    let save = CommandId::literal(retrowork_editor::COMMAND_SAVE);
    assert!(buffer.is_read_only());
    platform.activate_document(tab);
    assert!(platform.execute(&save, None).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), original);

    retrowork_editor::open_source_file(platform.shell_mut(), &read_only);
    platform.flush_requests().unwrap();
    let protected_tab = platform.shell().active_document().unwrap().id;
    let analysis = |platform: &Platform| {
        platform
            .shell()
            .document(protected_tab)
            .unwrap()
            .provider
            .analysis_session()
    };
    settle(
        &mut platform,
        "the read-only dependency loads",
        Duration::from_secs(10),
        |p| analysis(p).is_some(),
    );

    let manifest = root.join("Cargo.toml");
    let contents = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        contents
            .replace("\"nondefault\"]", "\"nondefault\", \"vendor\"]")
            .replace("exclude = [\"vendor\"]\n", ""),
    )
    .unwrap();
    platform
        .execute(
            &CommandId::literal(retrowork_projects::COMMAND_RELOAD),
            None,
        )
        .unwrap();
    settle(
        &mut platform,
        "the vendor workspace member is visible",
        Duration::from_secs(60),
        |p| {
            workspace(p)
                .project()
                .unwrap()
                .units
                .iter()
                .any(|unit| unit.name == "vendor")
        },
    );

    let document = platform.shell().document(tab).unwrap();
    assert_eq!(document.provider.session(), Some(buffer.clone()));
    assert_eq!(buffer.text(), draft.as_str());
    assert!(buffer.status().dirty);
    assert!(!platform.shell().is_read_only_source(&read_only));
    assert!(analysis(&platform).unwrap().is_read_only());
    platform.activate_document(protected_tab);
    assert!(platform.execute(&save, None).is_err());
    platform.activate_document(tab);
    platform.execute(&save, None).unwrap();
    settle(
        &mut platform,
        "the preserved edits are saved",
        Duration::from_secs(10),
        |_| !buffer.status().dirty,
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), draft);
}

#[test]
fn an_unavailable_offline_dependency_keeps_the_workspace_model() {
    let (_keep, root) = fixture("dependencies");
    let manifest = root.join("app/Cargo.toml");
    let mut source = fs::read_to_string(&manifest).unwrap();
    source.push_str("retrowork-nonexistent-offline-fixture = \"1\"\n");
    fs::write(manifest, source).unwrap();
    let platform = opened(&root);
    let project = workspace(&platform).project().unwrap();
    let details = project.workspace.as_ref().unwrap();
    let warning = details.warning.as_deref().unwrap();
    assert!(
        warning.contains("retrowork-nonexistent-offline-fixture") && warning.contains("offline"),
        "{warning}"
    );
    assert!(
        project
            .unit("workspace-app")
            .unwrap()
            .targets
            .iter()
            .any(|target| target.kind == TargetKind::Benchmark)
    );
    assert!(details.graph.is_empty());
    assert!(
        labels(&platform, retrowork_projects::VIEW_HEALTH)
            .iter()
            .any(|line| line.contains(warning))
    );
}

/// Every label of a tree view, depth first, whether expanded or not.
fn labels(platform: &Platform, view: &str) -> Vec<String> {
    fn walk(nodes: &[retrowork_platform::TreeNode], out: &mut Vec<String>) {
        for node in nodes {
            out.push(node.label.clone());
            walk(&node.children, out);
        }
    }
    let Some(ViewContent::Tree(tree)) = platform.view_content(&ViewId::new(view).unwrap()) else {
        panic!("{view} is not a tree");
    };
    let mut out = Vec::new();
    walk(&tree.roots, &mut out);
    out
}

fn configure(platform: &mut Platform, event: ViewEvent) -> Result<(), String> {
    platform
        .view_event(
            &ViewTarget::View(ViewId::literal(VIEW_CONFIGURATIONS)),
            event,
        )
        .map_err(|error| error.to_string())
}

/// Gives a value of a configuration, such as `b/Debug/set/target`, a new one.
fn change(platform: &mut Platform, item: &str, input: FieldInput) -> Result<(), String> {
    let (end, _) = item.match_indices('/').nth(1).unwrap();
    configure(platform, ViewEvent::TreeSelect(item[..end].into()))?;
    let field = item[end + 1..].into();
    configure(platform, ViewEvent::FieldChanged(field, input))
}

fn choose(platform: &mut Platform, item: &str, option: usize) {
    change(platform, item, FieldInput::Option(option)).unwrap();
}

fn type_into(platform: &mut Platform, item: &str, text: &str) -> Result<(), String> {
    change(platform, item, FieldInput::Text(text.into()))
}

/// Creates a configuration with a button of the dialog and names it.
fn create(platform: &mut Platform, action: &str, name: &str) {
    let (action, text) = (action.into(), String::new());
    configure(platform, ViewEvent::InputAction { action, text }).unwrap();
    let name = FieldInput::Text(name.into());
    configure(platform, ViewEvent::FieldChanged("name".into(), name)).unwrap();
}

/// The values of configuration `row`, by the names of their fields.
fn values(platform: &mut Platform, row: &str) -> Vec<(String, FieldValue)> {
    configure(platform, ViewEvent::TreeSelect(row.into())).unwrap();
    let content = platform.view_content(&ViewId::literal(VIEW_CONFIGURATIONS));
    let Some(ViewContent::TreeForm(_, form)) = content else {
        panic!("the dialog has no form");
    };
    let fields = (form.sections.into_iter()).flat_map(|section| section.fields);
    fields.map(|field| (field.label, field.value)).collect()
}

fn select_configuration(platform: &mut Platform, command: &str, name: serde_json::Value) {
    platform
        .execute(
            &CommandId::new(command).unwrap(),
            Some(&serde_json::json!({ "name": name })),
        )
        .unwrap();
}

fn select_test(platform: &mut Platform, event: ViewEvent) -> Result<(), String> {
    platform
        .view_event(&ViewTarget::View(ViewId::literal(VIEW_TESTS)), event)
        .map_err(|error| error.to_string())
}

#[test]
fn build_configurations_shape_every_cargo_action() {
    let (_keep, root) = fixture("workspace");
    let manifests: Vec<(PathBuf, Vec<u8>)> = ["Cargo.toml", "checks/Cargo.toml"]
        .map(|path| (root.join(path), fs::read(root.join(path)).unwrap()))
        .to_vec();
    let mut platform = opened(&root);
    let shown = values(&mut platform, "b/Debug");
    let names: Vec<&str> = shown.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Name",
            "Profile",
            "Features",
            "All features",
            "No default features",
            "Target triple",
            "Cargo arguments",
            "Environment",
            "Environment",
        ]
    );
    let profile = FieldValue::OneOf {
        options: ["bench", "dev", "profiling", "release", "test"]
            .map(String::from)
            .to_vec(),
        chosen: Some(1),
        otherwise: "dev".into(),
    };
    assert_eq!(shown[1].1, profile);
    let features = FieldValue::AnyOf(vec![("checks/fixed".into(), false)]);
    assert_eq!(shown[2].1, features);

    // Release with the feature that fixes `checks` makes its tests pass.
    select_configuration(&mut platform, COMMAND_SELECT_BUILD, "Release".into());
    choose(&mut platform, "b/Release/set/features", 0);
    type_into(&mut platform, "b/Release/set/cargo-arguments", "--offline").unwrap();
    select(&mut platform, "unit:checks");
    let (header, lines) = act(&mut platform, COMMAND_TEST);
    assert!(
        header.starts_with("Test checks: succeeded"),
        "{header}\n{lines:#?}"
    );
    assert_eq!(
        lines[..2],
        [
            "Configuration: Release",
            "> CARGO_NET_OFFLINE=true cargo test -p checks --release --features=checks/fixed --offline --no-fail-fast"
        ]
    );
    let config = fs::read_to_string(root.join(".retrowork/project.toml")).unwrap();
    assert!(config.contains("features = [\"checks/fixed\"]"), "{config}");

    // A custom profile from the workspace manifest and the host's target triple.
    choose(&mut platform, "b/Debug/set/profile", 2);
    let host = String::from_utf8(
        std::process::Command::new("rustc")
            .args(["--print", "host-tuple"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    type_into(&mut platform, "b/Debug/set/target", host.trim()).unwrap();
    select_configuration(&mut platform, COMMAND_SELECT_BUILD, "Debug".into());
    let (header, lines) = act(&mut platform, COMMAND_BUILD);
    assert!(header.contains("succeeded"), "{header}\n{lines:#?}");
    assert_eq!(
        lines[1],
        format!(
            "> CARGO_NET_OFFLINE=true cargo build -p checks --profile=profiling --target={}",
            host.trim()
        )
    );

    // Invalid values are refused with the configuration's name and reason.
    for (item, text, reason) in [
        (
            "b/Debug/set/target",
            "mips-unknown-nowhere",
            "build configuration `Debug`: unknown target triple `mips-unknown-nowhere`",
        ),
        (
            "b/Debug/set/cargo-arguments",
            "\"unclosed",
            "unclosed quote",
        ),
    ] {
        let error = type_into(&mut platform, item, text).unwrap_err();
        assert!(error.contains(reason), "{error}");
    }

    // A run configuration launches its target with arguments, environment
    // and working directory, using the build configuration it pins.
    select(&mut platform, "target:slow:bin:slow");
    create(&mut platform, "new-run", "slow with arguments");
    type_into(
        &mut platform,
        "r/slow with arguments/arguments",
        r#"--greeting "two words""#,
    )
    .unwrap();
    type_into(&mut platform, "r/slow with arguments/directory", "slow").unwrap();
    type_into(
        &mut platform,
        "r/slow with arguments/local-environment",
        "SLOW_GREETING=secret",
    )
    .unwrap();
    choose(&mut platform, "r/slow with arguments/build", 2);
    // Cargo refuses features of packages the launched one does not use.
    choose(&mut platform, "b/Release/set/features", 0);
    select_configuration(
        &mut platform,
        COMMAND_SELECT_RUN,
        "slow with arguments".into(),
    );
    select(&mut platform, "unit:app");
    platform
        .execute(&CommandId::literal(COMMAND_RUN), None)
        .unwrap();
    settle(
        &mut platform,
        "the program prints its settings",
        Duration::from_secs(180),
        |platform| {
            let lines = output(platform);
            [
                "arguments: --greeting | two words",
                "greeting: secret",
                "directory: slow",
            ]
            .iter()
            .all(|line| lines.contains(&(*line).to_owned()))
        },
    );
    let (header, lines) = act(&mut platform, COMMAND_STOP);
    assert!(header.starts_with("Run bin slow: cancelled"), "{header}");
    assert_eq!(
        lines[..2],
        [
            "Configuration: Release (run configuration slow with arguments)".to_owned(),
            format!(
                "> cd {} && CARGO_NET_OFFLINE=true SLOW_GREETING=<value on this machine> cargo run -p slow --bin slow --release --offline --manifest-path={} -- --greeting 'two words'",
                root.join("slow").display(),
                root.join("Cargo.toml").display()
            )
        ]
    );
    let config = fs::read_to_string(root.join(".retrowork/project.toml")).unwrap();
    assert!(!config.contains("secret"), "{config}");

    // Cargo manifests are never rewritten.
    for (path, bytes) in manifests {
        assert_eq!(fs::read(&path).unwrap(), bytes, "{}", path.display());
    }
}

fn output(platform: &Platform) -> Vec<String> {
    match platform.view_content(&ViewId::literal(VIEW_OUTPUT)) {
        Some(ViewContent::Text(text)) => text.lines.iter().map(|line| line.text.clone()).collect(),
        _ => Vec::new(),
    }
}

/// Test Results with the text beside it.
fn tests(platform: &Platform) -> (TreeModel, TextModel) {
    match platform.view_content(&ViewId::literal(VIEW_TESTS)) {
        Some(ViewContent::TreeText(tree, text)) => (tree, text),
        other => panic!("no test results: {other:?}"),
    }
}

/// The rows of Test Results that can be seen, each with its state.
fn results(platform: &Platform) -> Vec<String> {
    let (tree, _) = tests(platform);
    let rows = tree.visible().into_iter();
    rows.map(|(_, node)| node.display_label()).collect()
}

/// The visible row of Test Results whose name starts with `name`.
fn result(platform: &Platform, name: &str) -> TreeNode {
    let (tree, _) = tests(platform);
    let mut rows = tree.visible().into_iter().map(|(_, node)| node);
    let found = rows.find(|node| node.display_label().starts_with(name));
    found
        .unwrap_or_else(|| panic!("no result `{name}`"))
        .clone()
}

/// The lines beside the list.
fn test_output(platform: &Platform) -> Vec<String> {
    let (_, text) = tests(platform);
    text.lines.iter().map(|line| line.text.clone()).collect()
}

fn printed_by_failed_test(platform: &Platform, text: &str) -> bool {
    test_output(platform).iter().any(|line| line.contains(text))
}

/// Runs `command` and returns the command line and the results.
fn rerun(platform: &mut Platform, command: &str) -> (String, Vec<String>) {
    run_action(platform, command, None);
    (output(platform)[1].clone(), results(platform))
}

#[test]
fn test_results_list_each_test_with_output_place_and_rerun() {
    let (_keep, root) = fixture("workspace");
    let mut platform = opened(&root);
    select(&mut platform, "unit:checks");
    let (header, lines) = act(&mut platform, COMMAND_TEST);
    assert!(header.starts_with("Test checks: failed"), "{header}");
    assert_eq!(
        lines[1],
        "> CARGO_NET_OFFLINE=true cargo test -p checks --profile=dev --no-fail-fast"
    );
    assert_eq!(
        results(&platform),
        [
            "Test checks: 1 failed, 1 passed [failed]",
            "checks: src/lib.rs \u{b7} 1 failed, 1 passed [failed]",
            "tests::answer_is_forty_two [failed]",
            "tests::answer_is_positive [passed]",
        ]
    );

    // The first failure is selected: its row tells the reason, and what the test
    // printed is beside the list.
    let failed = result(&platform, "tests::answer_is_forty_two");
    let reason = "assertion `left == right` failed";
    assert_eq!(failed.detail.as_deref(), Some(reason));
    let (tree, text) = tests(&platform);
    assert_eq!(tree.selected.as_ref(), Some(&failed.id));
    let header = text.header.unwrap().text;
    assert_eq!(header, "tests::answer_is_forty_two failed");
    assert_eq!(text.folder.as_ref(), Some(&root));
    let printed = test_output(&platform);
    assert!(printed[1].contains("panicked at checks/src/lib.rs:14:9"));
    assert_eq!(printed[2], reason);

    // The failure opens its source at the reported place.
    select_test(&mut platform, ViewEvent::TreeActivate(failed.id)).unwrap();
    let source = root.join("checks/src/lib.rs").display().to_string();
    assert!(
        platform
            .shell()
            .documents()
            .iter()
            .any(|document| document.resource == source)
    );

    // Reruns stay in the package although another one is selected now, and
    // run only the failure's target.
    select(&mut platform, "unit:app");
    let one = "> CARGO_NET_OFFLINE=true cargo test -p checks --lib --profile=dev -- tests::answer_is_forty_two --exact";
    let (command, rows) = rerun(&mut platform, COMMAND_RERUN_FAILED);
    assert_eq!(command, one);
    assert_eq!(rows[0], "Test lib checks: 1 failed [failed]");
    let suite = result(&platform, "checks").id;
    select_test(&mut platform, ViewEvent::TreeSelect(suite)).unwrap();
    assert_eq!(rerun(&mut platform, COMMAND_RERUN_TESTS).0, one);

    // With the feature that fixes it, the whole package passes. Its suite of
    // documentation tests has none and is not listed.
    select(&mut platform, "unit:checks");
    choose(&mut platform, "b/Debug/set/features", 0);
    let (_, rows) = rerun(&mut platform, COMMAND_TEST);
    assert_eq!(
        rows,
        [
            "Test checks: 2 passed [passed]",
            "checks: src/lib.rs \u{b7} 2 passed [passed]",
            "tests::answer_is_forty_two [passed]",
            "tests::answer_is_positive [passed]",
        ]
    );
    let error = platform
        .execute(&CommandId::literal(COMMAND_RERUN_FAILED), None)
        .unwrap_err();
    assert!(error.to_string().contains("no test failed"), "{error}");
    select_test(&mut platform, ViewEvent::TreeSelect("test:0:9".into())).unwrap();
    let error = platform
        .execute(&CommandId::literal(COMMAND_RERUN_TESTS), None)
        .unwrap_err();
    assert!(error.to_string().contains("lists no tests"), "{error}");
}

#[test]
fn stopping_a_test_run_keeps_finished_results_and_says_what_is_missing() {
    let (_keep, root) = fixture("workspace");
    let mut platform = opened(&root);
    select(&mut platform, "target:slow:test:waits");
    platform
        .execute(&CommandId::literal(COMMAND_TEST), None)
        .unwrap();
    settle(
        &mut platform,
        "the quick test passes",
        Duration::from_secs(180),
        |platform| output(platform).contains(&"test finishes_quickly ... ok".to_owned()),
    );
    let (header, _) = act(&mut platform, COMMAND_STOP);
    assert!(header.starts_with("Test test waits: cancelled"), "{header}");
    assert_eq!(
        results(&platform),
        [
            "Test test waits: stopped \u{b7} 1 passed \u{b7} 1 without a result [no result]",
            "waits: slow \u{b7} tests/waits.rs \u{b7} 1 passed \u{b7} 2 announced, 1 finished [no result]",
            "finishes_quickly [passed]",
        ]
    );
}

#[test]
fn rerunning_failures_replaces_the_run_filters() {
    let (_keep, root) = fixture("workspace");
    let mut platform = opened(&root);
    select(&mut platform, "unit:checks");
    let both = serde_json::json!({"arguments": [
        "tests::answer_is_positive", "tests::answer_is_forty_two", "--exact",
    ]});
    run_action(&mut platform, COMMAND_TEST, Some(&both));
    assert_eq!(
        results(&platform)[0],
        "Test checks: 1 failed, 1 passed [failed]"
    );

    let (command, rows) = rerun(&mut platform, COMMAND_RERUN_FAILED);
    assert_eq!(
        command,
        "> CARGO_NET_OFFLINE=true cargo test -p checks --lib --profile=dev -- --exact tests::answer_is_forty_two"
    );
    // The passed test did not run again.
    assert_eq!(
        rows,
        [
            "Test lib checks: 1 failed [failed]",
            "checks: src/lib.rs \u{b7} 1 failed [failed]",
            "tests::answer_is_forty_two [failed]",
        ]
    );
}

#[test]
fn reruns_run_only_the_chosen_target_or_explain_why_they_cannot() {
    let (_keep, root) = fixture("test-names");
    let mut platform = opened(&root);
    let (header, _) = act(&mut platform, COMMAND_TEST);
    assert!(header.starts_with("Test test-names: failed"), "{header}");
    let alpha = "alpha \u{b7} tests";
    assert_eq!(
        results(&platform),
        [
            "Test test-names: 1 failed, 3 passed [failed]".to_owned(),
            format!("checks: {alpha}/checks.rs \u{b7} 1 passed [passed]"),
            format!("first: {alpha}/first.rs \u{b7} 1 passed [passed]"),
            format!("second: {alpha}/second.rs \u{b7} 1 passed [passed]"),
            "checks: beta \u{b7} tests/checks.rs \u{b7} 1 failed [failed]".to_owned(),
            "smoke [failed]".to_owned(),
        ]
    );

    // beta's `smoke` printed lines that look like the harness's own: they
    // stay its output and add no test or suite.
    let printed = test_output(&platform);
    for line in [
        "---- phantom stdout ----",
        "failures:",
        "test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
        "     Running tests/fake.rs (target/debug/deps/fake-1)",
    ] {
        assert!(printed.contains(&line.to_owned()), "{line}: {printed:#?}");
    }

    // `smoke` of one of alpha's targets reruns there alone.
    let second = result(&platform, "second").id;
    select_test(&mut platform, ViewEvent::TreeSelect(second)).unwrap();
    let (command, rows) = rerun(&mut platform, COMMAND_RERUN_TESTS);
    assert_eq!(
        command,
        "> CARGO_NET_OFFLINE=true cargo test -p alpha --test second --profile=dev"
    );
    assert_eq!(
        rows,
        [
            "Test test second: 1 passed [passed]",
            "second: alpha \u{b7} tests/second.rs \u{b7} 1 passed [passed]",
            "smoke [passed]",
        ]
    );

    // The run of beta's failing `smoke` cannot be told apart from alpha's
    // `tests/checks.rs`, and the name alone would run other `smoke` tests too.
    let (header, _) = act(&mut platform, COMMAND_TEST);
    assert!(header.starts_with("Test test-names: failed"), "{header}");
    let before = results(&platform);
    let error = platform
        .execute(&CommandId::literal(COMMAND_RERUN_FAILED), None)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot rerun only the chosen tests: smoke in checks would run too"),
        "{error}"
    );
    assert!(!workspace(&platform).is_running());
    assert_eq!(results(&platform), before);

    // The suites after a failed one run too, and failures of several suites
    // rerun together.
    for (file, name) in [
        ("alpha/tests/first.rs", "early"),
        ("beta/tests/checks.rs", "late"),
    ] {
        let test = format!("#[test]\nfn {name}() {{\n    panic!();\n}}\n");
        fs::write(root.join(file), test).unwrap();
    }
    act(&mut platform, COMMAND_TEST);
    let both = "Test test-names: 2 failed, 2 passed [failed]";
    assert_eq!(results(&platform)[0], both);
    let (command, rows) = rerun(&mut platform, COMMAND_RERUN_FAILED);
    assert_eq!(
        command,
        "> CARGO_NET_OFFLINE=true cargo test --profile=dev --no-fail-fast -- early late --exact"
    );
    assert_eq!(rows[0], "Test test-names: 2 failed [failed]");
}

#[test]
fn chosen_tests_of_several_packages_are_saved_and_run_again_alone() {
    const COVERAGE: &str = "projects.action.cargo.coverage";
    let (scratch, root) = fixture("test-names");
    for (file, name) in [
        ("alpha/tests/first.rs", "early"),
        ("alpha/tests/second.rs", "middle"),
        ("beta/tests/checks.rs", "late"),
    ] {
        let test = format!("#[test]\nfn {name}() {{\n    panic!();\n}}\n");
        fs::write(root.join(file), test).unwrap();
    }
    let export = scratch.path().join("report.json");
    let report = serde_json::json!({
        "type": "llvm.coverage.json.export", "version": "2.0.1",
        "data": [{ "files": [], "totals": { "lines": { "count": 1, "covered": 1 } } }]
    });
    fs::write(&export, report.to_string()).unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::default())
        .module(IsolatedCargo {
            coverage_export: Some(export),
            ..IsolatedCargo::default()
        })
        .build();
    open_project(&mut platform, &root);
    select_configuration(&mut platform, COMMAND_SELECT_BUILD, "Release".into());
    act(&mut platform, COMMAND_TEST);
    let (chosen, rows) = rerun(&mut platform, COMMAND_RERUN_FAILED);
    assert_eq!(rows[0], "Test test-names: 3 failed [failed]");
    assert!(chosen.ends_with("-- early middle late --exact"), "{chosen}");

    let quick = serde_json::json!({ "name": "Quick" });
    let save = CommandId::literal(COMMAND_SAVE_TESTS);
    platform.execute(&save, Some(&quick)).unwrap();
    select_configuration(&mut platform, COMMAND_SELECT_TEST, "Quick".into());
    select_configuration(&mut platform, COMMAND_SELECT_BUILD, "Debug".into());
    let described = |platform: &Platform, command: &str| {
        let command = CommandId::new(command).unwrap();
        platform.command_description(&command).unwrap()
    };
    let what = "Quick: test-names with Release, 3 tests";
    assert_eq!(described(&platform, COMMAND_TEST), format!("Test {what}"));
    assert_eq!(rerun(&mut platform, COMMAND_TEST), (chosen, rows));

    // Test with Coverage measures the same tests.
    assert_eq!(
        described(&platform, COVERAGE),
        format!("Test with Coverage {what}")
    );
    run_action(&mut platform, COVERAGE, None);
    let measured = &output(&platform)[1];
    assert!(measured.contains(" llvm-cov test "), "{measured}");
    assert!(measured.contains(" --release "), "{measured}");
    assert!(
        measured.ends_with("-- early middle late --exact"),
        "{measured}"
    );

    // A test that is gone is named, although the tool reports success.
    for file in ["alpha/tests/first.rs", "alpha/tests/second.rs"] {
        let fixed = fs::read_to_string(root.join(file)).unwrap();
        fs::write(root.join(file), fixed.replace("panic!();", "")).unwrap();
    }
    fs::write(root.join("beta/tests/checks.rs"), "").unwrap();
    let (_, rows) = rerun(&mut platform, COMMAND_TEST);
    assert_eq!(
        rows[0],
        "Test test-names: late has no result \u{b7} 2 passed [no result]"
    );
}

/// Replaces the shared configurations in one step, so that nobody reads a part of them.
fn replace_shared(root: &Path, text: &str) {
    let path = root.join(retrowork_projects::config::CONFIG_PATH);
    let beside = path.with_extension("new");
    fs::write(&beside, text).unwrap();
    fs::rename(beside, path).unwrap();
}

#[test]
fn hand_edited_configurations_are_checked_against_cargo_metadata() {
    let (_keep, root) = fixture("workspace");
    let config = root.join(".retrowork/project.toml");
    let valid = fs::read_to_string(&config).unwrap();
    let invalid = [
        (
            "[[build]]\nname = \"Odd\"\nprofile = \"fastest\"\n",
            "build configuration `Odd`: unknown profile `fastest`",
        ),
        (
            "[[build]]\nname = \"Odd\"\nfeatures = [\"checks/missing\"]\n",
            "build configuration `Odd`: unknown feature `checks/missing`; no package declares it",
        ),
        (
            "[[build]]\nname = \"Odd\"\ntarget = \"mips-unknown-nowhere\"\n",
            "build configuration `Odd`: unknown target triple `mips-unknown-nowhere`",
        ),
        (
            "[[build]]\nname = \"Odd\"\n[[run]]\nname = \"Library\"\nunit = \"greeter\"\ntarget = \"lib:greeter\"\n",
            "run configuration `Library`: lib greeter cannot be launched",
        ),
    ];
    // A project whose file is invalid opens with Debug and Release and says why.
    for (text, reason) in &invalid {
        fs::write(&config, format!("{valid}{text}")).unwrap();
        let platform = opened(&root);
        let output = platform.shell().output().lines();
        assert!(
            output.iter().any(|line| line.text.contains(reason)),
            "{reason}: {output:?}"
        );
        let names: Vec<String> = workspace(&platform)
            .build_configuration()
            .into_iter()
            .map(|build| build.name)
            .collect();
        assert_eq!(names, ["Debug"]);
    }
    // A file that turns invalid while open keeps the last valid set, and
    // the reason is reported before the build starts.
    fs::write(&config, &valid).unwrap();
    let mut platform = opened(&root);
    replace_shared(&root, &format!("{valid}{}", invalid[0].0));
    let (header, lines) = act(&mut platform, COMMAND_BUILD);
    assert!(header.contains("succeeded"), "{header}");
    assert!(lines[0].contains(invalid[0].1), "{lines:#?}");
    assert_eq!(lines[1], "Configuration: Debug");
}

#[test]
fn missing_saved_run_target_keeps_other_cargo_configurations() {
    let (_keep, root) = fixture("workspace");
    let config = root.join(".retrowork/project.toml");
    let original = fs::read_to_string(&config).unwrap();
    let valid = format!(
        "{original}[[build]]\nname = \"Odd\"\n[[run]]\nname = \"Stable\"\nunit = \"app\"\ntarget = \"bin:app\"\n"
    );
    let with_missing =
        format!("{valid}[[run]]\nname = \"Gone\"\nunit = \"app\"\ntarget = \"bin:gone\"\n");
    let assert_choices = |platform: &Platform| {
        assert_eq!(
            workspace(platform).build_configuration().unwrap().name,
            "Odd"
        );
        let names: Vec<_> = platform
            .command_choices(&CommandId::literal(COMMAND_SELECT_RUN))
            .unwrap()
            .into_iter()
            .map(|choice| choice.label)
            .collect();
        assert_eq!(names, ["Selection: workspace", "Stable"]);
    };

    fs::write(&config, &with_missing).unwrap();
    let platform = opened(&root);
    assert_choices(&platform);
    assert!(platform.shell().output().lines().iter().any(|line| {
        line.text
            .contains("no target `bin:gone` in `app`. It is kept.")
    }));
    assert_eq!(fs::read_to_string(&config).unwrap(), with_missing);
    drop(platform);

    // It is kept, too, when it appears in the file of an open project.
    fs::write(&config, valid).unwrap();
    let mut platform = opened(&root);
    replace_shared(&root, &with_missing);
    let (header, lines) = act(&mut platform, COMMAND_BUILD);
    assert!(header.contains("succeeded"), "{header}");
    assert_eq!(lines[0], "Configuration: Odd");
    assert_choices(&platform);
    assert_eq!(fs::read_to_string(&config).unwrap(), with_missing);
}

/// What the Build and Run controls say, and why Run cannot start.
fn toolbar(platform: &Platform) -> (String, String, Option<String>) {
    let run = CommandId::literal(COMMAND_RUN);
    let selection = (platform.command_choices(&CommandId::literal(COMMAND_SELECT_RUN)))
        .unwrap()
        .remove(0);
    assert_eq!(
        selection.unavailable,
        platform.command_disabled_reason(&run, None)
    );
    (
        platform
            .command_description(&CommandId::literal(COMMAND_BUILD))
            .unwrap(),
        selection.label,
        selection.unavailable,
    )
}

#[test]
fn the_toolbar_names_the_package_of_a_target_and_a_project_without_a_binary() {
    // Two packages each have a test named `checks`.
    let (_keep, root) = fixture("test-names");
    let mut platform = opened(&root);
    for package in ["alpha", "beta"] {
        select(&mut platform, &format!("target:{package}:test:checks"));
        let target = format!("test checks ({package}, test-names)");
        assert_eq!(
            toolbar(&platform),
            (
                format!("Build {target} with Debug"),
                format!("Selection: {target}"),
                Some("test checks cannot be run; select a binary or an example".to_owned())
            )
        );
    }
    let (header, lines) = act(&mut platform, COMMAND_BUILD);
    assert!(header.contains("succeeded"), "{header}\n{lines:#?}");
    assert!(lines[1].contains(" -p beta --test checks "), "{lines:#?}");

    // A library alone gives Cargo nothing to run, also for the whole project.
    let (_keep, root) = fixture("directories");
    let mut platform = opened(&root);
    select(&mut platform, "project");
    assert_eq!(
        toolbar(&platform),
        (
            "Build directories with Debug".to_owned(),
            "Selection: directories".to_owned(),
            Some(
                "project `directories` has no binary to run; select an example explicitly"
                    .to_owned()
            )
        )
    );
}

#[test]
fn a_test_run_configuration_starts_the_tests_in_its_working_directory() {
    let (_keep, root) = fixture("directories");
    let mut platform = opened(&root);
    // Without a run configuration, tests start in the package folder as
    // before, where `input.txt` is missing, through the workspace's own
    // `cfg(unix)` runner.
    select(&mut platform, "target:directories:test:files");
    let (header, lines) = act(&mut platform, COMMAND_TEST);
    assert!(header.contains("failed"), "{header}\n{lines:#?}");
    for part in ["input.txt in the working directory", "user runner: yes"] {
        assert!(
            lines.iter().any(|line| line.contains(part)),
            "{part}: {lines:#?}"
        );
    }
    // A run configuration of the test with the `data` directory passes. Its
    // runner, set for the host's target triple, takes the place of the
    // workspace's runner for this run instead of conflicting with it.
    create(&mut platform, "new-run", "files in data");
    type_into(&mut platform, "r/files in data/directory", "data").unwrap();
    type_into(&mut platform, "r/files in data/arguments", "--nocapture").unwrap();
    select_configuration(&mut platform, COMMAND_SELECT_RUN, "files in data".into());
    // A target chosen only in Cargo's configuration does not move the tests
    // away from the runner: the command names the host's triple.
    let version = std::process::Command::new("rustc")
        .arg("-vV")
        .output()
        .unwrap();
    let host = String::from_utf8(version.stdout)
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("host: ").map(str::to_owned))
        .unwrap();
    let other = if host == "i686-unknown-linux-gnu" {
        "x86_64-unknown-linux-gnu"
    } else {
        "i686-unknown-linux-gnu"
    };
    let cargo_config = root.join(".cargo/config.toml");
    let mut text = fs::read_to_string(&cargo_config).unwrap();
    text.push_str(&format!("\n[build]\ntarget = \"{other}\"\n"));
    fs::write(&cargo_config, text).unwrap();
    let (header, lines) = act(&mut platform, COMMAND_RUN);
    assert!(
        header.starts_with("Test test files: succeeded"),
        "{header}\n{lines:#?}"
    );
    assert!(
        lines.iter().any(|line| line == "user runner: none"),
        "{lines:#?}"
    );
    let shown = lines[1].strip_prefix("> ").unwrap();
    let runner = format!(
        r#"--config=target."{host}".runner=["sh","-c",'cd "$0" && exec "$@"',"{}"]"#,
        root.join("data").display()
    );
    assert_eq!(
        shlex::split(shown).unwrap(),
        [
            "CARGO_NET_OFFLINE=true",
            "cargo",
            "test",
            "-p",
            "directories",
            "--test",
            "files",
            "--profile=dev",
            &format!("--target={host}"),
            &runner,
            "--",
            "--nocapture",
        ]
    );
}

#[test]
fn cargo_arguments_cannot_override_the_settings_before_anything_runs() {
    let (_keep, root) = fixture("workspace");
    let config = root.join(".retrowork/project.toml");
    let valid = fs::read_to_string(&config).unwrap();
    let mut platform = opened(&root);
    let build = "[[build]]\nname = \"Debug\"\nprofile = \"dev\"\ncargo-arguments = [\"--profile=missing\"]\n";
    replace_shared(&root, &format!("{valid}{build}"));
    let mark = platform.shell().trace().last_seq();
    let (header, lines) = act(&mut platform, COMMAND_BUILD);
    // The reason is reported first and the last valid Debug builds.
    assert!(
        lines[0].contains(
            "build configuration `Debug`: Cargo argument `--profile=missing` sets `--profile`; use the Profile setting"
        ),
        "{lines:#?}"
    );
    assert_eq!(
        lines[2],
        "> CARGO_NET_OFFLINE=true cargo build --profile=dev"
    );
    assert!(header.contains("succeeded"), "{header}");
    let kinds: Vec<String> = (platform.shell().trace().since(mark).into_iter())
        .map(|event| event.kind)
        .filter(|kind| kind == "configuration.invalid" || kind == "task.started")
        .collect();
    assert_eq!(kinds, ["configuration.invalid", "task.started"]);
    // The dialog refuses the same argument without running anything.
    replace_shared(&root, &valid);
    settle(
        &mut platform,
        "the file is right again",
        Duration::from_secs(20),
        |platform| platform.shell().status().ends_with("is used again"),
    );
    let mark = platform.shell().trace().last_seq();
    let error = type_into(&mut platform, "b/Debug/set/cargo-arguments", "--release").unwrap_err();
    assert!(
        error.contains("build configuration `Debug`: Cargo argument `--release` sets `--release`"),
        "{error}"
    );
    assert!(
        (platform.shell().trace().since(mark).iter()).all(|event| event.kind != "task.started")
    );
    type_into(&mut platform, "b/Debug/set/cargo-arguments", "-j 2").unwrap();
}

fn source_session(
    platform: &mut Platform,
    path: &Path,
) -> retrowork_platform::document_session::DocumentSession {
    retrowork_editor::open_source_file(platform.shell_mut(), path);
    platform.flush_requests().unwrap();
    // The tab for another spelling of an open file gives way to the one of that file.
    let session =
        |platform: &Platform| (platform.shell().active_document().unwrap().provider).session();
    settle(
        platform,
        "the source loads",
        Duration::from_secs(10),
        |platform| session(platform).is_some(),
    );
    session(platform).unwrap()
}

fn launch_question(platform: &mut Platform) -> retrowork_platform::Confirmation {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(question) = platform.shell_mut().take_confirmation() {
            return question;
        }
        assert!(Instant::now() < deadline, "{}", platform.shell().status());
        platform.wait(Duration::from_millis(20));
        platform.pump();
    }
}

fn approve_launch(platform: &mut Platform, file: &str) {
    let request = launch_question(platform);
    assert!(
        request.question().detail.contains(file),
        "{:?}",
        request.question()
    );
    platform.answer_confirmation(&request, true);
}

#[test]
fn retargeted_manifest_requires_approval_for_the_new_external_test_source() {
    for (symlinked, open_backing, save_first) in [
        (false, false, false),
        (true, false, false),
        (true, false, true),
        (true, true, false),
        (true, true, true),
    ] {
        let (_keep, root) = fixture("test-names");
        let outside = root.parent().unwrap().join("external.rs");
        let original = "#[test]\nfn smoke() {}\n";
        let edited = "#[test]\nfn smoke() { panic!(\"edited external source\"); }\n";
        fs::write(&outside, original).unwrap();
        let manifest = root.join("alpha/Cargo.toml");
        let backing = manifest.with_file_name("manifest.toml");
        if symlinked {
            fs::rename(&manifest, &backing).unwrap();
            std::os::unix::fs::symlink(&backing, &manifest).unwrap();
        }
        let mut platform = opened(&root);
        select(&mut platform, "target:alpha:test:first");
        act(&mut platform, COMMAND_TEST);
        let command_line = platform
            .shell()
            .trace()
            .since(0)
            .into_iter()
            .find(|event| event.kind == "task.started")
            .unwrap()
            .detail;

        source_session(&mut platform, &outside).edit(edited.into());
        let changed = fs::read_to_string(&manifest).unwrap()
            + "\n[[test]]\nname = \"first\"\npath = \"../../external.rs\"\n";
        let manifest_tab = source_session(
            &mut platform,
            if open_backing { &backing } else { &manifest },
        );
        if open_backing {
            assert!(platform.shell().documents().iter().any(|tab| {
                tab.backing_file() == Some(backing.as_path()) && tab.opened_paths().next().is_none()
            }));
        }
        manifest_tab.edit(changed.as_str().into());
        let mark = platform.shell().trace().last_seq();
        let run = |platform: &mut Platform| {
            platform
                .execute(&CommandId::literal(COMMAND_TEST), None)
                .unwrap()
        };
        if save_first {
            platform
                .execute(&CommandId::literal(retrowork_editor::COMMAND_SAVE), None)
                .unwrap();
            settle(
                &mut platform,
                "the manual manifest write completes",
                Duration::from_secs(10),
                |_| !manifest_tab.status().dirty,
            );
        }
        run(&mut platform);
        if !save_first {
            let question = launch_question(&mut platform);
            assert_eq!(question.question().kind, "save-manifests-before-launch");
            assert!(question.question().detail.contains("alpha/Cargo.toml"));
            platform.answer_confirmation(&question, true);
        }
        let question = launch_question(&mut platform);
        assert_eq!(question.question().kind, "save-before-launch");
        assert!(question.question().detail.contains("external.rs"));
        assert_eq!(fs::read_to_string(&manifest).unwrap(), changed);
        assert_eq!(fs::read_to_string(&outside).unwrap(), original);
        assert!(!task_started_after(&platform, mark));

        platform.answer_confirmation(&question, true);
        settle(
            &mut platform,
            "Cargo runs the external test",
            Duration::from_secs(60),
            |platform| {
                platform
                    .shell()
                    .trace()
                    .since(mark)
                    .iter()
                    .any(|event| event.kind == "task.finished")
            },
        );
        assert_eq!(fs::read_to_string(&outside).unwrap(), edited);
        assert!(printed_by_failed_test(&platform, "edited external source"));
        let starts: Vec<_> = platform
            .shell()
            .trace()
            .since(mark)
            .into_iter()
            .filter(|event| event.kind == "task.started")
            .map(|event| event.detail)
            .collect();
        assert_eq!(starts, [command_line]);
    }
}

#[test]
fn retargeted_manifest_symlink_cannot_save_the_directly_opened_backing_file() {
    for (after_prompt, invalid_replacement) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let (_keep, root) = fixture("test-names");
        let manifest = root.join("alpha/Cargo.toml");
        let backing = manifest.with_file_name("manifest.toml");
        let replacement = manifest.with_file_name("new.toml");
        let external = root.parent().unwrap().join("external.rs");
        let original = fs::read_to_string(&manifest).unwrap();
        let edited = format!("{original}\n# edited manifest\n");
        let replacement_text =
            format!("{original}\n[[test]]\nname = \"first\"\npath = \"../../external.rs\"\n");
        let old_test = "#[test]\nfn smoke() {}\n";
        let new_test = r##"
#[test]
fn smoke() {
    let contents = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/manifest.toml"));
    assert!(contents.contains("# later edit"), "replacement manifest source");
}
"##;
        let replacement_on_disk = if invalid_replacement {
            "[package\n"
        } else {
            &replacement_text
        };
        fs::rename(&manifest, &backing).unwrap();
        fs::write(&replacement, replacement_on_disk).unwrap();
        fs::write(&external, old_test).unwrap();
        std::os::unix::fs::symlink(&backing, &manifest).unwrap();

        let mut platform = opened(&root);
        select(&mut platform, "target:alpha:test:first");
        let external_tab = source_session(&mut platform, &external);
        external_tab.edit(new_test.into());
        let source = source_session(&mut platform, &backing);
        source.edit(edited.as_str().into());
        let retarget = || {
            fs::remove_file(&manifest).unwrap();
            std::os::unix::fs::symlink(&replacement, &manifest).unwrap();
        };
        if !after_prompt {
            retarget();
        }

        let mark = platform.shell().trace().last_seq();
        platform
            .execute(&CommandId::literal(COMMAND_TEST), None)
            .unwrap();
        if after_prompt {
            let question = launch_question(&mut platform);
            assert_eq!(question.question().kind, "save-manifests-before-launch");
            retarget();
            platform.answer_confirmation(&question, true);
        }
        settle(
            &mut platform,
            "the manifest symlink change is reported",
            Duration::from_secs(10),
            |platform| {
                let status = platform.shell().status();
                status.contains("no longer points") && status.contains("Reopen the workspace path")
            },
        );
        assert!(!task_started_after(&platform, mark));
        assert_eq!(fs::read_to_string(&backing).unwrap(), original);
        assert_eq!(
            fs::read_to_string(&replacement).unwrap(),
            replacement_on_disk
        );
        assert_eq!(fs::read_to_string(&external).unwrap(), old_test);

        let replacement_tab = source_session(&mut platform, &manifest);
        assert_eq!(replacement_tab.path(), replacement);
        assert_ne!(replacement_tab, source);
        if invalid_replacement {
            replacement_tab.edit(replacement_text.as_str().into());
            for approve in [false, true] {
                platform
                    .execute(&CommandId::literal(COMMAND_TEST), None)
                    .unwrap();
                let question = launch_question(&mut platform);
                assert_eq!(question.question().kind, "save-manifests-before-launch");
                assert!(question.question().detail.contains("alpha/Cargo.toml"));
                assert!(!question.question().detail.contains("external.rs"));
                assert_eq!(
                    fs::read_to_string(&replacement).unwrap(),
                    replacement_on_disk
                );
                assert!(!task_started_after(&platform, mark));
                platform.answer_confirmation(&question, approve);
            }
        } else {
            platform
                .execute(&CommandId::literal(COMMAND_TEST), None)
                .unwrap();
        }
        let question = launch_question(&mut platform);
        assert_eq!(question.question().kind, "save-before-launch");
        assert!(question.question().detail.contains("external.rs"));
        assert!(!question.question().detail.contains("manifest.toml"));
        assert_eq!(fs::read_to_string(&replacement).unwrap(), replacement_text);
        assert_eq!(fs::read_to_string(&external).unwrap(), old_test);
        assert!(!task_started_after(&platform, mark));
        platform.answer_confirmation(&question, true);

        settle(
            &mut platform,
            "Cargo runs the test from the replacement manifest",
            Duration::from_secs(60),
            |platform| {
                platform
                    .shell()
                    .trace()
                    .since(mark)
                    .iter()
                    .any(|event| event.kind == "task.finished")
            },
        );
        assert!(printed_by_failed_test(
            &platform,
            "replacement manifest source"
        ));
        let starts: Vec<_> = platform
            .shell()
            .trace()
            .since(mark)
            .into_iter()
            .filter(|event| event.kind == "task.started")
            .collect();
        assert_eq!(starts.len(), 1);
        assert!(starts[0].detail.contains("-p alpha --test first"));
        assert_eq!(fs::read_to_string(&external).unwrap(), new_test);
        assert_eq!(fs::read_to_string(&backing).unwrap(), original);
        assert_eq!(fs::read_to_string(&replacement).unwrap(), replacement_text);
        assert!(source.status().dirty);
        assert_eq!(source.text().to_string(), edited);

        wait_for_lock_file(&mut platform);
        let later_edit = format!("{edited}\n# later edit\n");
        source.edit(later_edit.as_str().into());
        let mark = platform.shell().trace().last_seq();
        platform
            .execute(&CommandId::literal(COMMAND_TEST), None)
            .unwrap();
        let question = launch_question(&mut platform);
        assert_eq!(question.question().kind, "save-before-launch");
        assert!(question.question().detail.contains("alpha/manifest.toml"));
        assert_eq!(fs::read_to_string(&backing).unwrap(), original);
        assert!(!task_started_after(&platform, mark));
        platform.answer_confirmation(&question, true);
        settle(
            &mut platform,
            "Cargo runs the test against the later edit",
            Duration::from_secs(60),
            |platform| {
                platform.shell().trace().since(mark).iter().any(|event| {
                    event.kind == "task.finished" && event.detail.contains("succeeded")
                })
            },
        );
        assert_eq!(fs::read_to_string(&backing).unwrap(), later_edit);
    }
}

#[test]
fn build_prompts_for_a_new_members_invalid_manifest_before_discovery() {
    for (manual_root_save, symlinked) in [(true, false), (false, false), (true, true)] {
        let (_keep, root) = fixture("test-names");
        let root_manifest = root.join("Cargo.toml");
        let member = root.join("members/new");
        let excluded = root.join("members/ignored");
        let invalid = "[package\n";
        let valid = "[package]\nname = 'new-member'\nversion = '0.1.0'\nedition = '2021'\n";
        let excluded_disk = "[package]\nname = 'ignored'\nversion = '0.1.0'\n[workspace]\n";
        for (directory, manifest) in [(&member, invalid), (&excluded, excluded_disk)] {
            fs::create_dir_all(directory.join("src")).unwrap();
            fs::write(directory.join("Cargo.toml"), manifest).unwrap();
            fs::write(directory.join("src/lib.rs"), "").unwrap();
        }
        let mut platform = opened(&root);
        let excluded_tab = source_session(&mut platform, &excluded.join("Cargo.toml"));
        excluded_tab.edit(
            format!("{excluded_disk}# outside the workspace\n")
                .as_str()
                .into(),
        );
        let manifest = member.join("Cargo.toml");
        let backing = if symlinked {
            let backing = member.join("manifest.toml");
            fs::rename(&manifest, &backing).unwrap();
            std::os::unix::fs::symlink(&backing, &manifest).unwrap();
            backing
        } else {
            manifest
        };
        source_session(&mut platform, &backing).edit(valid.into());
        if symlinked {
            let tab = platform.shell().active_document().unwrap();
            assert!(tab.opened_paths().next().is_none());
        }
        let root_tab = source_session(&mut platform, &root_manifest);
        root_tab.edit(
            "[workspace]\nresolver = '2'\nmembers = ['alpha', 'beta', 'members/*']\nexclude = ['members/ignored']\n".into(),
        );
        if manual_root_save {
            platform
                .execute(&CommandId::literal(retrowork_editor::COMMAND_SAVE), None)
                .unwrap();
            settle(
                &mut platform,
                "the root manifest is saved",
                Duration::from_secs(10),
                |_| !root_tab.status().dirty,
            );
        }
        let mark = platform.shell().trace().last_seq();
        let request = |platform: &mut Platform| {
            platform
                .execute(&CommandId::literal(COMMAND_BUILD), None)
                .unwrap()
        };
        request(&mut platform);
        if !manual_root_save {
            let question = launch_question(&mut platform);
            assert_eq!(question.question().kind, "save-manifests-before-launch");
            assert!(!question.question().detail.contains("members/"));
            platform.answer_confirmation(&question, true);
        }
        for approve in [false, true] {
            if approve {
                request(&mut platform);
            }
            let question = launch_question(&mut platform);
            assert_eq!(question.question().kind, "save-manifests-before-launch");
            assert!(
                question
                    .question()
                    .detail
                    .contains("members/new/Cargo.toml")
            );
            assert!(!question.question().detail.contains("members/ignored"));
            assert_eq!(
                fs::read_to_string(member.join("Cargo.toml")).unwrap(),
                invalid
            );
            assert_eq!(
                fs::read_to_string(excluded.join("Cargo.toml")).unwrap(),
                excluded_disk
            );
            assert!(!task_started_after(&platform, mark));
            platform.answer_confirmation(&question, approve);
        }
        settle(
            &mut platform,
            "the workspace builds",
            Duration::from_secs(60),
            |platform| {
                platform.shell().trace().since(mark).iter().any(|event| {
                    event.kind == "task.finished" && event.detail.contains("succeeded")
                })
            },
        );
        assert!(
            workspace(&platform)
                .project()
                .unwrap()
                .unit("new-member")
                .is_some()
        );
        assert_eq!(
            fs::read_to_string(member.join("Cargo.toml")).unwrap(),
            valid
        );
        assert_eq!(
            fs::read_to_string(excluded.join("Cargo.toml")).unwrap(),
            excluded_disk
        );
        assert!(excluded_tab.status().dirty);
    }
}

#[test]
fn build_leaves_a_removed_members_dirty_manifest_alone() {
    let (_keep, root) = fixture("test-names");
    let mut platform = opened(&root);
    let removed = root.join("beta/Cargo.toml");
    let disk = fs::read_to_string(&removed).unwrap();
    let dirty = format!("{disk}\n# beta editor edit\n");
    let removed_tab = source_session(&mut platform, &removed);
    removed_tab.edit(dirty.as_str().into());
    let root_tab = source_session(&mut platform, &root.join("Cargo.toml"));
    root_tab.edit("[workspace]\nresolver = '2'\nmembers = ['alpha']\n".into());
    platform
        .execute(&CommandId::literal(retrowork_editor::COMMAND_SAVE), None)
        .unwrap();
    settle(
        &mut platform,
        "the workspace membership is saved",
        Duration::from_secs(10),
        |_| !root_tab.status().dirty,
    );

    let (header, _) = act(&mut platform, COMMAND_BUILD);
    assert!(header.contains("succeeded"), "{header}");
    assert!(
        workspace(&platform)
            .project()
            .unwrap()
            .unit("beta")
            .is_none()
    );
    assert!(removed_tab.status().dirty);
    assert_eq!(removed_tab.text().to_string(), dirty);
    assert_eq!(fs::read_to_string(removed).unwrap(), disk);
}

#[test]
fn build_stages_an_invalid_path_dependency_after_saving_the_referring_manifest() {
    let (_keep, root) = fixture("test-names");
    let local = root.join("local");
    let invalid = "[package\n";
    let corrected = "[package]\nname = 'local'\nversion = '0.1.0'\nedition = '2021'\n";
    fs::create_dir_all(local.join("src")).unwrap();
    fs::write(local.join("src/lib.rs"), "").unwrap();
    fs::write(local.join("Cargo.toml"), invalid).unwrap();
    let mut platform = opened(&root);
    let local_tab = source_session(&mut platform, &local.join("Cargo.toml"));
    local_tab.edit(corrected.into());
    let alpha = root.join("alpha/Cargo.toml");
    let original = fs::read_to_string(&alpha).unwrap();
    let changed = format!(
        "{original}\n[target.'cfg(unix)'.dependencies]\nlocal = {{ path = '../local' }}\n",
    );
    let alpha_tab = source_session(&mut platform, &alpha);
    alpha_tab.edit(changed.as_str().into());
    let mark = platform.shell().trace().last_seq();
    platform
        .execute(&CommandId::literal(COMMAND_BUILD), None)
        .unwrap();
    let question = launch_question(&mut platform);
    assert_eq!(question.question().kind, "save-manifests-before-launch");
    assert!(question.question().detail.contains("alpha/Cargo.toml"));
    assert!(!question.question().detail.contains("local/Cargo.toml"));
    platform.answer_confirmation(&question, true);
    let question = launch_question(&mut platform);
    assert_eq!(question.question().kind, "save-manifests-before-launch");
    assert!(question.question().detail.contains("local/Cargo.toml"));
    assert_eq!(
        fs::read_to_string(local.join("Cargo.toml")).unwrap(),
        invalid
    );
    assert!(!task_started_after(&platform, mark));
    platform.answer_confirmation(&question, true);
    settle(
        &mut platform,
        "Build includes the corrected path dependency",
        Duration::from_secs(60),
        |platform| {
            platform
                .shell()
                .trace()
                .since(mark)
                .iter()
                .any(|event| event.kind == "task.finished" && event.detail.contains("succeeded"))
        },
    );
    assert!(
        workspace(&platform)
            .project()
            .unwrap()
            .unit("local")
            .is_some()
    );
    assert_eq!(
        fs::read_to_string(local.join("Cargo.toml")).unwrap(),
        corrected
    );

    wait_for_lock_file(&mut platform);
    let local_edit = format!("{corrected}\n# keep this edit unsaved\n");
    local_tab.edit(local_edit.as_str().into());
    alpha_tab.edit(original.as_str().into());
    let mark = platform.shell().trace().last_seq();
    platform
        .execute(&CommandId::literal(COMMAND_BUILD), None)
        .unwrap();
    let question = launch_question(&mut platform);
    assert_eq!(question.question().kind, "save-manifests-before-launch");
    assert!(question.question().detail.contains("alpha/Cargo.toml"));
    assert!(!question.question().detail.contains("local/Cargo.toml"));
    assert!(!task_started_after(&platform, mark));
    platform.answer_confirmation(&question, true);
    wait_for_build(&mut platform, mark);
    assert!(
        workspace(&platform)
            .project()
            .unwrap()
            .unit("local")
            .is_none()
    );
    assert_eq!(
        fs::read_to_string(local.join("Cargo.toml")).unwrap(),
        corrected
    );
    assert!(local_tab.status().dirty);
    assert_eq!(local_tab.text().to_string(), local_edit);
}

/// Waits until Projects has read the lock file that the first run of Cargo wrote. A project
/// that changes while a launch waits for an answer stops the launch.
fn wait_for_lock_file(platform: &mut Platform) {
    settle(
        platform,
        "Projects knows the lock file",
        Duration::from_secs(10),
        |platform| {
            let project = workspace(platform).project().unwrap();
            project.workspace.as_ref().unwrap().warning.is_none()
        },
    );
}

fn wait_for_build(platform: &mut Platform, mark: u64) {
    settle(
        platform,
        "Build succeeds",
        Duration::from_secs(60),
        |platform| {
            platform.shell().trace().since(mark).iter().any(|event| {
                assert_ne!(event.kind, "launch.blocked", "{}", event.detail);
                event.kind == "task.finished" && event.detail.contains("succeeded")
            })
        },
    );
}

#[test]
fn build_offers_a_dirty_root_before_checking_saved_member_and_exclusion_patterns() {
    for invalid in [
        "[workspace]\nresolver = '2'\nmembers = ['crates/[']\n",
        "[workspace]\nresolver = '2'\nmembers = ['alpha', 'beta']\nexclude = ['crates/[']\n",
    ] {
        let (_keep, root) = fixture("test-names");
        let path = root.join("Cargo.toml");
        let valid = fs::read_to_string(&path).unwrap();
        let mut platform = opened(&root);
        let root_tab = source_session(&mut platform, &path);
        root_tab.edit(invalid.into());
        platform
            .execute(&CommandId::literal(retrowork_editor::COMMAND_SAVE), None)
            .unwrap();
        settle(
            &mut platform,
            "the root edit is saved",
            Duration::from_secs(10),
            |_| !root_tab.status().dirty,
        );
        root_tab.edit(valid.as_str().into());
        let mark = platform.shell().trace().last_seq();
        for approve in [false, true] {
            platform
                .execute(&CommandId::literal(COMMAND_BUILD), None)
                .unwrap();
            let question = launch_question(&mut platform);
            assert_eq!(question.question().kind, "save-manifests-before-launch");
            assert!(question.question().detail.ends_with("\nCargo.toml"));
            assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
            assert!(!task_started_after(&platform, mark));
            platform.answer_confirmation(&question, approve);
        }
        wait_for_build(&mut platform, mark);
        assert_eq!(fs::read_to_string(&path).unwrap(), valid);
    }
}

#[test]
fn build_matches_members_through_a_symlink_before_normalizing_parent_components() {
    let (_keep, root) = fixture("test-names");
    let mut platform = opened(&root);
    let physical = root.join("sub/member/Cargo.toml");
    let selected = root.join("member/Cargo.toml");
    let unmatched = root.join("member-unmatched/Cargo.toml");
    let invalid = "[package\n";
    let valid = "[package]\nname = 'cargo-selected'\nversion = '0.1.0'\nedition = '2021'\n";
    let physical_disk = "[package]\nname = 'physical'\nversion = '0.1.0'\n";
    let unmatched_disk = "[package]\nname = 'unmatched'\nversion = '0.1.0'\n";
    for (path, text) in [
        (&physical, physical_disk),
        (&selected, invalid),
        (&unmatched, unmatched_disk),
    ] {
        let src = path.parent().unwrap().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("lib.rs"), "").unwrap();
        fs::write(path, text).unwrap();
    }
    fs::create_dir(root.join("sub/deep")).unwrap();
    std::os::unix::fs::symlink("sub/deep", root.join("alias")).unwrap();
    assert_eq!(
        root.join("alias/../member/Cargo.toml")
            .canonicalize()
            .unwrap(),
        physical
    );
    let physical_tab = source_session(&mut platform, &physical);
    physical_tab.edit(format!("{physical_disk}# keep unsaved\n").as_str().into());
    let unmatched_tab = source_session(&mut platform, &unmatched);
    unmatched_tab.edit(format!("{unmatched_disk}# keep unsaved\n").as_str().into());
    source_session(&mut platform, &selected).edit(valid.into());
    let root_tab = source_session(&mut platform, &root.join("Cargo.toml"));
    root_tab.edit(
        "[workspace]\nresolver = '2'\nmembers = ['alpha', 'beta', 'alias/../member*']\n".into(),
    );
    let mark = platform.shell().trace().last_seq();
    platform
        .execute(&CommandId::literal(COMMAND_BUILD), None)
        .unwrap();
    approve_launch(&mut platform, "Cargo.toml");
    let question = launch_question(&mut platform);
    assert_eq!(question.question().kind, "save-manifests-before-launch");
    assert!(question.question().detail.ends_with("\nmember/Cargo.toml"));
    assert!(!question.question().detail.contains("sub/member"));
    assert!(!question.question().detail.contains("member-unmatched"));
    assert_eq!(fs::read_to_string(&selected).unwrap(), invalid);
    assert!(!task_started_after(&platform, mark));
    platform.answer_confirmation(&question, true);
    wait_for_build(&mut platform, mark);
    let project = workspace(&platform).project().unwrap();
    assert_eq!(project.unit("cargo-selected").unwrap().manifest, selected);
    assert!(project.unit("physical").is_none());
    assert!(project.unit("unmatched").is_none());
    assert_eq!(fs::read_to_string(&selected).unwrap(), valid);
    assert_eq!(fs::read_to_string(&physical).unwrap(), physical_disk);
    assert_eq!(fs::read_to_string(&unmatched).unwrap(), unmatched_disk);
    assert!(physical_tab.status().dirty && unmatched_tab.status().dirty);
}

#[test]
fn build_waits_for_save_as_from_outside_to_a_new_glob_member() {
    use retrowork_platform::document_file::Destination;

    let (_keep, root) = fixture("test-names");
    let member = root.join("members/new");
    let destination = member.join("Cargo.toml");
    let outside = root.parent().unwrap().join("draft.toml");
    let invalid = "[package\n";
    let corrected = "[package]\nname = 'new-member'\nversion = '0.1.0'\nedition = '2021'\n";
    fs::create_dir_all(member.join("src")).unwrap();
    fs::write(member.join("src/lib.rs"), "").unwrap();
    fs::write(&destination, invalid).unwrap();
    fs::write(&outside, "# draft\n").unwrap();

    let discovery_calls = Arc::new(AtomicUsize::new(0));
    let mut platform = Platform::builder()
        .user_settings(ASK_BEFORE_SAVING)
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::default())
        .module(IsolatedCargo {
            discovery_calls: Some(Arc::clone(&discovery_calls)),
            ..Default::default()
        })
        .build();
    open_project(&mut platform, &root);
    let root_tab = source_session(&mut platform, &root.join("Cargo.toml"));
    root_tab.edit("[workspace]\nresolver = '2'\nmembers = ['alpha', 'beta', 'members/*']\n".into());
    platform
        .execute(&CommandId::literal(retrowork_editor::COMMAND_SAVE), None)
        .unwrap();
    settle(
        &mut platform,
        "the workspace membership is saved",
        Duration::from_secs(10),
        |_| !root_tab.status().dirty,
    );

    let draft = source_session(&mut platform, &outside);
    draft.edit(corrected.into());
    let id = platform.shell().active_document().unwrap().id;
    let inspected = Destination::inspect(here().files(), &destination).unwrap();
    let reserved = platform
        .shell_mut()
        .reserve_resource(
            id,
            destination.display().to_string(),
            "Cargo.toml".into(),
            inspected.file_identity(),
        )
        .unwrap();
    let Destination::Existing(replacement) = inspected else {
        panic!("missing invalid manifest")
    };
    let held_write = draft.overwrite(replacement).unwrap();
    let before = discovery_calls.load(Ordering::Relaxed);
    let mark = platform.shell().trace().last_seq();
    platform
        .execute(&CommandId::literal(COMMAND_BUILD), None)
        .unwrap();
    let question = launch_question(&mut platform);
    assert_eq!(question.question().kind, "save-manifests-before-launch");
    assert!(
        question
            .question()
            .detail
            .contains("members/new/Cargo.toml")
    );
    assert!(!question.question().detail.contains("draft.toml"));
    platform.answer_confirmation(&question, true);
    assert!(platform.shell().status().contains("Waiting for files"));
    assert_eq!(discovery_calls.load(Ordering::Relaxed), before);
    assert!(!task_started_after(&platform, mark));
    assert_eq!(fs::read_to_string(&destination).unwrap(), invalid);

    let saved = held_write.request().write(here().files()).unwrap();
    let shell = platform.shell_mut();
    shell.finish_resource_change(reserved, true);
    held_write.finish(Ok(saved));
    shell.document_save_finished(destination.clone(), true);
    settle(
        &mut platform,
        "discovery and Build finish after Save As",
        Duration::from_secs(60),
        |platform| {
            platform
                .shell()
                .trace()
                .since(mark)
                .iter()
                .any(|event| event.kind == "task.finished" && event.detail.contains("succeeded"))
        },
    );
    assert!(discovery_calls.load(Ordering::Relaxed) > before);
    assert!(
        workspace(&platform)
            .project()
            .unwrap()
            .unit("new-member")
            .is_some()
    );
    assert_eq!(fs::read_to_string(destination).unwrap(), corrected);
    assert_eq!(fs::read_to_string(outside).unwrap(), "# draft\n");
}

#[test]
fn moved_manifest_with_no_dirty_old_tab_still_stages_replacement_before_source() {
    for open_former in [false, true] {
        let (_keep, root) = fixture("test-names");
        let manifest = root.join("alpha/Cargo.toml");
        let former = manifest.with_file_name("former.toml");
        let replacement = manifest.with_file_name("replacement.toml");
        let original = fs::read_to_string(&manifest).unwrap();
        fs::rename(&manifest, &former).unwrap();
        fs::write(&replacement, &original).unwrap();
        std::os::unix::fs::symlink(&former, &manifest).unwrap();
        let outside = root.parent().unwrap().join("external.rs");
        let old_test = "#[test]\nfn smoke() {}\n";
        let new_test = "#[test]\nfn smoke() { panic!(\"edited replacement source\"); }\n";
        fs::write(&outside, old_test).unwrap();
        let mut platform = opened(&root);
        select(&mut platform, "target:alpha:test:first");
        if open_former {
            assert!(!source_session(&mut platform, &manifest).status().dirty);
        }
        fs::remove_file(&manifest).unwrap();
        std::os::unix::fs::symlink(&replacement, &manifest).unwrap();
        let changed =
            format!("{original}\n[[test]]\nname = \"first\"\npath = \"../../external.rs\"\n");
        source_session(&mut platform, &replacement).edit(changed.as_str().into());
        source_session(&mut platform, &outside).edit(new_test.into());
        let mark = platform.shell().trace().last_seq();
        platform
            .execute(&CommandId::literal(COMMAND_TEST), None)
            .unwrap();
        let question = launch_question(&mut platform);
        assert_eq!(question.question().kind, "save-manifests-before-launch");
        assert!(question.question().detail.contains("alpha/Cargo.toml"));
        platform.answer_confirmation(&question, true);
        let question = launch_question(&mut platform);
        assert_eq!(question.question().kind, "save-before-launch");
        assert!(question.question().detail.contains("external.rs"));
        assert_eq!(fs::read_to_string(&outside).unwrap(), old_test);
        assert_eq!(fs::read_to_string(&replacement).unwrap(), changed);
        assert!(!task_started_after(&platform, mark));
        platform.answer_confirmation(&question, true);
        settle(
            &mut platform,
            "the named test finishes",
            Duration::from_secs(60),
            |platform| {
                platform
                    .shell()
                    .trace()
                    .since(mark)
                    .iter()
                    .any(|event| event.kind == "task.finished")
            },
        );
        assert!(printed_by_failed_test(
            &platform,
            "edited replacement source"
        ));
        assert_eq!(fs::read_to_string(outside).unwrap(), new_test);
        assert_eq!(fs::read_to_string(former).unwrap(), original);
    }
}

#[test]
fn moved_named_test_link_stops_the_approved_write_and_refreshes_on_retry() {
    let (_keep, root) = fixture("test-names");
    let alias = root.join("alpha/tests/first.rs");
    let external = root.parent().unwrap();
    let former = external.join("former.rs");
    let replacement = external.join("replacement.rs");
    let old_test = "#[test]\nfn smoke() {}\n";
    let new_test = "#[test]\nfn smoke() { panic!(\"replacement test ran\"); }\n";
    fs::write(&former, old_test).unwrap();
    fs::write(&replacement, old_test).unwrap();
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&former, &alias).unwrap();
    let mut platform = opened(&root);
    select(&mut platform, "target:alpha:test:first");
    let former_tab = source_session(&mut platform, &former);
    former_tab.edit("// never write the former backing file\n".into());
    let new_tab = source_session(&mut platform, &replacement);
    new_tab.edit(new_test.into());
    let mark = platform.shell().trace().last_seq();
    platform
        .execute(&CommandId::literal(COMMAND_TEST), None)
        .unwrap();
    let question = launch_question(&mut platform);
    assert_eq!(question.question().kind, "save-before-launch");
    assert!(question.question().detail.contains("alpha/tests/first.rs"));
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&replacement, &alias).unwrap();
    platform.answer_confirmation(&question, true);
    settle(
        &mut platform,
        "the test link change stops launch",
        Duration::from_secs(10),
        |platform| platform.shell().status().contains("no longer points"),
    );
    assert!(!task_started_after(&platform, mark));
    assert_eq!(fs::read_to_string(&former).unwrap(), old_test);
    assert_eq!(fs::read_to_string(&replacement).unwrap(), old_test);
    assert!(former_tab.status().dirty);

    assert_eq!(source_session(&mut platform, &alias), new_tab);
    platform
        .execute(&CommandId::literal(COMMAND_TEST), None)
        .unwrap();
    let question = launch_question(&mut platform);
    assert!(question.question().detail.contains("alpha/tests/first.rs"));
    assert!(!task_started_after(&platform, mark));
    platform.answer_confirmation(&question, true);
    settle(
        &mut platform,
        "the replacement test finishes",
        Duration::from_secs(60),
        |platform| {
            platform
                .shell()
                .trace()
                .since(mark)
                .iter()
                .any(|event| event.kind == "task.finished")
        },
    );
    assert!(printed_by_failed_test(&platform, "replacement test ran"));
    assert_eq!(fs::read_to_string(&replacement).unwrap(), new_test);
    assert_eq!(fs::read_to_string(&former).unwrap(), old_test);
    assert!(former_tab.status().dirty);
}

#[test]
fn build_saves_an_ordinary_module_opened_through_a_workspace_symlink() {
    let (_keep, root) = fixture("test-names");
    let (module, alias) = symlinked_module(&root);
    let mut platform = opened(&root);
    let session = source_session(&mut platform, &module);
    let spelling = root.join("alpha/src/../src/helper.rs");
    let reactivated = source_session(&mut platform, &spelling);
    assert_eq!(session, reactivated);
    assert_eq!(platform.shell().documents().len(), 1);
    session.edit("pub const fn value() -> u32 { 7 }\n".into());
    let mark = platform.shell().trace().last_seq();
    platform
        .execute(&CommandId::literal(COMMAND_BUILD), None)
        .unwrap();
    approve_launch(&mut platform, "alpha/src/helper.rs");
    settle(
        &mut platform,
        "Cargo builds the edited module",
        Duration::from_secs(60),
        |platform| {
            platform
                .shell()
                .trace()
                .since(mark)
                .iter()
                .any(|event| event.kind == "task.finished" && event.detail.contains("succeeded"))
        },
    );
    assert_eq!(
        fs::read_to_string(module).unwrap(),
        "pub const fn value() -> u32 { 7 }\n"
    );
    assert!(fs::symlink_metadata(alias).unwrap().is_symlink());
}

#[test]
fn retargeted_manifest_leaves_the_former_target_in_another_project_dirty() {
    for save_first in [false, true] {
        let (_keep, root) = fixture("test-names");
        let other = root.parent().unwrap().join("other");
        fs::create_dir_all(other.join("src")).unwrap();
        fs::write(
            other.join("Cargo.toml"),
            "[package]\nname = \"other\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        retrowork_projects::config::ProjectConfig::new("other".into(), "cargo".into(), vec![])
            .create(here().files(), &other)
            .unwrap();
        let former = other.join("src/lib.rs");
        let original = "#[test]\nfn smoke() { panic!(\"former disk source\"); }\n";
        fs::write(&former, original).unwrap();
        let manifest = root.join("alpha/Cargo.toml");
        let local = fs::read_to_string(&manifest).unwrap();
        fs::write(
            &manifest,
            format!("{local}\n[[test]]\nname = \"first\"\npath = \"../../other/src/lib.rs\"\n"),
        )
        .unwrap();

        let mut platform = opened(&other);
        let former_tab = source_session(&mut platform, &former);
        former_tab.edit("#[test]\nfn smoke() { panic!(\"former editor source\"); }\n".into());
        open_project(&mut platform, &root);
        workspace(&platform)
            .set_scope(Scope::Target {
                unit: "alpha".into(),
                target: "test:first".into(),
            })
            .unwrap();
        let next = root.join("alpha/tests/first.rs");
        source_session(&mut platform, &next)
            .edit("#[test]\nfn smoke() { panic!(\"new local source\"); }\n".into());
        let manifest_tab = source_session(&mut platform, &manifest);
        manifest_tab.edit(local.as_str().into());

        let mark = platform.shell().trace().last_seq();
        if save_first {
            platform
                .execute(&CommandId::literal(retrowork_editor::COMMAND_SAVE), None)
                .unwrap();
            settle(
                &mut platform,
                "the manual manifest save finishes",
                Duration::from_secs(10),
                |_| !manifest_tab.status().dirty,
            );
        }
        platform
            .execute(&CommandId::literal(COMMAND_TEST), None)
            .unwrap();
        if !save_first {
            approve_launch(&mut platform, "alpha/Cargo.toml");
        }
        let question = launch_question(&mut platform);
        assert!(question.question().detail.contains("alpha/tests/first.rs"));
        assert!(!question.question().detail.contains("other/src/lib.rs"));
        assert!(!task_started_after(&platform, mark));
        platform.answer_confirmation(&question, true);
        settle(
            &mut platform,
            "Cargo tests the local source",
            Duration::from_secs(60),
            |platform| {
                platform
                    .shell()
                    .trace()
                    .since(mark)
                    .iter()
                    .any(|event| event.kind == "task.finished")
            },
        );
        assert!(printed_by_failed_test(&platform, "new local source"));
        assert!(former_tab.status().dirty);
        assert_eq!(fs::read_to_string(former).unwrap(), original);
    }
}

fn task_started_after(platform: &Platform, mark: u64) -> bool {
    platform
        .shell()
        .trace()
        .since(mark)
        .iter()
        .any(|event| event.kind == "task.started")
}

#[test]
fn refreshed_profile_choices_reject_a_removed_profile_before_build() {
    let (_keep, root) = fixture("workspace");
    let mut platform = opened(&root);
    choose(&mut platform, "b/Debug/set/profile", 2);
    let manifest = root.join("Cargo.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    assert!(original.contains("[profile.profiling]"));
    let edited = original.replace("[profile.profiling]", "[profile.replacement]");
    source_session(&mut platform, &manifest).edit(edited.as_str().into());
    let mark = platform.shell().trace().last_seq();
    platform
        .execute(&CommandId::literal(COMMAND_BUILD), None)
        .unwrap();
    approve_launch(&mut platform, "Cargo.toml");
    settle(
        &mut platform,
        "the removed profile is reported",
        Duration::from_secs(60),
        |platform| {
            platform
                .shell()
                .status()
                .contains("unknown profile `profiling`")
        },
    );
    assert!(!task_started_after(&platform, mark));
    assert!(matches!(
        &values(&mut platform, "b/Debug")[1].1,
        FieldValue::OneOf { options, .. } if options.contains(&"replacement".to_owned())
    ));
    let repaired = format!("{edited}\n[profile.profiling]\ninherits = \"release\"\n");
    source_session(&mut platform, &manifest).edit(repaired.as_str().into());
    platform
        .execute(&CommandId::literal(COMMAND_BUILD), None)
        .unwrap();
    approve_launch(&mut platform, "Cargo.toml");
    settle(
        &mut platform,
        "the restored profile builds",
        Duration::from_secs(60),
        |platform| {
            platform
                .shell()
                .trace()
                .since(mark)
                .iter()
                .any(|event| event.kind == "task.finished" && event.detail.contains("succeeded"))
        },
    );
}

fn symlinked_module(root: &Path) -> (PathBuf, PathBuf) {
    let module = root.parent().unwrap().join("shared.rs");
    fs::write(&module, "pub fn value() -> u32 { 2 }\n").unwrap();
    let alias = root.join("alpha/src/helper.rs");
    std::os::unix::fs::symlink(&module, &alias).unwrap();
    fs::write(
        root.join("alpha/src/lib.rs"),
        "mod helper;\npub const VALUE: u32 = helper::value();\n",
    )
    .unwrap();
    (module, alias)
}

#[test]
fn build_saves_symlinked_modules_from_session_restore_and_crash_recovery() {
    use retrowork_platform::document_session::SourceEvent;

    for recover_dirty in [false, true] {
        let (_keep, root) = fixture("test-names");
        let (module, alias) = symlinked_module(&root);
        let state = root.parent().unwrap().join("state");
        let state_file = state.join("state.json");
        let fixed = "pub const fn value() -> u32 { 7 }\n";
        let build_platform = || {
            let builder = cargo_platform();
            if recover_dirty {
                builder.recovery_directory(&state).build()
            } else {
                builder.state_file(&state_file).build()
            }
        };
        let mut first = build_platform();
        open_project(&mut first, &root);
        source_session(&mut first, &alias);
        if recover_dirty {
            let id = first.shell().active_document().unwrap().id;
            first
                .view_event(
                    &ViewTarget::Document(id),
                    SourceEvent::Edited(fixed.into()).into(),
                )
                .unwrap();
        }
        first
            .persistence()
            .unwrap()
            .flush(Duration::from_secs(5))
            .unwrap();
        drop(first);

        let mut restored = build_platform();
        if recover_dirty {
            restored.settle(Duration::from_secs(10));
            assert_eq!(
                restored.take_recovery_offer().unwrap().documents,
                [module.display().to_string()]
            );
            restored.answer_recovery(true);
            open_project(&mut restored, &root);
        }
        let session = |platform: &Platform| {
            let tab = platform.shell().active_document()?;
            platform.document_content(tab.id);
            tab.provider.session()
        };
        settle(
            &mut restored,
            "the canonical tab restores without opening its alias",
            Duration::from_secs(20),
            |platform| {
                workspace(platform).project().is_some()
                    && session(platform)
                        .is_some_and(|session| !recover_dirty || session.status().dirty)
            },
        );
        let tab = restored.shell().active_document().unwrap();
        assert_eq!(tab.backing_file(), Some(module.as_path()));
        assert_eq!(tab.opened_paths().collect::<Vec<_>>(), [alias.as_path()]);
        if !recover_dirty {
            session(&restored).unwrap().edit(fixed.into());
        }
        let mark = restored.shell().trace().last_seq();
        restored
            .execute(&CommandId::literal(COMMAND_BUILD), None)
            .unwrap();
        approve_launch(&mut restored, "alpha/src/helper.rs");
        settle(
            &mut restored,
            "Cargo builds from the restored editor revision",
            Duration::from_secs(60),
            |platform| {
                platform.shell().trace().since(mark).iter().any(|event| {
                    event.kind == "task.finished" && event.detail.contains("succeeded")
                })
            },
        );
        assert_eq!(fs::read_to_string(&module).unwrap(), fixed);
    }
}

#[test]
fn a_clean_build_needs_no_scan_and_a_stopped_scan_holds_up_no_build() {
    let (_keep, root) = fixture("test-names");
    let (entered, started) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel();
    let (finished, completion) = std::sync::mpsc::channel();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::default())
        .module(IsolatedCargo {
            held_scan: Some(Arc::new(HeldScan {
                entered,
                finished,
                release: std::sync::Mutex::new(held),
            })),
            ..Default::default()
        })
        .build();
    open_project(&mut platform, &root);
    let source = source_session(&mut platform, &root.join("alpha/src/lib.rs"));
    let (header, _) = act(&mut platform, COMMAND_BUILD);
    assert!(header.contains("succeeded"), "{header}");

    source.edit("// pending change".into());
    let mark = platform.shell().trace().last_seq();
    let build = CommandId::literal(COMMAND_BUILD);
    platform.execute(&build, None).unwrap();
    let token = started.recv_timeout(Duration::from_secs(10)).unwrap();
    platform
        .execute(&CommandId::literal(COMMAND_STOP), None)
        .unwrap();
    assert!(token.is_cancelled());
    platform.pump();
    assert!(source.status().dirty);

    platform.execute(&build, None).unwrap();
    let token = started.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(!token.is_cancelled());
    assert!(!task_started_after(&platform, mark));
    let mut ends = [(); 2].map(|()| {
        release.send(()).unwrap();
        completion.recv_timeout(Duration::from_secs(10)).unwrap()
    });
    ends.sort();
    assert_eq!(
        ends,
        [Ok(()), Err("Workspace manifest scan stopped".into())]
    );
    // The launch looks for unsaved manifests first, and then for sources.
    release.send(()).unwrap();
    settle(
        &mut platform,
        "the second build saves the file",
        Duration::from_secs(20),
        |_| !source.status().dirty,
    );
}

#[test]
fn moving_an_in_workspace_module_link_after_consent_is_requested_blocks_the_write() {
    let (_keep, root) = fixture("test-names");
    let former = root.join("alpha/src/former.rs");
    let replacement = root.join("alpha/src/new.rs");
    let alias = root.join("alpha/src/helper.rs");
    fs::write(&former, "// former").unwrap();
    fs::write(&replacement, "// replacement").unwrap();
    std::os::unix::fs::symlink(&former, &alias).unwrap();
    let mut platform = opened(&root);
    let source = source_session(&mut platform, &alias);
    source.edit("// edited".into());
    let mark = platform.shell().trace().last_seq();
    platform
        .execute(&CommandId::literal(COMMAND_BUILD), None)
        .unwrap();
    let confirmation = launch_question(&mut platform);
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&replacement, &alias).unwrap();
    platform.answer_confirmation(&confirmation, true);
    settle(
        &mut platform,
        "the moved module blocks the save",
        Duration::from_secs(10),
        |platform| platform.shell().status().contains("no longer points"),
    );
    assert!(source.status().dirty);
    assert!(!task_started_after(&platform, mark));
    assert_eq!(fs::read_to_string(former).unwrap(), "// former");
    assert_eq!(fs::read_to_string(replacement).unwrap(), "// replacement");
}

#[test]
fn retargeted_symlink_cannot_authorize_writing_the_old_backing_file() {
    for before_consent in [true, false] {
        let (_keep, root) = fixture("test-names");
        let (module, alias) = symlinked_module(&root);
        let replacement = module.with_file_name("new.rs");
        fs::write(&replacement, "pub const fn value() -> u32 { 9 }\n").unwrap();
        let mut platform = opened(&root);
        let source = source_session(&mut platform, &alias);
        source.edit("pub const fn value() -> u32 { 7 }\n".into());
        let retarget = || {
            fs::remove_file(&alias).unwrap();
            std::os::unix::fs::symlink(&replacement, &alias).unwrap();
        };
        if before_consent {
            retarget();
        }
        let mark = platform.shell().trace().last_seq();
        platform
            .execute(&CommandId::literal(COMMAND_BUILD), None)
            .unwrap();
        if !before_consent {
            let confirmation = launch_question(&mut platform);
            retarget();
            platform.answer_confirmation(&confirmation, true);
        }
        settle(
            &mut platform,
            "the retargeted alias is reported",
            Duration::from_secs(10),
            |platform| platform.shell().status().contains("no longer points"),
        );
        assert!(!task_started_after(&platform, mark));
        assert!(source.status().dirty);
        assert_eq!(
            fs::read_to_string(&module).unwrap(),
            "pub fn value() -> u32 { 2 }\n"
        );
        assert_eq!(
            fs::read_to_string(&replacement).unwrap(),
            "pub const fn value() -> u32 { 9 }\n"
        );
        let new_tab = source_session(&mut platform, &alias);
        assert_ne!(source, new_tab);
        let (header, _) = act(&mut platform, COMMAND_BUILD);
        assert!(header.contains("succeeded"), "{header}");
        assert!(source.status().dirty);
        assert_eq!(
            fs::read_to_string(&module).unwrap(),
            "pub fn value() -> u32 { 2 }\n"
        );
    }
}

#[test]
fn build_offers_the_corrected_manifest_when_discovery_on_disk_would_fail() {
    let (_keep, root) = fixture("test-names");
    let manifest = root.join("Cargo.toml");
    let valid = fs::read_to_string(&manifest).unwrap();
    let invalid = "[workspace\n";
    let mut platform = opened(&root);
    let tab = source_session(&mut platform, &manifest);
    tab.edit(invalid.into());
    platform
        .execute(&CommandId::literal(retrowork_editor::COMMAND_SAVE), None)
        .unwrap();
    settle(
        &mut platform,
        "the invalid manifest is saved",
        Duration::from_secs(10),
        |_| !tab.status().dirty,
    );
    assert_eq!(fs::read_to_string(&manifest).unwrap(), invalid);
    tab.edit(valid.as_str().into());

    let build = |platform: &mut Platform| {
        platform
            .execute(&CommandId::literal(COMMAND_BUILD), None)
            .unwrap()
    };
    let mark = platform.shell().trace().last_seq();
    build(&mut platform);
    let question = launch_question(&mut platform);
    assert_eq!(question.question().kind, "save-manifests-before-launch");
    platform.answer_confirmation(&question, false);
    assert!(tab.status().dirty);
    assert_eq!(fs::read_to_string(&manifest).unwrap(), invalid);
    assert!(!task_started_after(&platform, mark));

    build(&mut platform);
    approve_launch(&mut platform, "Cargo.toml");
    settle(
        &mut platform,
        "Build runs using the corrected manifest",
        Duration::from_secs(60),
        |platform| {
            platform
                .shell()
                .trace()
                .since(mark)
                .iter()
                .any(|event| event.kind == "task.finished" && event.detail.contains("succeeded"))
        },
    );
    assert!(task_started_after(&platform, mark));
    assert_eq!(fs::read_to_string(manifest).unwrap(), valid);
}

#[test]
fn llvm_export_publishes_its_totals_and_marks_that_stay_with_their_lines() {
    use retrowork_platform::document_session::SourceEvent;

    const RUN: &str = "projects.action.cargo.coverage";
    let (scratch, root) = fixture("coverage");
    let export = scratch.path().join("report.json");
    let hold = scratch.path().join("report.json.hold");
    let source = scratch.path().join("outside.rs");
    let text = "// source\n".repeat(17);
    fs::write(&source, &text).unwrap();
    let alias = root.join("metrics/src/lib.rs");
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&source, &alias).unwrap();

    // These segments include a first region with column zero and three
    // uncovered lines. The source path is relative to the workspace.
    let counters = serde_json::json!({ "count": 11, "covered": 8 });
    let mut json = serde_json::json!({
        "type": "llvm.coverage.json.export", "version": "2.0.1",
        "data": [{
            "files": [{
                "filename": "metrics/src/lib.rs",
                "segments": [
                    [1,0,1,true,true,false], [1,1,0,false,false,false],
                    [3,1,1,true,true,false], [5,2,0,false,false,false],
                    [7,1,0,true,true,false], [8,13,0,true,true,false],
                    [8,14,0,false,false,false], [9,1,0,true,true,false],
                    [9,2,0,false,false,false], [14,5,1,true,true,false],
                    [14,12,0,false,false,false], [15,5,1,true,true,false],
                    [17,6,0,false,false,false]
                ],
                "summary": { "lines": counters }
            }],
            "totals": { "lines": counters }
        }]
    });
    fs::write(&export, json.to_string()).unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::default())
        .module(IsolatedCargo {
            coverage_export: Some(export.clone()),
            ..IsolatedCargo::default()
        })
        .build();
    open_project(&mut platform, &root);
    let session = source_session(&mut platform, &alias);
    let target = ViewTarget::Document(platform.shell().active_document().unwrap().id);
    let coverage = |platform: &Platform| {
        let Some(ViewContent::ComponentTable(table)) =
            platform.view_content(&ViewId::literal("projects.coverage"))
        else {
            panic!("coverage report was not published");
        };
        table
    };
    let edit = |platform: &mut Platform, contents: &str| {
        platform
            .view_event(&target, SourceEvent::Edited(contents.into()).into())
            .unwrap();
    };
    run_action(&mut platform, RUN, None);
    assert_eq!(coverage(&platform).rows[0].cells[2], "8 / 11");
    assert_eq!(session.gutter_marks().len(), 11);
    assert_eq!(session.gutter_marks()[0].mark.line, 1);

    // The marks move with their lines, an edited line loses its mark, and undo
    // brings it back. The numbers of the report are about the measured text.
    edit(&mut platform, &format!("// new\n{text}"));
    assert_eq!(session.gutter_marks().len(), 11);
    assert_eq!(session.gutter_marks()[0].mark.line, 2);
    edit(&mut platform, &text.replacen("source", "other", 1));
    assert_eq!(session.gutter_marks().len(), 10);
    edit(&mut platform, &text);
    assert_eq!(session.gutter_marks().len(), 11);
    assert_eq!(coverage(&platform).rows[0].cells[3], "Stale");

    // No test runs the lines 7 to 9. The way goes to where they start, and
    // from there around to them again.
    let document = platform.shell().active_document().unwrap().id;
    for (from, command) in [
        (1, "projects.next-uncovered-line"),
        (7, "projects.next-uncovered-line"),
        (7, "projects.previous-uncovered-line"),
        (9, "projects.previous-uncovered-line"),
    ] {
        let caret = TextPoint::new(from, 1);
        platform.shell_mut().set_cursor(document, caret);
        (platform.execute(&CommandId::literal(command), None)).unwrap();
        platform.flush_requests().unwrap();
        let Some(ViewContent::Source(source)) = platform.document_content(document) else {
            panic!("a source");
        };
        let place = source.reveal.map(|reveal| reveal.point);
        assert_eq!(place, Some(TextPoint::new(7, 1)), "{command} from {from}");
    }

    // LLVM counts overlapping locations independently of the gutter. Use
    // distinct file and export counts so mixing either with the other fails.
    json["data"][0]["files"][0]["summary"]["lines"] =
        serde_json::json!({ "count": 12, "covered": 9 });
    json["data"][0]["totals"]["lines"] = serde_json::json!({ "count": 13, "covered": 10 });
    fs::write(&export, json.to_string()).unwrap();
    // Runs the tests and does `meanwhile` before they end.
    let run_with = |platform: &mut Platform, meanwhile: &dyn Fn(&mut Platform)| {
        fs::write(&hold, "").unwrap();
        let mark = platform.shell().trace().last_seq();
        let happens = |platform: &mut Platform, kind: &str| {
            settle(platform, kind, Duration::from_secs(15), |platform| {
                let events = platform.shell().trace().since(mark);
                events.iter().any(|event| event.kind == kind)
            });
        };
        platform.execute(&CommandId::literal(RUN), None).unwrap();
        happens(platform, "task.started");
        meanwhile(platform);
        fs::remove_file(&hold).unwrap();
        happens(platform, "coverage.published");
    };
    // The tools read the file, not what the user types meanwhile.
    run_with(&mut platform, &|platform| {
        edit(platform, &format!("{text}// edit\n"));
        edit(platform, &text);
    });
    let table = coverage(&platform);
    assert_eq!(table.rows[0].cells[1..], ["75.0%", "9 / 12", "Stale"]);
    assert!(
        table.summary.contains("76.9% (10 / 13 lines)"),
        "{}",
        table.summary
    );
    assert_eq!(session.gutter_marks().len(), 11);

    // Nobody knows whether they read a file before or after it was written.
    run_with(&mut platform, &|_| fs::write(&source, &text).unwrap());
    assert_eq!(coverage(&platform).rows[0].cells[3], "Stale");
    assert!(session.gutter_marks().is_empty());

    run_action(&mut platform, RUN, None);
    assert_eq!(
        coverage(&platform).rows[0].cells[1..],
        ["75.0%", "9 / 12", ""]
    );
    assert_eq!(session.gutter_marks().len(), 11);
}

#[test]
fn parallel_test_results_keep_captured_output_and_leave_uncaptured_panics_unattributed() {
    let (_keep, root) = fixture("source-tests");
    let mut platform = opened(&root);
    select_configuration(
        &mut platform,
        COMMAND_SELECT_RUN,
        "Parallel captured".into(),
    );
    let (header, _) = act(&mut platform, COMMAND_RUN);
    assert!(header.contains("failed"), "{header}");
    assert_eq!(
        results(&platform)[2..],
        ["one [failed]", "two [failed]", "three [passed]"]
    );
    for (test, reason) in [
        ("one", "first parallel panic"),
        ("two", "second parallel panic"),
    ] {
        let row = result(&platform, test);
        assert_eq!(row.detail.as_deref(), Some(reason));
        select_test(&mut platform, ViewEvent::TreeActivate(row.id)).unwrap();
        let document = platform.shell().active_document().unwrap();
        assert!(document.resource.ends_with("tests/parallel.rs"));
        let printed = format!("captured output from {reason}");
        assert!(test_output(&platform).contains(&printed), "{printed}");
    }

    select_configuration(&mut platform, COMMAND_SELECT_RUN, "Parallel output".into());
    let (header, raw) = act(&mut platform, COMMAND_RUN);
    assert!(header.contains("failed"), "{header}");
    // What the tests print hides some of their results, and all of it is beside
    // the list.
    let suite = result(&platform, "parallel").display_label();
    let reported = "the suite reported 2 failed, 1 passed; ";
    assert!(
        suite.contains(reported) && suite.ends_with("[failed]"),
        "{suite}"
    );
    assert_eq!(test_output(&platform), raw);
    for part in [
        "first parallel panic",
        "second parallel panic",
        "starting first parallel panic",
        "starting second parallel panic",
        "fragment from",
        "test result: FAILED. 1 passed; 2 failed",
    ] {
        assert!(
            raw.iter().any(|line| line.contains(part)),
            "{part}: {raw:#?}"
        );
    }
}
