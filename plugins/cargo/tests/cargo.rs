//! Cargo support against real `cargo` on copies of the fixture projects in
//! `fixtures/projects`. The fixtures use only local dependencies, so nothing is
//! downloaded; Cargo runs offline.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_cargo::CargoProvider;
use retrowork_platform::{
    ActivationContext, ActivationError, CommandId, Dependency, Module, ModuleManifest, Platform,
    ViewContent, ViewEvent, ViewId, ViewTarget,
    task::{Captured, OutputLine, ProcessSpec},
};
use retrowork_projects::{
    ActionId, BuildConfiguration, COMMAND_BUILD, COMMAND_RERUN_FAILED, COMMAND_RERUN_TESTS,
    COMMAND_RUN, COMMAND_SELECT_BUILD, COMMAND_SELECT_RUN, COMMAND_STOP, COMMAND_TEST,
    Interpretation, Project, ProjectProvider, ProjectRegistry, ProjectWorkspace, ProjectsModule,
    Request, Scope, SettingField, Severity, TargetKind, VIEW_CONFIGURATIONS, VIEW_OUTPUT,
    VIEW_TESTS, VIEW_TREE,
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
    "CARGO_LLVM_COV_TARGET_DIR",
];

fn isolate(mut spec: ProcessSpec) -> ProcessSpec {
    spec.env_remove
        .extend(ISOLATED.iter().map(|name| (*name).to_owned()));
    spec.env.insert("CARGO_NET_OFFLINE".into(), "true".into());
    spec
}

/// The real provider, with the test's environment isolation added.
struct Isolated(CargoProvider);

impl ProjectProvider for Isolated {
    fn actions(&self) -> &'static [retrowork_projects::ActionDefinition] {
        retrowork_projects::STANDARD_ACTIONS
    }
    fn id(&self) -> &'static str {
        self.0.id()
    }
    fn name(&self) -> &'static str {
        self.0.name()
    }
    fn detect(&self, directory: &Path) -> bool {
        self.0.detect(directory)
    }
    fn discovery(&self, directory: &Path) -> ProcessSpec {
        isolate(self.0.discovery(directory))
    }
    fn parse_discovery(&self, directory: &Path, output: &Captured) -> Result<Project, String> {
        self.0.parse_discovery(directory, output)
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
    fn interpret(&self, project: &Project, line: &OutputLine) -> Vec<Interpretation> {
        self.0.interpret(project, line)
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
        query: &mut dyn FnMut(&ProcessSpec) -> Result<Captured, String>,
    ) -> Result<serde_json::Value, String> {
        self.0
            .configuration_facts(project, &mut |spec| query(&isolate(spec.clone())))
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

struct IsolatedCargo;

impl Module for IsolatedCargo {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.cargo", "Cargo under test", Version::new(1, 0, 0))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }
    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.require_service::<ProjectRegistry>()?
            .register(cx, Arc::new(Isolated(CargoProvider)))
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
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(ProjectsModule::default())
        .module(IsolatedCargo)
        .build();
    platform
        .view_event(
            &ViewTarget::View(ViewId::literal(VIEW_TREE)),
            ViewEvent::InputSubmitted(directory.display().to_string()),
        )
        .unwrap();
    settle(
        &mut platform,
        "cargo metadata finishes",
        Duration::from_secs(60),
        |platform| workspace(platform).project().is_some(),
    );
    platform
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
    platform
        .execute(&CommandId::new(command).unwrap(), None)
        .unwrap();
    settle(
        platform,
        "cargo finishes",
        Duration::from_secs(180),
        |platform| !workspace(platform).is_running(),
    );
    match platform.view_content(&ViewId::literal(VIEW_OUTPUT)) {
        Some(ViewContent::Text(text)) => (
            text.header.unwrap().text,
            text.lines.iter().map(|line| line.text.clone()).collect(),
        ),
        other => panic!("not text: {other:?}"),
    }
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
            "app: bin app",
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
            "> CARGO_NET_OFFLINE=true cargo build --profile=dev --message-format=json --color never"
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

fn choose(platform: &mut Platform, item: &str) {
    configure(platform, ViewEvent::TreeActivate(item.into())).unwrap();
}

fn type_into(platform: &mut Platform, item: &str, text: &str) -> Result<(), String> {
    configure(platform, ViewEvent::TreeSelect(item.into()))?;
    configure(platform, ViewEvent::InputSubmitted(text.into()))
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
    let shown = labels(&platform, VIEW_CONFIGURATIONS);
    for label in [
        "Debug (active)",
        "Release",
        "Profile: dev  [shared]",
        "(x) dev",
        "( ) profiling",
        "Features: (none)  [shared]",
        "[ ] checks/fixed",
        "[ ] All features  [shared]",
        "Target triple: (none)  [shared]",
        "Environment on this machine: (none)  [this machine]",
        "(x) Selected target in Projects (default)",
    ] {
        assert!(shown.contains(&label.to_owned()), "{label}: {shown:#?}");
    }

    // Release with the feature that fixes `checks` makes its tests pass.
    select_configuration(&mut platform, COMMAND_SELECT_BUILD, "Release".into());
    choose(&mut platform, "b/Release/set/features/0");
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
            "> CARGO_NET_OFFLINE=true cargo test -p checks --release --features=checks/fixed --offline --message-format=json --color never"
        ]
    );
    let config = fs::read_to_string(root.join(".retrowork/project.toml")).unwrap();
    assert!(config.contains("features = [\"checks/fixed\"]"), "{config}");

    // A custom profile from the workspace manifest and the host's target triple.
    choose(&mut platform, "b/Debug/set/profile/2");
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
            "> CARGO_NET_OFFLINE=true cargo build -p checks --profile=profiling --target={} --message-format=json --color never",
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
    type_into(&mut platform, "r-new", "slow with arguments").unwrap();
    type_into(
        &mut platform,
        "r/slow with arguments/arguments",
        r#"--greeting "two words""#,
    )
    .unwrap();
    type_into(&mut platform, "r/slow with arguments/directory", "slow").unwrap();
    type_into(
        &mut platform,
        "r/slow with arguments/local-env",
        "SLOW_GREETING=secret",
    )
    .unwrap();
    choose(&mut platform, "r/slow with arguments/build/1");
    // Cargo refuses features of packages the launched one does not use.
    choose(&mut platform, "b/Release/set/features/0");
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
                "> cd {} && CARGO_NET_OFFLINE=true SLOW_GREETING=<value on this machine> cargo run -p slow --bin slow --release --offline --message-format=json --color never --manifest-path={} -- --greeting 'two words'",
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

/// The id of the first node of a tree view whose label starts with `prefix`.
fn node(platform: &Platform, view: &str, prefix: &str) -> String {
    fn walk<'a>(
        nodes: &'a [retrowork_platform::TreeNode],
        prefix: &str,
    ) -> Option<&'a retrowork_platform::TreeNode> {
        nodes.iter().find_map(|node| {
            if node.label.starts_with(prefix) {
                Some(node)
            } else {
                walk(&node.children, prefix)
            }
        })
    }
    let Some(ViewContent::Tree(tree)) = platform.view_content(&ViewId::new(view).unwrap()) else {
        panic!("{view} is not a tree");
    };
    walk(&tree.roots, prefix)
        .unwrap_or_else(|| panic!("no `{prefix}` in {view}"))
        .id
        .clone()
}

fn rerun(platform: &mut Platform, command: &str) -> Vec<String> {
    platform
        .execute(&CommandId::new(command).unwrap(), None)
        .unwrap();
    settle(
        platform,
        "the rerun finishes",
        Duration::from_secs(180),
        |platform| !workspace(platform).is_running(),
    );
    labels(platform, VIEW_TESTS)
}

#[test]
fn test_results_list_each_test_with_output_place_and_rerun() {
    let (_keep, root) = fixture("workspace");
    let mut platform = opened(&root);
    select(&mut platform, "unit:checks");
    let (header, _) = act(&mut platform, COMMAND_TEST);
    assert!(header.starts_with("Test checks: failed"), "{header}");
    let results = labels(&platform, VIEW_TESTS);
    assert_eq!(
        results[..3],
        [
            "Test checks: failed (exit code 101); 1 passed, 1 failed, 0 ignored",
            "cargo test -p checks --profile=dev --message-format=json --color never",
            "unittests src/lib.rs (checks): 1 passed, 1 failed, 0 ignored",
        ],
        "{results:#?}"
    );
    for line in [
        "passed  tests::answer_is_positive",
        "FAILED  tests::answer_is_forty_two  checks/src/lib.rs:14:9",
        "assertion `left == right` failed",
    ] {
        assert!(results.contains(&line.to_owned()), "{line}: {results:#?}");
    }

    // The failure opens its source at the reported place; a passed test has none.
    let failed = node(&platform, VIEW_TESTS, "FAILED");
    select_test(&mut platform, ViewEvent::TreeActivate(failed)).unwrap();
    let source = root.join("checks/src/lib.rs").display().to_string();
    assert!(
        platform
            .shell()
            .documents()
            .iter()
            .any(|document| document.resource == source)
    );
    let passed = node(&platform, VIEW_TESTS, "passed");
    let error = select_test(&mut platform, ViewEvent::TreeActivate(passed)).unwrap_err();
    assert!(error.contains("names no source location"), "{error}");

    // Reruns stay in the package although another one is selected now, and
    // run only the failure's target.
    select(&mut platform, "unit:app");
    let results = rerun(&mut platform, COMMAND_RERUN_FAILED);
    assert_eq!(
        results[1],
        "cargo test -p checks --lib --profile=dev --message-format=json --color never -- tests::answer_is_forty_two --exact"
    );
    assert!(
        results[0].starts_with("Test lib checks: failed (exit code 101); 0 passed, 1 failed"),
        "{results:#?}"
    );
    let suite = node(&platform, VIEW_TESTS, "unittests");
    select_test(&mut platform, ViewEvent::TreeSelect(suite)).unwrap();
    let results = rerun(&mut platform, COMMAND_RERUN_TESTS);
    assert_eq!(
        results[1],
        "cargo test -p checks --lib --profile=dev --message-format=json --color never -- tests::answer_is_forty_two --exact"
    );

    // With the feature that fixes it, the whole package passes.
    select(&mut platform, "unit:checks");
    choose(&mut platform, "b/Debug/set/features/0");
    let results = rerun(&mut platform, COMMAND_TEST);
    assert!(
        results[0].starts_with("Test checks: succeeded; 2 passed, 0 failed, 0 ignored"),
        "{results:#?}"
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
        |platform| labels(platform, VIEW_TESTS).contains(&"passed  finishes_quickly".to_owned()),
    );
    let (header, _) = act(&mut platform, COMMAND_STOP);
    assert!(header.starts_with("Test test waits: cancelled"), "{header}");
    let results = labels(&platform, VIEW_TESTS);
    assert_eq!(
        results[0],
        "Test test waits: stopped; 1 passed, 0 failed, 0 ignored"
    );
    assert_eq!(
        results[2],
        "tests/waits.rs (waits): 1 passed, 0 failed, 0 ignored (2 announced, 1 finished)"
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
    platform
        .execute(&CommandId::literal(COMMAND_TEST), Some(&both))
        .unwrap();
    settle(
        &mut platform,
        "the tests finish",
        Duration::from_secs(180),
        |platform| !workspace(platform).is_running(),
    );
    let results = labels(&platform, VIEW_TESTS);
    assert!(
        results[0].starts_with("Test checks: failed (exit code 101); 1 passed, 1 failed"),
        "{results:#?}"
    );

    let results = rerun(&mut platform, COMMAND_RERUN_FAILED);
    assert_eq!(
        results[1],
        "cargo test -p checks --lib --profile=dev --message-format=json --color never -- --exact tests::answer_is_forty_two"
    );
    assert!(
        results[0].starts_with("Test lib checks: failed (exit code 101); 0 passed, 1 failed"),
        "{results:#?}"
    );
    assert!(
        results.contains(&"FAILED  tests::answer_is_forty_two  checks/src/lib.rs:14:9".to_owned())
    );
    assert!(
        !results
            .iter()
            .any(|line| line.contains("tests::answer_is_positive")),
        "the passed test ran again: {results:#?}"
    );
}

#[test]
fn reruns_run_only_the_chosen_target_or_explain_why_they_cannot() {
    let (_keep, root) = fixture("test-names");
    let mut platform = opened(&root);
    let (header, _) = act(&mut platform, COMMAND_TEST);
    assert!(header.starts_with("Test test-names: failed"), "{header}");
    let results = labels(&platform, VIEW_TESTS);
    for suite in [
        "tests/first.rs (first): 1 passed",
        "tests/second.rs (second): 1 passed",
        "tests/checks.rs (checks): 0 passed, 1 failed",
    ] {
        assert!(
            results.iter().any(|line| line.starts_with(suite)),
            "{suite}: {results:#?}"
        );
    }

    // beta's `smoke` printed lines that look like the harness's own: they
    // stay its output and add no test or suite.
    for line in [
        "---- phantom stdout ----",
        "failures:",
        "test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
        "     Running tests/fake.rs (target/debug/deps/fake-1)",
    ] {
        assert!(results.contains(&line.to_owned()), "{line}: {results:#?}");
    }
    assert!(
        results.contains(&"tests/checks.rs (checks): 0 passed, 1 failed, 0 ignored (output of smoke has lines that look like harness output, kept as output)".to_owned()),
        "{results:#?}"
    );
    assert!(
        !results
            .iter()
            .any(|line| line.contains("phantom  ") || line.contains("(fake)"))
    );

    // `smoke` of one of alpha's targets reruns there alone.
    let second = node(&platform, VIEW_TESTS, "tests/second.rs");
    let index = second.strip_prefix("suite:").unwrap();
    select_test(
        &mut platform,
        ViewEvent::TreeSelect(format!("test:{index}:0")),
    )
    .unwrap();
    let results = rerun(&mut platform, COMMAND_RERUN_TESTS);
    assert_eq!(
        results[1],
        "cargo test -p alpha --test second --profile=dev --message-format=json --color never -- smoke --exact"
    );
    let suites: Vec<&String> = results
        .iter()
        .filter(|line| line.contains(": ") && line.contains(" passed, "))
        .collect();
    assert_eq!(
        suites,
        [
            "Test test second: succeeded; 1 passed, 0 failed, 0 ignored",
            "tests/second.rs (second): 1 passed, 0 failed, 0 ignored",
        ],
        "{results:#?}"
    );

    // beta's failing `smoke` cannot be told apart from alpha's
    // `tests/checks.rs`, and the failed run may have skipped suites, so the
    // name alone could run other `smoke` tests too.
    let (header, _) = act(&mut platform, COMMAND_TEST);
    assert!(header.starts_with("Test test-names: failed"), "{header}");
    let before = labels(&platform, VIEW_TESTS);
    let error = platform
        .execute(&CommandId::literal(COMMAND_RERUN_FAILED), None)
        .unwrap_err();
    assert!(
        error.to_string().contains(
            "cannot rerun only the chosen tests: the run did not finish every suite, so smoke could also run in a suite that reported nothing"
        ),
        "{error}"
    );
    assert!(!workspace(&platform).is_running());
    assert_eq!(labels(&platform, VIEW_TESTS), before);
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
            "[[build]]\nname = \"Odd\"\n[[run]]\nname = \"Gone\"\nunit = \"app\"\ntarget = \"bin:gone\"\n",
            "run configuration `Gone`: the project has no target `bin:gone` in `app`",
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
    fs::write(&config, format!("{valid}{}", invalid[0].0)).unwrap();
    let (header, lines) = act(&mut platform, COMMAND_BUILD);
    assert!(header.contains("succeeded"), "{header}");
    assert!(lines[0].contains(invalid[0].1), "{lines:#?}");
    assert_eq!(lines[1], "Configuration: Debug");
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
    type_into(&mut platform, "r-new", "files in data").unwrap();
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
        r#"--config=target."{host}".runner=["env","-C","{}"]"#,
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
            "--message-format=json",
            "--color",
            "never",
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
    fs::write(
        &config,
        format!("{valid}[[build]]\nname = \"Debug\"\nprofile = \"dev\"\ncargo-arguments = [\"--profile=missing\"]\n"),
    )
    .unwrap();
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
        "> CARGO_NET_OFFLINE=true cargo build --profile=dev --message-format=json --color never"
    );
    assert!(header.contains("succeeded"), "{header}");
    let kinds: Vec<String> = (platform.shell().trace().since(mark).into_iter())
        .map(|event| event.kind)
        .filter(|kind| kind == "configuration.invalid" || kind == "task.started")
        .collect();
    assert_eq!(kinds, ["configuration.invalid", "task.started"]);
    // The dialog refuses the same argument without running anything.
    fs::write(&config, &valid).unwrap();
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
