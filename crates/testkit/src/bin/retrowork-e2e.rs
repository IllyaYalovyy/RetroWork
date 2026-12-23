//! End-to-end runner: drives the real demo executable in a real window.
//!
//! Exit status: 0 when every scenario passed and every negative control was
//! detected; 1 when a scenario failed or a negative control went undetected;
//! 2 when the environment cannot run UI tests (the message says what is
//! missing). It never reports success for something it did not run.

use std::{
    collections::BTreeSet,
    env, fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use retrowork_testkit::{
    driver::{Outcome, Ui, UiDriver},
    e2e::{App, InputBackend, Setup, USER_SETTINGS, XServer, copy_dir},
    sabotage::{Fault, Sabotage},
    scenarios::{
        self, BOTTOM_OUTPUT, BOTTOM_STATISTICS, SCENARIOS, SOURCE_API, SOURCE_AUTH, Scenario,
        TAB_API, TAB_AUTH,
    },
};
use serde::Serialize;

#[path = "retrowork-e2e/everyday.rs"]
mod everyday;
#[path = "retrowork-e2e/packaging.rs"]
mod packaging;

const USAGE: &str = "\
Drives the RetroWork demo executable through its real window.

Usage: retrowork-e2e [OPTIONS]

Options:
  --input <xtest|injected>   How input is delivered [default: xtest]
                             xtest:    X server events (operating-system input)
                             injected: events handed to the window in-process
  --only <SCENARIO>          Run one scenario and its native negative controls
  --artifacts <DIR>          Where evidence is written [default: target/e2e]
  --packages <DIR>           Packages the application loads [default: ./packages]
  --fixtures <DIR>           Projects each instance can open as fixtures/<name>
                             [default: ./fixtures/projects]
  --skip-negative-controls   Do not run the checks that broken input is detected
  --list                     List scenarios and exit
  -h, --help                 Print this help

Environment:
  RETROWORK_E2E_DISPLAY      Use this X display instead of starting a nested Xwayland
";

struct Args {
    input: InputBackend,
    only: Option<String>,
    artifacts: Option<PathBuf>,
    packages: PathBuf,
    fixtures: PathBuf,
    negative_controls: bool,
}

#[derive(Serialize)]
struct Report {
    schema: u32,
    tier: &'static str,
    /// `xtest` (operating-system input) or `injected`.
    input: &'static str,
    operating_system_input: bool,
    display_kind: &'static str,
    display: String,
    /// The GPU adapter the application's window reported, or `unknown: …`.
    renderer: String,
    application: String,
    started_unix_seconds: u64,
    duration_ms: u128,
    passed: bool,
    scenarios: Vec<ScenarioReport>,
    negative_controls: Vec<ControlReport>,
    /// Present for full runs only.
    control_coverage: Option<CoverageReport>,
}

#[derive(Serialize)]
struct ScenarioReport {
    name: String,
    proves: String,
    status: &'static str,
    duration_ms: u128,
    error: Option<String>,
    /// Files in `<artifacts>/<name>/`.
    evidence: Vec<String>,
}

#[derive(Serialize)]
struct ControlReport {
    name: &'static str,
    fault: String,
    scenario: &'static str,
    /// Whether the scenario failed, as it must.
    detected: bool,
    failure: Option<String>,
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => return ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("retrowork-e2e: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(message) => {
            eprintln!("retrowork-e2e: UI tests cannot run here: {message}");
            ExitCode::from(2)
        }
    }
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut args = Args {
        input: InputBackend::XTest,
        only: None,
        artifacts: None,
        packages: PathBuf::from("packages"),
        fixtures: PathBuf::from("fixtures/projects"),
        negative_controls: true,
    };
    let mut raw = std::env::args().skip(1);
    while let Some(arg) = raw.next() {
        let mut value = |name: &str| raw.next().ok_or_else(|| format!("`{name}` needs a value"));
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(None);
            }
            "--list" => {
                for scenario in SCENARIOS {
                    println!("{:<44} {}", scenario.name, scenario.proves);
                }
                println!("{:<44} {}", PERSISTENCE, PERSISTENCE_PROVES);
                println!("{:<44} {}", RECOVERY, RECOVERY_PROVES);
                println!("{:<44} {}", EDIT_RECOVERY, EDIT_RECOVERY_PROVES);
                println!("{:<44} {}", SESSION, SESSION_PROVES);
                return Ok(None);
            }
            "--input" => {
                args.input = match value("--input")?.as_str() {
                    "xtest" => InputBackend::XTest,
                    "injected" => InputBackend::Injected,
                    other => return Err(format!("unknown input backend `{other}`")),
                }
            }
            "--only" => args.only = Some(value("--only")?),
            "--artifacts" => args.artifacts = Some(value("--artifacts")?.into()),
            "--packages" => args.packages = value("--packages")?.into(),
            "--fixtures" => args.fixtures = value("--fixtures")?.into(),
            "--skip-negative-controls" => args.negative_controls = false,
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    if let Some(only) = &args.only
        && scenarios::find(only).is_none()
        && only != PERSISTENCE
        && only != RECOVERY
        && only != EDIT_RECOVERY
        && only != SESSION
    {
        return Err(format!("no scenario `{only}`; see --list"));
    }
    Ok(Some(args))
}

fn io<T>(result: std::io::Result<T>, what: &str) -> Outcome<T> {
    result.map_err(|error| format!("{what}: {error}"))
}

/// Runs everything. `Ok(passed)`; `Err` means the environment is unusable.
fn run(args: Args) -> Outcome<bool> {
    let binaries = io(std::env::current_exe(), "cannot locate this executable")?
        .parent()
        .map(Path::to_owned)
        .ok_or("this executable has no parent directory")?;
    let demo = binaries.join("retrowork");
    for needed in [&demo, &binaries.join("retrowork-plugin-sample")] {
        if !needed.is_file() {
            return Err(format!(
                "{} is not built. Run `cargo build -p retrowork-demo -p retrowork-plugin-sample` first.",
                needed.display()
            ));
        }
    }
    let fixtures = io(
        fs::canonicalize(&args.fixtures),
        &format!("fixtures directory {}", args.fixtures.display()),
    )?;
    let packages = io(
        fs::canonicalize(&args.packages),
        &format!("packages directory {}", args.packages.display()),
    )?;
    let artifacts = args
        .artifacts
        .clone()
        .unwrap_or_else(|| binaries.join("../e2e"));
    if artifacts.exists() {
        io(fs::remove_dir_all(&artifacts), "cannot clear old evidence")?;
    }
    io(
        fs::create_dir_all(&artifacts),
        "cannot create the evidence directory",
    )?;
    let artifacts = io(fs::canonicalize(&artifacts), "evidence directory")?;

    let sockets = std::env::temp_dir().join(format!("retrowork-e2e-{}", std::process::id()));
    let _ = fs::remove_dir_all(&sockets);
    io(
        fs::create_dir(&sockets),
        "cannot create the socket directory",
    )?;
    io(
        fs::set_permissions(&sockets, fs::Permissions::from_mode(0o700)),
        "cannot protect the socket directory",
    )?;

    let server = XServer::start(&artifacts)?;
    let setup = Setup {
        demo,
        packages,
        input: args.input,
        sockets: sockets.clone(),
        fixtures,
    };
    println!(
        "retrowork-e2e: {} on {} X display {}, input: {}",
        setup.demo.display(),
        server.kind,
        server.display,
        setup.input.name()
    );
    let renderer = {
        let directory = artifacts.join("renderer-probe");
        let mut app = App::launch(&server, &setup, &directory.join("state"), &directory, "app")?;
        app.renderer()
    };
    println!("retrowork-e2e: renderer: {renderer}");

    let started = Instant::now();
    let wanted = |name: &str| args.only.as_deref().is_none_or(|only| only == name);
    let mut reports = Vec::new();
    let mut coverage = Coverage::default();
    for scenario in SCENARIOS.iter().filter(|scenario| wanted(scenario.name)) {
        // Only what a passing scenario operated counts as exercised.
        let mut seen = Coverage::default();
        let report = if scenario.name == scenarios::INSTALLED_APP {
            packaging::run(&server, &setup, &artifacts, scenario, &mut seen)
        } else if scenario.name == scenarios::SOURCE_FILES {
            run_source_files(&server, &setup, &artifacts, scenario, &mut seen)
        } else if scenario.name == scenarios::EVERYDAY_RUST {
            everyday::run(&server, &setup, &artifacts, scenario, &mut seen)
        } else if scenario.name == scenarios::TOOLBAR_TARGETS {
            run_toolbar(&server, &setup, &artifacts, scenario, &mut seen)
        } else {
            run_shared(&server, &setup, &artifacts, scenario, &mut seen)
        };
        coverage.merge(seen, report.status == "passed");
        reports.push(report);
    }
    if wanted(PERSISTENCE) {
        let mut seen = Coverage::default();
        let report = run_persistence(&server, &setup, &artifacts, &mut seen);
        coverage.merge(seen, report.status == "passed");
        reports.push(report);
    }
    if wanted(RECOVERY) {
        let mut seen = Coverage::default();
        let report = run_recovery(&server, &setup, &artifacts, &mut seen);
        coverage.merge(seen, report.status == "passed");
        reports.push(report);
    }
    if wanted(EDIT_RECOVERY) {
        let mut seen = Coverage::default();
        let report = run_edit_recovery(&server, &setup, &artifacts, &mut seen);
        coverage.merge(seen, report.status == "passed");
        reports.push(report);
    }
    if wanted(SESSION) {
        let mut seen = Coverage::default();
        let report = run_session(&server, &setup, &artifacts, &mut seen);
        coverage.merge(seen, report.status == "passed");
        reports.push(report);
    }
    // The gate is about the whole suite; a partial run cannot satisfy it.
    let control_coverage = args.only.is_none().then(|| coverage.report());
    let controls = if args.negative_controls {
        run_negative_controls(&server, &setup, &artifacts, args.only.as_deref())
    } else {
        Vec::new()
    };
    if let Some(installation) = reports
        .iter_mut()
        .find(|report| report.name == scenarios::INSTALLED_APP && report.status == "passed")
    {
        match packaging::remove(&setup, &artifacts.join(scenarios::INSTALLED_APP)) {
            Ok(()) => installation
                .evidence
                .push("uninstall-retry.json".to_owned()),
            Err(error) => {
                installation.status = "failed";
                installation.error = Some(error);
            }
        }
    }
    let _ = fs::remove_dir_all(&sockets);

    let passed = !reports.is_empty()
        && reports.iter().all(|report| report.status == "passed")
        && controls.iter().all(|control| control.detected)
        && control_coverage
            .as_ref()
            .is_none_or(|coverage| coverage.controls > 0 && coverage.missing.is_empty());
    let mut report = Report {
        schema: 1,
        tier: "rendered-window-e2e",
        input: setup.input.name(),
        operating_system_input: setup.input == InputBackend::XTest,
        display_kind: server.kind,
        display: server.display.clone(),
        renderer,
        application: setup.demo.display().to_string(),
        started_unix_seconds: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |now| now.as_secs()),
        duration_ms: started.elapsed().as_millis(),
        passed,
        scenarios: reports,
        negative_controls: controls,
        control_coverage,
    };
    if let Some(name) = &args.only {
        let evidence = serde_json::to_value(&report).map_err(|error| error.to_string())?;
        if let Err(error) = retrowork_testkit::evidence::check_focused(&artifacts, &evidence, name)
        {
            eprintln!("Incomplete focused evidence: {error}");
            report.passed = false;
        }
    }
    let report_path = artifacts.join("report.json");
    io(
        fs::write(
            &report_path,
            serde_json::to_vec_pretty(&report).map_err(|error| error.to_string())?,
        ),
        "cannot write the report",
    )?;

    let failed = report
        .scenarios
        .iter()
        .filter(|scenario| scenario.status != "passed")
        .count();
    let undetected = report
        .negative_controls
        .iter()
        .filter(|control| !control.detected)
        .count();
    if let Some(coverage) = &report.control_coverage {
        println!(
            "retrowork-e2e: contributed controls operated through the UI: {} of {}",
            coverage.exercised, coverage.controls
        );
        for control in &coverage.missing {
            println!(
                "  NOT EXERCISED {control}: add it to a scenario in crates/testkit/src/scenarios.rs"
            );
        }
    }
    println!(
        "retrowork-e2e: {} scenarios, {failed} failed; {} negative controls, {undetected} undetected; report: {}",
        report.scenarios.len(),
        report.negative_controls.len(),
        report_path.display()
    );
    Ok(report.passed)
}

/// Which contributed controls exist and which the scenarios operated.
#[derive(Default)]
struct Coverage {
    inventory: BTreeSet<String>,
    exercised: BTreeSet<String>,
}

#[derive(Serialize)]
struct CoverageReport {
    /// Menu items, toolbar buttons, dock tabs and shortcuts the application's
    /// modules contributed.
    controls: usize,
    /// How many of them a passing scenario operated through the real UI.
    exercised: usize,
    missing: Vec<String>,
}

impl Coverage {
    fn merge(&mut self, other: Coverage, count_exercised: bool) {
        self.inventory.extend(other.inventory);
        if count_exercised {
            self.exercised.extend(other.exercised);
        }
    }

    fn report(&self) -> CoverageReport {
        CoverageReport {
            controls: self.inventory.len(),
            exercised: self.inventory.intersection(&self.exercised).count(),
            missing: self
                .inventory
                .difference(&self.exercised)
                .cloned()
                .collect(),
        }
    }
}

/// Saves the last frame's elements and the event trace next to the
/// screenshots, and notes which controls the trace shows were operated.
fn save_state(
    app: &mut App<'_>,
    directory: &Path,
    tag: &str,
    evidence: &mut Vec<String>,
    coverage: &mut Coverage,
) {
    if let Ok(snapshot) = app.snapshot()
        && let Ok(json) = serde_json::to_vec_pretty(&snapshot)
        && fs::write(directory.join(format!("{tag}.snapshot.json")), json).is_ok()
    {
        evidence.push(format!("{tag}.snapshot.json"));
    }
    if let Ok(trace) = app.trace_since(0) {
        coverage.exercised.extend(
            trace
                .iter()
                .filter(|event| event.kind == "ui.activate")
                .map(|event| event.detail.clone()),
        );
        if let Ok(json) = serde_json::to_vec_pretty(&trace)
            && fs::write(directory.join(format!("{tag}.trace.json")), json).is_ok()
        {
            evidence.push(format!("{tag}.trace.json"));
        }
    }
    if let Ok(controls) = app.inventory() {
        coverage.inventory.extend(controls);
    }
}

fn finish(
    name: &str,
    proves: &str,
    started: Instant,
    outcome: Outcome,
    mut evidence: Vec<String>,
    directory: &Path,
) -> ScenarioReport {
    for log in [
        "app.stderr.log",
        "first.stderr.log",
        "second.stderr.log",
        "first.exit-report.json",
        "second.exit-report.json",
    ] {
        if directory.join(log).is_file() && !evidence.iter().any(|kept| kept == log) {
            evidence.push(log.to_owned());
        }
    }
    let duration = started.elapsed();
    match &outcome {
        Ok(()) => println!("  PASS {name} ({duration:.1?})"),
        Err(error) => println!("  FAIL {name} ({duration:.1?})\n       {error}"),
    }
    ScenarioReport {
        name: name.to_owned(),
        proves: proves.to_owned(),
        status: if outcome.is_ok() { "passed" } else { "failed" },
        duration_ms: duration.as_millis(),
        error: outcome.err(),
        evidence,
    }
}

/// Prepares a Git-backed fixture with a lockfile and a private Cargo checkout.
fn seed_dependency_checkout(setup: &Setup, directory: &Path) -> Outcome<PathBuf> {
    let fixtures = directory.join("fixtures");
    copy_dir(&setup.fixtures, &fixtures)?;
    let private = setup
        .sockets
        .join(directory.file_name().ok_or("missing scenario name")?);
    io(fs::create_dir(&private), "make private dependency folder")?;
    let workspace = fixtures.join("dependencies");
    let repo = private.join("vendor");
    let vendor = workspace.join("vendor");
    let package = repo.join("package");
    copy_dir(&vendor, &package)?;
    // The checkout also contains a source file outside the dependency's package.
    let shared = repo.join("shared");
    io(fs::create_dir(&shared), "create shared module directory")?;
    io(
        fs::write(
            shared.join("checkout-note.rs"),
            "// Shared checkout source\n",
        ),
        "create a source file outside the Git package",
    )?;
    io(
        fs::remove_dir_all(vendor),
        "remove the in-workspace copy of the dependency",
    )?;
    for args in [
        &["init", "-q"][..],
        &["add", "package", "shared"],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "Seed dependency",
        ],
    ] {
        scenarios::git_fixture(&repo, args)?;
    }
    let support = workspace.join("support/Cargo.toml");
    let manifest = io(fs::read_to_string(&support), "read dependency manifest")?;
    io(
        fs::write(
            support,
            manifest.replace(
                "path = \"../vendor\"",
                &format!("git = \"file://{}\"", repo.display()),
            ),
        ),
        "point workspace at its private Git dependency",
    )?;
    let wide = private.join("wide");
    let mut manifest = String::from("\n[dependencies]\n");
    for index in 0..33 {
        let name = format!("wide-{index:02}");
        let package = wide.join(&name);
        io(
            fs::create_dir_all(package.join("src")),
            "create paging fixture",
        )?;
        io(
            fs::write(
                package.join("Cargo.toml"),
                format!("[package]\nname = {name:?}\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            ),
            "write paging fixture manifest",
        )?;
        io(
            fs::write(package.join("src/lib.rs"), ""),
            "write paging fixture source",
        )?;
        manifest.push_str(&format!(
            "{name} = {{ path = {:?} }}\n",
            package.display().to_string()
        ));
    }
    let nondefault = workspace.join("nondefault/Cargo.toml");
    let original = io(fs::read_to_string(&nondefault), "read nondefault manifest")?;
    io(
        fs::write(nondefault, original + &manifest),
        "add paging fixture dependencies",
    )?;
    let cache = private.join("cargo");
    let output = io(
        std::process::Command::new("cargo")
            .args(["generate-lockfile", "--color", "never"])
            .current_dir(workspace)
            .env("CARGO_HOME", &cache)
            .env("CARGO_NET_OFFLINE", "false")
            .output(),
        "seed the local Git checkout",
    )?;
    if !output.status.success() {
        return Err(format!(
            "cargo generate-lockfile: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    io(
        fs::rename(cache.join("git"), cache.join("pending-git")),
        "hide the Git cache for offline discovery",
    )?;
    io(
        fs::create_dir(cache.join("git")),
        "prepare an empty Git cache",
    )?;
    io(
        std::os::unix::fs::symlink(&cache, directory.join("dependency-cache")),
        "link the private cache for the scenario",
    )?;
    Ok(cache)
}

/// Seeds an offline replacement source with two later releases held aside.
fn seed_dependency_changes(directory: &Path, workspace: &Path) -> Outcome {
    fn write(path: &Path, contents: &str) -> Outcome {
        io(
            fs::create_dir_all(path.parent().expect("fixture file parent")),
            "create fixture folder",
        )?;
        io(fs::write(path, contents), "write dependency fixture")
    }
    write(
        &workspace.join(".retrowork/project.toml"),
        "version = 1\nname = \"dependency-edit\"\nprovider = \"cargo\"\n",
    )?;
    write(
        &workspace.join("Cargo.toml"),
        "[workspace]\nmembers = [\"member\", \"sibling\"]\nresolver = \"3\"\n",
    )?;
    write(
        &workspace.join("member/Cargo.toml"),
        "[package]\nname = \"member\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )?;
    write(&workspace.join("member/src/lib.rs"), "")?;
    let sibling = workspace.join("sibling/Cargo.toml");
    write(
        &sibling,
        "[package]\nname = \"sibling\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )?;
    write(&workspace.join("sibling/src/lib.rs"), "")?;
    io(
        fs::hard_link(sibling, workspace.join("member/src/sibling-draft.toml")),
        "link the sibling manifest under another path",
    )?;
    write(
        &workspace.join(".cargo/config.toml"),
        "[source.crates-io]\nreplace-with = \"fixture\"\n[source.fixture]\ndirectory = \"vendor\"\n[net]\noffline = true\n",
    )?;
    for (version, source) in [
        ("1.0.0", workspace.join("vendor")),
        ("1.1.0", directory.join("pending")),
        ("1.2.0", directory.join("pending")),
    ] {
        let package = source.join(format!("fixture-crate-{version}"));
        write(
            &package.join("Cargo.toml"),
            &format!(
                "[package]\nname = \"fixture-crate\"\nversion = \"{version}\"\nedition = \"2024\"\n[features]\nextra = []\nfast = []\n"
            ),
        )?;
        write(
            &package.join(".cargo-checksum.json"),
            r#"{"files":{},"package":null}"#,
        )?;
        write(&package.join("src/lib.rs"), "")?;
    }
    Ok(())
}

/// Seeds a Cargo workspace with a check error, a stoppable build script and a custom artifact path.
fn seed_cargo_actions(workspace: &Path) -> Outcome {
    // Cargo includes every enabled feature in the stdout artifact record.
    let features: Vec<_> = (0..100)
        .map(|number| format!("feature_{number}_{}", "x".repeat(90)))
        .collect();
    let mut manifest = toml::Table::new();
    let mut feature_table = toml::Table::new();
    for feature in &features {
        feature_table.insert(feature.clone(), toml::Value::Array(Vec::new()));
    }
    feature_table.insert(
        "default".into(),
        toml::Value::Array(features.into_iter().map(toml::Value::String).collect()),
    );
    manifest.insert("features".into(), toml::Value::Table(feature_table));
    let tool_manifest = format!(
        "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{}",
        toml::to_string(&manifest).map_err(|error| error.to_string())?
    );
    for (file, content) in [
        (
            ".retrowork/project.toml",
            "version = 1\nname = \"cargo-actions\"\nprovider = \"cargo\"\n",
        ),
        (
            ".cargo/config.toml",
            "[build]\ntarget-dir = \"cargo artifacts\"\n",
        ),
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"tool\"]\nresolver = \"3\"\n",
        ),
        ("tool/Cargo.toml", &tool_manifest),
        (
            "tool/src/main.rs",
            "fn main() {\n    let _: u32 = \"broken\";\n    let values: Vec<_> = std::env::args().collect();\n    if values.len() == 0 { println!(\"empty\"); }\n}\n",
        ),
        ("tool/hold-ready", ""),
        (
            "tool/build.rs",
            r#"fn main() {
    println!("cargo:rerun-if-changed=hold");
    let hold = std::path::Path::new("hold");
    if hold.is_file() {
        std::fs::write("hold-ready", "waiting").unwrap();
        while hold.is_file() {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
}
"#,
        ),
    ] {
        let path = workspace.join(file);
        io(
            fs::create_dir_all(path.parent().expect("fixture file has a parent")),
            "make Cargo fixture directory",
        )?;
        io(fs::write(&path, content), "write Cargo action fixture")?;
    }
    Ok(())
}

/// Seeds the project session and selects the scripted server for scenarios that need it.
fn launch_shared_app<'a>(
    server: &'a XServer,
    setup: &Setup,
    directory: &Path,
    scenario: &str,
) -> Outcome<App<'a>> {
    let state = directory.join("state");
    let (workspace, open) = match scenario {
        scenarios::RUST_STATUS => {
            scenarios::seed_verification(directory)?;
            return App::launch_configured(server, setup, &state, directory, "app", |command| {
                let (width, height) = scenarios::NARROW_WINDOW;
                command
                    .env_remove("RUSTUP_TOOLCHAIN")
                    .env_remove("RUSTUP_TOOLCHAIN_SOURCE")
                    .arg("--window-size")
                    .arg(format!("{width}x{height}"));
            });
        }
        scenarios::SAMPLE_LANGUAGE => {
            io(
                fs::create_dir_all(directory),
                "create sample language fixture directory",
            )?;
            io(
                fs::write(directory.join(scenarios::SAMPLE_SOURCE), "start"),
                "write sample script",
            )?;
            return App::launch(server, setup, &state, directory, "app");
        }
        scenarios::TEST_COVERAGE => {
            let workspace = directory.join("fixtures/coverage");
            let open = serde_json::json!([{ "root": workspace }]);
            (workspace, open)
        }
        scenarios::EXTERNAL_TERMINAL => {
            scenarios::seed_terminal(directory, true)?;
            let workspace = directory.join("terminal-project");
            let open = serde_json::json!([{ "root": workspace }]);
            (workspace, open)
        }
        scenarios::CARGO_ACTIONS => {
            let workspace = directory.join("cargo-actions");
            seed_cargo_actions(&workspace)?;
            let open = serde_json::json!([{ "root": workspace }]);
            (workspace, open)
        }
        scenarios::CARGO_DEPENDENCIES => {
            let workspace = directory.join("fixtures/dependencies");
            let open = serde_json::json!([{ "root": workspace }]);
            (workspace, open)
        }
        scenarios::CARGO_DEPENDENCY_CHANGES => {
            let workspace = directory.join("dependency-edit");
            seed_dependency_changes(directory, &workspace)?;
            let open = serde_json::json!([{ "root": workspace }]);
            (workspace, open)
        }
        scenarios::CARGO_CREATION => {
            // The evidence directory can be inside the checkout. Cargo must
            // create the standalone package outside that workspace.
            let parent = setup.sockets.join(
                directory
                    .file_name()
                    .ok_or("creation scenario has no directory name")?,
            );
            io(fs::create_dir(&parent), "create standalone package parent")?;
            io(
                fs::create_dir_all(directory),
                "create scenario evidence directory",
            )?;
            io(
                std::os::unix::fs::symlink(parent, directory.join("standalone")),
                "link standalone package parent into the scenario",
            )?;
            return App::launch(server, setup, &state, directory, "app");
        }
        scenarios::GIT_REVIEW | scenarios::GIT_MARKS => {
            let workspace = directory.join("git-project");
            scenarios::seed_git(&workspace)?;
            let open = serde_json::json!([{ "root": workspace }]);
            (workspace, open)
        }
        scenarios::FOLLOW_FILE => {
            scenarios::seed_follow(directory)?;
            let workspace = directory.join("alpha");
            let open =
                serde_json::json!([{ "root": workspace }, { "root": directory.join("beta") }]);
            (workspace, open)
        }
        scenarios::PROJECT_ROW_ICONS => {
            let workspace = directory.join("fixtures/module-tree");
            let alpha = directory.join("fixtures/finder-alpha");
            let git = directory.join("git-project");
            scenarios::seed_row_icons_git(&git)?;
            let unhealthy = directory.join("unhealthy-project");
            io(
                fs::create_dir_all(unhealthy.join(".retrowork")),
                "create project fixture",
            )?;
            io(
                fs::write(unhealthy.join(".retrowork/project.toml"), "[invalid"),
                "write invalid project configuration",
            )?;
            let open = serde_json::json!([
                { "root": workspace }, { "root": alpha }, { "root": git }, { "root": unhealthy },
            ]);
            (workspace, open)
        }
        scenarios::GIT_SYNC => {
            scenarios::seed_git_sync(directory)?;
            let workspace = directory.join("sync-project");
            let open = serde_json::json!([{ "root": workspace }]);
            (workspace, open)
        }
        scenarios::MODULE_RECOVERY => {
            // The scenario moves this name away; the build keeps its own.
            let demo = directory.join(scenarios::APPLICATION);
            io(
                fs::create_dir_all(demo.parent().expect("the application has a folder")),
                "create the application folder",
            )?;
            if fs::hard_link(&setup.demo, &demo).is_err() {
                io(fs::copy(&setup.demo, &demo), "copy the application")?;
            }
            let mut layout = retrowork_platform::DockLayout::default();
            layout.left.size = 180.;
            // Leaves room to see a long reason at once.
            layout.left_lower.visible = false;
            io(
                retrowork_platform::StateStore::new(state.join("state.json")).save(
                    &serde_json::json!({
                        "schema": retrowork_platform::state::STATE_SCHEMA_VERSION,
                        "layout": layout,
                    }),
                ),
                "seed a narrow project tree",
            )?;
            let setup = Setup {
                demo,
                packages: setup.packages.clone(),
                input: setup.input,
                sockets: setup.sockets.clone(),
                fixtures: setup.fixtures.clone(),
            };
            return App::launch(server, &setup, &state, directory, "app");
        }
        scenarios::PROJECT_TEXT_SEARCH => {
            return App::launch_configured(server, setup, &state, directory, "app", |command| {
                command.env(
                    "RETROWORK_TEST_PAUSE_SEARCH",
                    directory.join(scenarios::SEARCH_PAUSE),
                );
            });
        }
        scenarios::PROJECT_REPLACEMENT => {
            return App::launch_configured(server, setup, &state, directory, "app", |command| {
                command.env(
                    "RETROWORK_TEST_PAUSE_WORKSPACE_CHECK",
                    directory.join(scenarios::REPLACE_CHECK_PAUSE),
                );
            });
        }
        scenarios::EVERYDAY_RUST => {
            everyday::prepare_checkout(setup, directory)?;
            return App::launch_ordinary(server, setup, &state, directory, "app", |_| {});
        }
        scenarios::PROJECT_REFRESH
        | scenarios::RUST_SEMANTIC_HIGHLIGHTING
        | scenarios::RUST_SYMBOL_NAVIGATION
        | scenarios::RUST_DEFINITION
        | scenarios::RUST_OUTLINE
        | scenarios::RUST_COMPLETION_IMPORT
        | scenarios::RUST_EXTRACT_FUNCTION
        | scenarios::RUST_MISSING_ITEMS
        | scenarios::RUST_FORMATTING
        | scenarios::RUSTFMT_PROJECT_STYLE
        | scenarios::GUTTER_MARKS
        | scenarios::LANGUAGE_EDIT_PREVIEW
        | EDIT_RECOVERY
        | scenarios::LANGUAGE_RESOURCE_PREVIEW => {
            let workspace = directory.join("fixtures/workspace");
            let open = serde_json::json!([{ "root": workspace }]);
            (workspace, open)
        }
        scenarios::SOURCE_TESTS => {
            let workspace = directory.join("fixtures/source-tests");
            let open = serde_json::json!([{ "root": workspace }]);
            (workspace, open)
        }
        scenarios::DEBUG_TEST_ATTACH => {
            let workspace = directory.join("fixtures/debug-tests");
            let open = serde_json::json!([{ "root": workspace }]);
            (workspace, open)
        }
        scenarios::DEBUG_RUST => {
            let workspace = directory.join("fixtures/debug-rust");
            let open = serde_json::json!([{ "root": workspace }]);
            (workspace, open)
        }
        scenarios::RUST_POLICY | scenarios::RUST_MACRO_EXPANSION => {
            let workspace = directory.join("fixtures/rust-policy");
            let open = serde_json::json!([{ "root": workspace }]);
            (workspace, open)
        }
        scenarios::PROJECT_TOOLCHAIN => {
            let workspace = directory.join("fixtures/workspace");
            let broken = directory.join("fixtures/broken");
            let open = serde_json::json!([{ "root": workspace }, { "root": broken }]);
            (workspace, open)
        }
        scenarios::TOOLBAR_TARGETS => {
            let [alpha, beta] = scenarios::TOOLBAR_PROJECTS.map(|project| directory.join(project));
            let open = serde_json::json!([{ "root": alpha }, { "root": beta }]);
            (alpha, open)
        }
        scenarios::PROBLEM_DETAILS => {
            let [alpha, beta] = scenarios::DETAILS_PROJECTS.map(|project| directory.join(project));
            let open = serde_json::json!([{ "root": alpha }, { "root": beta }]);
            (alpha, open)
        }
        scenarios::LANGUAGE_HEALTH => {
            let workspace = directory.join("fixtures/workspace");
            let repairable = directory.join("fixtures/repairable");
            let open = serde_json::json!([{ "root": workspace }, { "root": repairable }]);
            (workspace, open)
        }
        _ => return App::launch(server, setup, &state, directory, "app"),
    };
    let mut saved = serde_json::json!({
        "schema": retrowork_platform::state::STATE_SCHEMA_VERSION,
        "active_views": { "left": "projects.tree" },
        "modules": { "retrowork.projects": {
            "open": open,
            "active": workspace,
        }},
    });
    if scenario == scenarios::DEBUG_RUST || scenario == scenarios::PROBLEM_DETAILS {
        let mut layout = retrowork_platform::DockLayout::default();
        // Room for every problem of the scenario at once.
        layout.bottom.size = 320.;
        saved["layout"] = serde_json::to_value(layout).map_err(|error| error.to_string())?;
    }
    if scenario == scenarios::PROJECT_ROW_ICONS {
        let mut layout = retrowork_platform::DockLayout::default();
        layout.left.size = 330.;
        saved["layout"] = serde_json::to_value(layout).map_err(|error| error.to_string())?;
    }
    io(
        retrowork_platform::StateStore::new(state.join("state.json")).save(&saved),
        "seed the saved project session",
    )?;
    if scenario == scenarios::EXTERNAL_TERMINAL {
        let tools = directory.join("toolchain");
        retrowork_testkit::e2e::link_toolchain(&tools)?;
        return App::launch_configured(server, setup, &state, directory, "app", |command| {
            command
                .env("RUSTUP_TOOLCHAIN", tools)
                .env("SHELL", directory.join("terminal-shell"))
                .env_remove("ACTIVE_RUN_SECRET");
        });
    }
    if scenario == scenarios::GIT_SYNC {
        return App::launch_configured(server, setup, &state, directory, "app", |command| {
            command
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("LC_ALL", "C");
        });
    }
    if scenario == scenarios::CARGO_ACTIONS {
        use std::os::unix::fs::PermissionsExt as _;
        let bin = directory.join("desktop-bin");
        io(
            fs::create_dir(&bin),
            "make desktop launcher fixture directory",
        )?;
        let launcher = bin.join("xdg-open");
        io(
            fs::write(
                &launcher,
                r#"#!/bin/sh
case "$1" in
    file://*/cargo-actions/cargo%20artifacts/doc/tool/index.html)
        printf 'tool index\n' > "$RETROWORK_TEST_OPENED_DOCUMENTATION" ;;
    *) printf 'unexpected URL: %s\n' "$1" > "$RETROWORK_TEST_OPENED_DOCUMENTATION" ;;
esac
"#,
            ),
            "write desktop launcher fixture",
        )?;
        io(
            fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)),
            "make desktop launcher fixture executable",
        )?;
        let opened = directory.join("opened-documentation");
        io(
            fs::write(&opened, ""),
            "initialize desktop launcher receipt",
        )?;
        let path = env::var_os("PATH").unwrap_or_default();
        let paths = env::join_paths(std::iter::once(bin).chain(env::split_paths(&path)))
            .map_err(|error| error.to_string())?;
        return App::launch_configured(server, setup, &state, directory, "app", |command| {
            command
                .env("PATH", paths)
                .env("RETROWORK_TEST_OPENED_DOCUMENTATION", opened);
        });
    }
    if scenario == scenarios::CARGO_DEPENDENCIES {
        let cache = seed_dependency_checkout(setup, directory)?;
        return App::launch_configured(server, setup, &state, directory, "app", |command| {
            command.env("CARGO_HOME", cache);
        });
    }
    if scenario == scenarios::CARGO_DEPENDENCY_CHANGES {
        return App::launch_configured(server, setup, &state, directory, "app", |command| {
            command.env("CARGO_HOME", directory.join("cargo-home"));
        });
    }
    if scenario == scenarios::PROJECT_TOOLCHAIN {
        copy_dir(&setup.fixtures, &directory.join("fixtures"))?;
        let rustup = seed_project_toolchain(directory, &workspace)?;
        let path = env::var_os("PATH").unwrap_or_default();
        let real_rustup = env::split_paths(&path)
            .map(|directory| directory.join("rustup"))
            .find(|candidate| candidate.is_file())
            .ok_or("rustup is required by the toolchain fixture")?;
        let paths = env::join_paths(
            std::iter::once(rustup.join("probe-bin")).chain(env::split_paths(&path)),
        )
        .map_err(|error| error.to_string())?;
        return App::launch_configured(server, setup, &state, directory, "app", |command| {
            command
                .env("CARGO_HOME", rustup.join("competing-cargo"))
                .env("RUSTUP_HOME", rustup)
                .env("PATH", paths)
                .env("RETROWORK_REAL_RUSTUP", real_rustup)
                .env_remove("RUSTUP_TOOLCHAIN")
                .env_remove("RUSTUP_TOOLCHAIN_SOURCE");
        });
    }
    if matches!(
        scenario,
        scenarios::RUST_FORMATTING | scenarios::RUSTFMT_PROJECT_STYLE
    ) {
        copy_dir(&setup.fixtures, &directory.join("fixtures"))?;
        seed_formatting(&workspace, scenario == scenarios::RUST_FORMATTING)?;
    }
    if scenario == scenarios::PROJECT_REFRESH {
        copy_dir(&setup.fixtures, &directory.join("fixtures"))?;
        io(
            fs::create_dir(workspace.join(".cargo")),
            "create workspace Cargo configuration folder",
        )?;
        io(
            fs::write(workspace.join(".retrowork-e2e-loaded"), ""),
            "mark the fake analyzer ready",
        )?;
    }
    if scenario == scenarios::RUST_SEMANTIC_HIGHLIGHTING {
        copy_dir(&setup.fixtures, &directory.join("fixtures"))?;
        let settings = directory.join(USER_SETTINGS);
        io(
            fs::create_dir_all(directory.join("config")),
            "create semantic highlighting settings folder",
        )?;
        io(
            fs::write(
                settings,
                format!(
                    "# RetroWork user settings.\n[editor]\nfont-size = {}\n",
                    scenarios::SEMANTIC_FIXTURE_FONT_SIZE,
                ),
            ),
            "seed semantic highlighting font size",
        )?;
        io(
            fs::write(
                workspace.join("app/src/main.rs"),
                r#"fn main() {
    macro_rules! show_total { ($item:expr) => { let _ = $item.0; } }
    fn measure_sample<'sample_input>(
        item: &'sample_input impl MeasureMagnitude,
    ) -> i32 { item.measure_magnitude() }
    let mut counter_total = CounterValue(10);
    counter_total.0 += measure_sample(&counter_total);
    show_total!(counter_total);
    unsafe { read_counter(&counter_total); }
}

struct CounterValue(i32);
trait MeasureMagnitude { fn measure_magnitude(&self) -> i32; }
impl MeasureMagnitude for CounterValue {
    fn measure_magnitude(&self) -> i32 { self.0 }
}
unsafe fn read_counter(item: *const CounterValue) -> i32 {
    unsafe { (*item).0 }
}
"#,
            ),
            "seed Rust semantic highlighting fixture",
        )?;
    }
    if scenario == scenarios::RUST_DEFINITION {
        copy_dir(&setup.fixtures.join("workspace"), &workspace)?;
        io(
            scenarios::seed_definitions(&workspace),
            "seed Rust definitions",
        )?;
        io(
            fs::create_dir_all(directory.join("config")),
            "create definition scenario config directory",
        )?;
    }
    if !matches!(
        scenario,
        scenarios::LANGUAGE_HEALTH
            | scenarios::PROJECT_REFRESH
            | scenarios::LANGUAGE_RESOURCE_PREVIEW
            | scenarios::RUST_FORMATTING
            | EDIT_RECOVERY
    ) {
        return App::launch(server, setup, &state, directory, "app");
    }
    if scenario == EDIT_RECOVERY {
        copy_dir(&setup.fixtures, &directory.join("fixtures"))?;
        seed_recovery_refactor(&workspace)?;
    }
    if scenario == scenarios::LANGUAGE_RESOURCE_PREVIEW {
        copy_dir(&setup.fixtures, &directory.join("fixtures"))?;
        seed_resource_action(&workspace)?;
    }
    let fake = setup.demo.with_file_name("retrowork-fake-language-server");
    if !fake.is_file() {
        return Err(format!(
            "Build {} with cargo build -p retrowork-language-server --bin retrowork-fake-language-server",
            fake.display(),
        ));
    }
    let tools = directory.join("tools");
    retrowork_testkit::e2e::link_toolchain(&tools)?;
    let analyzer = tools.join("bin/rust-analyzer");
    io(fs::remove_file(&analyzer), "unlink the real analyzer")?;
    io(
        std::os::unix::fs::symlink(fake, analyzer),
        "link the fake server",
    )?;
    if scenario == EDIT_RECOVERY {
        App::launch_with_edit_pause(
            server,
            setup,
            &state,
            directory,
            &tools,
            &directory.join(EDIT_PAUSE),
        )
    } else {
        App::launch_with_toolchain(server, setup, &state, directory, &tools)
    }
}

/// Sets a private rustup default, a project override and probes for tool selection.
fn seed_project_toolchain(directory: &Path, workspace: &Path) -> Outcome<PathBuf> {
    let output = io(
        std::process::Command::new("rustc")
            .args(["--print", "host-tuple"])
            .output(),
        "read the Rust host tuple",
    )?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    let host = String::from_utf8_lossy(&output.stdout);
    let host = host.trim();
    let rustup = directory.join("rustup");
    let stable = rustup.join(format!("toolchains/stable-{host}"));
    let beta = rustup.join(format!("toolchains/beta-{host}"));
    for toolchain in [&stable, &beta] {
        retrowork_testkit::e2e::link_toolchain(toolchain)?;
    }
    io(
        fs::remove_file(beta.join("bin/cargo-clippy")),
        "omit clippy from beta",
    )?;
    fixture_sysroot(&beta, false)?;
    fixture_sysroot(&stable, true)?;
    let probe_bin = rustup.join("probe-bin");
    io(fs::create_dir(&probe_bin), "create probe tools directory")?;
    fixture_script(
        &probe_bin.join("rustup"),
        r#"if [ "$1 $2 $3" = "component add rust-src" ]; then
    echo attempted > "$RUSTUP_HOME/install-attempt"
    exit 1
fi
exec "$RETROWORK_REAL_RUSTUP" "$@""#,
    )?;
    let competing = rustup.join("competing-cargo/bin");
    io(
        fs::create_dir_all(&competing),
        "create competing Cargo home",
    )?;
    io(
        std::os::unix::fs::symlink(probe_bin.join("rustup"), competing.join("rustup")),
        "watch for attempts through Cargo's bin directory",
    )?;
    fixture_script(
        &competing.join("cargo"),
        r#"echo attempted > "$RUSTUP_HOME/competing-cargo-used"
exit 1"#,
    )?;
    for toolchain in [&stable, &beta] {
        let cargo = toolchain.join("bin/cargo");
        io(
            fs::rename(&cargo, toolchain.join("bin/real-cargo")),
            "move selected Cargo behind the probe",
        )?;
        fixture_script(
            &cargo,
            r#"if [ "$1" = metadata ] && [ "${RETROWORK_TOOLCHAIN_PROBE:-}" = on ] &&
    [ "$CARGO_HOME" = "$RUSTUP_HOME/competing-cargo" ]; then
    printf '%s' "${RUSTUP_TOOLCHAIN%%-*}" > "$RUSTUP_HOME/analyzer-selection"
fi
exec "${0%/*}/real-cargo" "$@""#,
        )?;
    }
    let analyzer = stable.join("bin/rust-analyzer");
    io(
        fs::rename(&analyzer, stable.join("bin/real-rust-analyzer")),
        "move stable analyzer behind the source removal probe",
    )?;
    fixture_script(
        &analyzer,
        r#"marker="$RUSTUP_HOME/remove-sources"
if [ -n "${RUST_SRC_PATH:-}" ] && [ "$(cat "$marker")" = armed ]; then
    rm "${0%/bin/rust-analyzer}/lib/rustlib/src" || exit 1
    printf removed > "$marker"
fi
exec "${0%/*}/real-rust-analyzer" "$@""#,
    )?;
    for marker in [
        "install-attempt",
        "analyzer-selection",
        "competing-cargo-used",
        "remove-sources",
    ] {
        io(
            fs::write(rustup.join(marker), ""),
            "initialize toolchain probe",
        )?;
    }
    let config = workspace.join(retrowork_projects::config::CONFIG_PATH);
    let contents = io(fs::read_to_string(&config), "read workspace configuration")?;
    io(
        fs::write(
            config,
            format!(
                "{contents}\n[[build]]\nname = \"Debug\"\n[build.environment]\nRUSTUP_TOOLCHAIN = \"stable-{host}\"\nRETROWORK_TOOLCHAIN_PROBE = \"on\"\n"
            ),
        ),
        "give analysis a competing named-configuration toolchain",
    )?;
    io(
        fs::write(
            rustup.join("settings.toml"),
            format!("version = \"12\"\ndefault_toolchain = \"stable-{host}\"\n"),
        ),
        "set the fixture default toolchain",
    )?;
    io(
        fs::write(
            workspace.join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"beta\"\n",
        ),
        "set the workspace toolchain file",
    )?;
    io(
        fs::write(workspace.join("app/rust-toolchain"), "nightly-2000-01-01\n"),
        "set a conflicting uninstalled member toolchain",
    )?;
    Ok(rustup)
}

/// Keeps the selected fixture's source link separate from the installed sysroot.
fn fixture_sysroot(toolchain: &Path, with_sources: bool) -> Outcome {
    let lib = toolchain.join("lib");
    let installed_lib = io(fs::read_link(&lib), "locate the installed sysroot")?;
    io(fs::remove_file(&lib), "unlink fixture sysroot library")?;
    io(
        fs::create_dir_all(lib.join("rustlib")),
        "create fixture sysroot library",
    )?;
    for (source, target, omitted) in [
        (installed_lib.clone(), lib.clone(), "rustlib"),
        (installed_lib.join("rustlib"), lib.join("rustlib"), "src"),
    ] {
        for entry in io(fs::read_dir(source), "read sysroot files")? {
            let entry = io(entry, "read a sysroot entry")?;
            if (omitted == "src" && with_sources) || entry.file_name() != omitted {
                io(
                    std::os::unix::fs::symlink(entry.path(), target.join(entry.file_name())),
                    "link sysroot entry",
                )?;
            }
        }
    }
    let compiler = toolchain.join("bin/rustc");
    io(
        fs::rename(&compiler, toolchain.join("bin/real-rustc")),
        "move fixture compiler behind the probe",
    )?;
    fixture_script(
        &compiler,
        r#"sysroot="$RUSTUP_HOME/toolchains/$RUSTUP_TOOLCHAIN"
if [ "$1 $2" = "--print sysroot" ]; then
    printf '%s\n' "$sysroot"
    exit 0
fi
exec "$sysroot/bin/real-rustc" "$@""#,
    )?;
    Ok(())
}

fn fixture_script(path: &Path, body: &str) -> Outcome {
    io(
        fs::write(path, format!("#!/bin/sh\n{body}\n")),
        "write fixture tool",
    )?;
    io(
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)),
        "make fixture tool executable",
    )
}

/// Scripts only the language server's answer; the app still plans and applies the edit.
fn seed_recovery_refactor(workspace: &Path) -> Outcome {
    let main = workspace.join("app/src/main.rs");
    let original = io(
        fs::read_to_string(&main),
        "read the main refactoring fixture",
    )?;
    io(
        fs::write(&main, format!("{original}{LOCAL_NOTE}")),
        "seed a note in the refactoring fixture",
    )?;
    let mut changes = serde_json::Map::new();
    for source in [
        "app/src/main.rs",
        "greeter/src/lib.rs",
        "greeter/tests/greeting.rs",
    ] {
        let path = workspace.join(source);
        let original = io(fs::read_to_string(&path), "read a rename fixture")?;
        let uri = url::Url::from_file_path(path).expect("absolute fixture path");
        let mut edits = Vec::new();
        for (line, text) in original.lines().enumerate() {
            for (start, _) in text.match_indices("greeting(") {
                edits.push(serde_json::json!({
                    "range": {
                        "start": {"line": line, "character": start},
                        "end": {"line": line, "character": start + "greeting".len()}
                    },
                    "newText": "salutation"
                }));
            }
        }
        changes.insert(uri.to_string(), edits.into());
    }
    let answer = serde_json::json!({
        "textDocument/codeAction": [{
            "title": scenarios::RECOVERY_REFACTOR,
            "kind": "refactor.rewrite",
            "edit": { "changes": changes },
        }]
    });
    io(
        fs::write(
            workspace.join(".retrowork-e2e-answers.json"),
            answer.to_string(),
        ),
        "seed the rename reply",
    )
}

fn seed_formatting(workspace: &Path, scripted: bool) -> Outcome {
    let main = workspace.join("app/src/main.rs");
    io(
        fs::write(&main, scenarios::UNFORMATTED_RUST),
        "seed Rust source",
    )?;
    io(
        fs::write(workspace.join("app/rustfmt.toml"), "tab_spaces = 2\n"),
        "seed the package rustfmt configuration",
    )?;
    if scripted {
        let uri = url::Url::from_file_path(&main)
            .expect("absolute source path")
            .to_string();
        let edit = |line, end, text| {
            serde_json::json!({
                "range": {
                    "start": { "line": line, "character": 0 },
                    "end": { "line": line, "character": end }
                },
                "newText": text
            })
        };
        let selected = edit(
            3,
            "let future=async{1};".len(),
            scenarios::FORMATTED_RUST_LINE,
        );
        let answers = serde_json::json!({
            "codeActionProvider": true,
            "textDocument/formatting": [selected, edit(4, "let _=future;".len(), "  let _ = future;")],
            "textDocument/rangeFormatting": [selected],
            "textDocument/codeAction": [{
                "title": "Organize imports", "kind": "source.organizeImports",
                "edit": { "changes": { uri: [
                    edit(0, "use std::io;".len(), "use std::fmt;"),
                    edit(1, "use std::fmt;".len(), "use std::io;")
                ] } }
            }]
        });
        io(
            fs::write(
                workspace.join(".retrowork-e2e-answers.json"),
                answers.to_string(),
            ),
            "seed the formatting replies",
        )?;
    }
    Ok(())
}

fn seed_resource_action(workspace: &Path) -> Outcome {
    let sources = workspace.join("app/src");
    for (name, text) in [
        ("move_me.rs", "pub fn retained() {}\n"),
        ("retired.rs", "pub fn retired() {}\n"),
    ] {
        io(
            fs::write(sources.join(name), text),
            "seed a resource source file",
        )?;
    }
    let uri = |name| {
        url::Url::from_file_path(sources.join(name))
            .expect("absolute fixture path")
            .to_string()
    };
    let created = uri("created.rs");
    let mut actions: Vec<_> = (1..=9)
        .map(|index| serde_json::json!({
            "title": format!("Add comment {index}"),
            "edit": { "changes": { (uri("main.rs")): [{
                "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } },
                "newText": format!("// Comment {index}\n")
            }] } }
        }))
        .collect();
    actions.push(serde_json::json!(
        { "title": "Reorganize source files", "edit": { "documentChanges": [
            { "kind": "create", "uri": created },
            { "textDocument": { "uri": created, "version": null }, "edits": [{
                "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } },
                "newText": "pub fn created() {}\n"
            }] },
            { "kind": "rename", "oldUri": uri("move_me.rs"), "newUri": uri("move_intermediate.rs") },
            { "kind": "rename", "oldUri": uri("move_intermediate.rs"), "newUri": uri("moved.rs") },
            { "kind": "rename", "oldUri": uri("retired.rs"), "newUri": uri("retired_intermediate.rs") },
            { "kind": "delete", "uri": uri("retired_intermediate.rs") }
        ] } }
    ));
    let answers = serde_json::json!({ "textDocument/codeAction": actions });
    io(
        fs::write(
            workspace.join(".retrowork-e2e-answers.json"),
            answers.to_string(),
        ),
        "seed the scripted code action",
    )
}

/// Owns the external process so it is reaped after either outcome.
struct AttachFixture(std::process::Child);

impl AttachFixture {
    fn start(directory: &Path) -> Outcome<Self> {
        let mut fixture = Self(io(
            std::process::Command::new("python3")
                .args(["-c", include_str!("retrowork-e2e/attach-fixture.py")])
                .env("RETROWORK_ATTACH_TRACER", std::process::id().to_string())
                .current_dir(directory)
                .stdin(std::process::Stdio::null())
                .spawn(),
            "start attach fixture",
        )?);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !directory.join("attach-heartbeat").is_file() {
            if let Some(status) = io(fixture.0.try_wait(), "poll attach fixture")? {
                return Err(format!(
                    "attach fixture exited before initialization: {status}"
                ));
            }
            if Instant::now() >= deadline {
                return Err("attach fixture did not write its first heartbeat".into());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Ok(fixture)
    }
}

impl Drop for AttachFixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run_shared(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    scenario: &Scenario,
    coverage: &mut Coverage,
) -> ScenarioReport {
    let started = Instant::now();
    let directory = artifacts.join(scenario.name);
    let mut evidence = Vec::new();
    let outcome = (|| {
        let mut app = launch_shared_app(server, setup, &directory, scenario.name)?;
        let _target = (scenario.name == scenarios::DEBUG_TEST_ATTACH)
            .then(|| AttachFixture::start(&directory))
            .transpose()?;
        println!("       started in {:.1?}", app.startup);
        let mut ui = Ui::new(&mut app);
        let outcome = (|| {
            if scenario.name == scenarios::EXTERNAL_TERMINAL {
                ui.visible(&scenarios::project_node("project"))?;
                ui.click("menu.run")?;
                ui.click("menu.run.run-configuration.Terminal test")?;
                ui.expect_text_contains("status.message", "Run configuration: Terminal test")?;
            }
            (scenario.run)(&mut ui)?;
            if scenario.name == scenarios::GIT_MARKS {
                scenarios::check_git_marks(&mut ui, &directory.join("git-project"))?;
            }
            if scenario.name == scenarios::GIT_SYNC {
                scenarios::recover_git_sync(&mut ui, &directory)?;
            }
            Ok(())
        })();
        // Evidence of the final state, pass or fail.
        let last = if outcome.is_ok() { "final" } else { "failure" };
        let shot = app.screenshot(last);
        save_state(&mut app, &directory, "app", &mut evidence, coverage);
        if scenario.name == scenarios::EXTERNAL_TERMINAL {
            let lifetime = outcome
                .and(shot.map(drop))
                .and_then(|()| verify_terminal_lifetime(&mut app, &directory, coverage));
            evidence.extend(app.screenshots().iter().cloned());
            if lifetime.is_ok() {
                evidence.push("terminal-screen.txt".into());
            }
            return lifetime;
        }
        evidence.extend(app.screenshots().iter().cloned());
        outcome.and(shot.map(drop))
    })();
    finish(
        scenario.name,
        scenario.proves,
        started,
        outcome,
        evidence,
        &directory,
    )
}

fn verify_terminal_lifetime(
    app: &mut App<'_>,
    directory: &Path,
    coverage: &mut Coverage,
) -> Outcome {
    io(
        fs::write(directory.join("hold-shell"), ""),
        "hold test shells open",
    )?;
    let outcome = (|| {
        let mut ui = Ui::new(app);
        scenarios::open_terminal_context(&mut ui)?;
        scenarios::launch_from_terminal_context(&mut ui)?;
        ui.click(scenarios::PROJECTS_TAB)?;
        ui.right_click(&scenarios::project_node("project"))?;
        ui.press("escape")?;
        scenarios::launch_terminal_shortcut(&mut ui)?;
        ui.checkpoint("terminal-sessions-running")?;
        ui.click("menu.file")?;
        ui.click("menu.file.close-project")?;
        ui.expect_text_contains("status.message", "Project closed")?;
        ui.press("ctrl-q")?;
        confirm_exit(app, &KEY_EXIT, coverage)
    })();
    // Release the probes even if an earlier UI assertion failed.
    io(
        fs::write(directory.join("release-shell"), ""),
        "release test shells",
    )?;
    outcome?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let survived = fs::read_to_string(directory.join("shell-survived.txt"))
            .unwrap_or_default()
            .lines()
            .count();
        if survived == 2 {
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "Expected two shells after IDE exit, found {survived}"
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let tools = directory.join("toolchain");
    let mut seen = 0;
    for file in io(fs::read_dir(directory), "list terminal receipts")? {
        let file = io(file, "read terminal receipt entry")?;
        if !file.file_name().to_string_lossy().starts_with("shell-")
            || file.file_name() == "shell-survived.txt"
        {
            continue;
        }
        let receipt = io(fs::read_to_string(file.path()), "read shell state")?;
        let expected = [
            format!("toolchain={}", tools.display()),
            format!("rustc={}/bin/rustc", tools.display()),
            "toolchain-source=unset".into(),
            "run-secret=unset".into(),
            "terminal=pty".into(),
        ];
        if !expected
            .iter()
            .all(|value| receipt.lines().any(|line| line == value))
            || !receipt
                .lines()
                .any(|line| line.starts_with("version=rustc "))
        {
            return Err(format!("Unexpected terminal shell state: {receipt}"));
        }
        seen += 1;
    }
    if seen != 7 {
        return Err(format!("Expected seven shell receipts, found {seen}"));
    }
    Ok(())
}

/// Runs the toolbar scenario in a wide window, exits, and checks the kept
/// toolbar style in a narrow one.
fn run_toolbar(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    scenario: &Scenario,
    coverage: &mut Coverage,
) -> ScenarioReport {
    let started = Instant::now();
    let directory = artifacts.join(scenario.name);
    let state = directory.join("state");
    let mut evidence = Vec::new();
    let outcome = (|| {
        let mut app = launch_shared_app(server, setup, &directory, scenario.name)?;
        instance(&mut app, &directory, "app", &mut evidence, coverage, |ui| {
            (scenario.run)(ui)?;
            ui.click("menu.file")?;
            ui.click("menu.file.exit")
        })?;
        confirm_exit(&mut app, &MENU_EXIT, coverage)?;
        keep_state(&state, &directory, "app", &mut evidence)?;

        let mut app =
            App::launch_configured(server, setup, &state, &directory, "narrow", |command| {
                command.arg("--window-size").arg("760x780");
            })?;
        instance(
            &mut app,
            &directory,
            "narrow",
            &mut evidence,
            coverage,
            scenarios::toolbar_at_narrow_width,
        )
    })();
    finish(
        scenario.name,
        scenario.proves,
        started,
        outcome,
        evidence,
        &directory,
    )
}

fn run_source_files(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    scenario: &Scenario,
    coverage: &mut Coverage,
) -> ScenarioReport {
    let started = Instant::now();
    let directory = artifacts.join(scenario.name);
    let state = directory.join("state");
    let mut evidence = Vec::new();
    let outcome = (|| {
        let mut app = App::launch(server, setup, &state, &directory, "first")?;
        instance(
            &mut app,
            &directory,
            "first",
            &mut evidence,
            coverage,
            |ui| {
                (scenario.run)(ui)?;
                ui.click("menu.file")?;
                ui.click("menu.file.exit")
            },
        )?;
        confirm_exit(&mut app, &MENU_EXIT, coverage)?;
        keep_state(&state, &directory, "renamed", &mut evidence)?;

        let mut app = App::launch(server, setup, &state, &directory, "second")?;
        instance(
            &mut app,
            &directory,
            "second",
            &mut evidence,
            coverage,
            |ui| {
                let tab = format!(
                    "doc.tab.projects.source:{}",
                    directory.join(scenarios::MOVED_MODULE).display()
                );
                ui.expect_selected(&tab, true)?;
                ui.click(scenarios::FILES_TAB)?;
                ui.expect_selected(&scenarios::file_node("app/src/moved_module.rs"), true)?;
                ui.expect_text("doc.source", scenarios::MOVED_MODULE_TEXT)?;
                ui.expect_text("doc.save-state", "Saved")?;
                if scenarios::source_tabs(ui)?.len() != 2 {
                    return Err("restart did not restore exactly two source documents".into());
                }
                ui.checkpoint("final")
            },
        )
    })();
    finish(
        scenario.name,
        scenario.proves,
        started,
        outcome,
        evidence,
        &directory,
    )
}

const PERSISTENCE: &str = "persistence-across-restart";
const PERSISTENCE_PROVES: &str = "File > Exit ends the process cleanly and the next start restores tabs, filter, panel, dock sizes, hidden docks, the right pane, the view in front of each dock and the editor groups with their sizes, tabs and focus";

fn run_persistence(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    coverage: &mut Coverage,
) -> ScenarioReport {
    let started = Instant::now();
    let directory = artifacts.join(PERSISTENCE);
    let state = directory.join("state");
    let mut evidence = Vec::new();
    let outcome = (|| {
        {
            let mut app = App::launch(server, setup, &state, &directory, "first")?;
            let result = (|| {
                let mut ui = Ui::new(&mut app);
                ui.click(SOURCE_AUTH)?;
                ui.click(SOURCE_API)?;
                ui.expect_selected(TAB_API, true)?;
                ui.click(TAB_AUTH)?;
                ui.press("ctrl-f")?;
                ui.expect_focused("doc.filter")?;
                ui.type_text("level:warn")?;
                ui.expect_text("doc.summary", "2 of 12 records")?;
                ui.click(BOTTOM_STATISTICS)?;
                ui.expect_selected(BOTTOM_STATISTICS, true)?;
                scenarios::arrange_docks(&mut ui)?;
                scenarios::arrange_groups(&mut ui)?;
                ui.checkpoint("before-exit")?;
                // Leave through the menu, like a user.
                ui.click("menu.file")?;
                ui.click("menu.file.exit")
            })();
            if result.is_err() {
                let _ = app.screenshot("failure");
            }
            save_state(&mut app, &directory, "first", &mut evidence, coverage);
            evidence.extend(app.screenshots().iter().map(|file| file.to_owned()));
            result?;
            confirm_exit(
                &mut app,
                &[
                    ("ui.mouse_down", ""),
                    ("ui.activate", "menu.file.exit"),
                    ("command.executed", "workbench.exit"),
                ],
                coverage,
            )?;
        }
        if !state.join("state.json").is_file() {
            return Err("no state file was written".to_owned());
        }

        let mut app = App::launch(server, setup, &state, &directory, "second")?;
        let result = (|| {
            let mut ui = Ui::new(&mut app);
            ui.expect_selected(TAB_AUTH, true)?;
            ui.expect_selected(TAB_API, false)?;
            ui.expect_text("doc.filter", "level:warn")?;
            ui.expect_text("doc.summary", "2 of 12 records")?;
            ui.expect_count("doc.row.", 2)?;
            ui.expect_selected(BOTTOM_STATISTICS, true)?;
            ui.expect_text("view.logstats.statistics.prop.shown", "2 of 12")?;
            ui.expect_text("status.message", "Restored 2 documents")?;
            scenarios::expect_arranged_docks(&mut ui)?;
            scenarios::expect_arranged_groups(&mut ui)?;
            ui.checkpoint("restored")?;
            // And the keyboard shortcut ends this instance.
            ui.press("ctrl-q")
        })();
        if result.is_err() {
            let _ = app.screenshot("failure");
        }
        save_state(&mut app, &directory, "second", &mut evidence, coverage);
        evidence.extend(app.screenshots().iter().map(|file| file.to_owned()));
        result?;
        confirm_exit(
            &mut app,
            &[
                ("ui.key_down", "ctrl-q"),
                ("ui.activate", "key.ctrl-q"),
                ("command.executed", "workbench.exit"),
            ],
            coverage,
        )
    })();
    finish(
        PERSISTENCE,
        PERSISTENCE_PROVES,
        started,
        outcome,
        evidence,
        &directory,
    )
}

const EDIT_RECOVERY: &str = scenarios::WORKSPACE_EDIT_RECOVERY;
const EDIT_RECOVERY_PROVES: &str = "keyboard Code Actions and mouse Apply are interrupted after the first disk write; restarting restores the workspace and offers the unsaved editor text, and external changes survive";
const EDIT_PAUSE: &str = "paused-edit";
const LOCAL_NOTE: &str = "// Local note kept through recovery.\n";
const NEWER_LIBRARY: &str = "// Library changed externally after the interruption.\n";

/// Opens and edits the workspace main file before requesting a refactor.
fn prepare_interrupted_edit(ui: &mut Ui<'_>) -> Outcome<(String, String, String)> {
    let resource = scenarios::select_workspace_main(ui)?;
    let original = ui.read_file(&resource)?;
    let draft = format!("{original}{LOCAL_NOTE}");
    ui.click("doc.source")?;
    ui.press("ctrl-end")?;
    ui.press("up")?;
    ui.press("ctrl-shift-down")?;
    scenarios::expect_document(ui, &draft)?;
    ui.expect_text("doc.save-state", "Modified")?;
    scenarios::enlarge_edit_preview(ui)?;
    scenarios::prepare_recovery_refactor(ui)?;
    if scenarios::source_tabs(ui)?.len() != 1 {
        return Err("the refactor must have exactly one open source tab".into());
    }
    Ok((resource, original, draft))
}

fn run_edit_recovery(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    coverage: &mut Coverage,
) -> ScenarioReport {
    let started = Instant::now();
    let directory = artifacts.join(EDIT_RECOVERY);
    let mut evidence = Vec::new();
    let outcome = (|| {
        for (case, conflict) in [("normal", false), ("external", true)] {
            let sandbox = directory.join(case);
            let state = sandbox.join("state");
            let marker = sandbox.join(EDIT_PAUSE);
            let library = sandbox.join("fixtures/workspace/greeter/src/lib.rs");
            let tests = sandbox.join("fixtures/workspace/greeter/tests/greeting.rs");
            let mut app = launch_shared_app(server, setup, &sandbox, EDIT_RECOVERY)?;
            let lib_before = io(fs::read_to_string(&library), "read the original library")?;
            let tests_before = io(fs::read_to_string(&tests), "read the original tests")?;
            let mut captured = Vec::new();
            let (resource, original, draft) =
                instance(&mut app, &sandbox, "first", &mut captured, coverage, |ui| {
                    let (resource, original, draft) = prepare_interrupted_edit(ui)?;
                    if !conflict {
                        ui.checkpoint("edit-preview")?;
                    }
                    scenarios::start_workspace_refactor(ui)?;
                    let deadline = Instant::now() + Duration::from_secs(10);
                    while !marker.is_file() && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    expect_file(&marker, tests.to_str().unwrap())?;
                    expect_file(&library, &lib_before.replace("greeting(", "salutation("))?;
                    expect_file(&tests, &tests_before)?;
                    expect_file(Path::new(&resource), &original)?;
                    ui.click("doc.source")?;
                    scenarios::expect_document(ui, &draft)?;
                    if !conflict {
                        ui.checkpoint("first-disk-write")?;
                    }
                    Ok((resource, original, draft))
                })?;
            crash(&mut app, &sandbox, "first", &mut captured)?;
            if conflict {
                io(
                    fs::write(&library, NEWER_LIBRARY),
                    "change the interrupted library",
                )?;
            }
            let expected = if conflict { NEWER_LIBRARY } else { &lib_before };
            let mut app = App::launch(server, setup, &state, &sandbox, "second")?;
            instance(
                &mut app,
                &sandbox,
                "second",
                &mut captured,
                coverage,
                |ui| {
                    expect_file(&library, expected)?;
                    expect_file(&tests, &tests_before)?;
                    expect_file(Path::new(&resource), &original)?;
                    scenarios::restore_recovered_source(
                        ui,
                        &resource,
                        scenarios::RECOVERY_RESTORE,
                        &draft,
                        "Modified",
                    )?;
                    ui.click(BOTTOM_OUTPUT)?;
                    let outcome = if conflict {
                        "Workspace edit recovery conflict"
                    } else {
                        "Recovered interrupted workspace edit"
                    };
                    ui.expect_output_contains(outcome)?;
                    ui.expect_trace(0, &[("workspace_edit.recovery", outcome)])?;
                    if conflict {
                        let original = conflict_original(&state)?;
                        if original != lib_before {
                            return Err(
                                "the retained original differs from the pre-edit library".into()
                            );
                        }
                        io(
                            fs::write(
                                sandbox.join("retained-original.json"),
                                serde_json::json!({
                                    "path": library,
                                    "original": original,
                                    "current": expected,
                                })
                                .to_string(),
                            ),
                            "record the retained original",
                        )?;
                    }
                    ui.checkpoint(if conflict { "conflict" } else { "rolled-back" })?;
                    ui.press("ctrl-s")?;
                    ui.expect_text("doc.save-state", "Saved")?;
                    expect_recovered(&state, &[])
                },
            )?;
            crash(&mut app, &sandbox, "second", &mut captured)?;
            let mut app = App::launch(server, setup, &state, &sandbox, "third")?;
            instance(&mut app, &sandbox, "third", &mut captured, coverage, |ui| {
                ui.expect_absent(scenarios::RECOVERY_RESTORE)?;
                expect_file(&library, expected)?;
                expect_file(&tests, &tests_before)?;
                expect_file(Path::new(&resource), &draft)?;
                ui.expect_no_trace(0, "workspace_edit.recovery")?;
                if !conflict {
                    ui.checkpoint("second-restart")?;
                }
                Ok(())
            })?;
            if conflict {
                captured.push("retained-original.json".into());
            }
            for file in captured {
                let name = format!("{case}-{file}");
                io(
                    fs::rename(sandbox.join(file), directory.join(&name)),
                    "keep restart evidence",
                )?;
                evidence.push(name);
            }
        }
        Ok(())
    })();
    finish(
        EDIT_RECOVERY,
        EDIT_RECOVERY_PROVES,
        started,
        outcome,
        evidence,
        &directory,
    )
}

fn conflict_original(state: &Path) -> Outcome<String> {
    for entry in io(fs::read_dir(state), "read the workspace edit state")? {
        let entry = io(entry, "read the workspace edit directory entry")?;
        let path = entry.path();
        if path.join("archived.json").is_file() {
            let data = io(
                fs::read(path.join("originals.json")),
                "read the retained originals",
            )?;
            let value: serde_json::Value =
                serde_json::from_slice(&data).map_err(|e| e.to_string())?;
            return value["originals"][0]["text"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| "the conflicted original was missing from the journal".into());
        }
    }
    Err("no archived workspace edit found".into())
}

const RECOVERY: &str = "recovery-after-forced-termination";
const RECOVERY_PROVES: &str = "after SIGKILL the next start offers the unsaved source text; a draft whose file became a symlink is not applied to the new target and is saved to a new file through the system dialog; Discard keeps the file, Restore and Escape bring the text back into the same tab, Save writes it, a file changed meanwhile restores as a conflict that Save refuses, also after another crash, and a corrupt recovery file is set aside";

/// Text typed before each forced termination.
const BEFORE_FIRST_CRASH: &str = "typed before the first crash";
const BEFORE_SECOND_CRASH: &str = "typed before the second crash";
const BEFORE_THIRD_CRASH: &str = "typed before the third crash";
const CHANGED_AFTER_CRASH: &str = "changed by another program after the crash\n";
/// Typed after restoring stale text, before the fourth forced termination.
const AFTER_STALE_RESTORE: &str = "edited again after the stale restore";
/// Typed before the forced termination that precedes the source's replacement by a symlink.
const BEFORE_REDIRECT: &str = "typed before the file became a symlink";
/// Where the refused draft is saved, relative to the application's working directory.
const DRAFT_COPY: &str = "fixtures/workspace/app/src/draft-copy.rs";

/// Waits until the application's recovery writer has stored exactly `texts`.
fn expect_recovered(state: &Path, texts: &[&str]) -> Outcome {
    let deadline = Instant::now() + Duration::from_secs(600);
    loop {
        let stored = retrowork_testkit::e2e::recovered_texts(state)?;
        if stored == texts {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!("the recovery file holds {stored:?}, not {texts:?}"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Checks that `path` holds `expected`, so no recovery step wrote the file.
fn expect_file(path: &Path, expected: &str) -> Outcome {
    let found = io(
        fs::read_to_string(path),
        &format!("cannot read {}", path.display()),
    )?;
    if found != expected {
        return Err(format!(
            "{} holds {found:?}, not {expected:?}",
            path.display()
        ));
    }
    Ok(())
}

/// Runs `steps` against one application instance tagged `tag` and keeps its
/// evidence: screenshots get the tag as prefix so later instances keep them.
fn instance<T>(
    app: &mut App<'_>,
    directory: &Path,
    tag: &str,
    evidence: &mut Vec<String>,
    coverage: &mut Coverage,
    steps: impl FnOnce(&mut Ui<'_>) -> Outcome<T>,
) -> Outcome<T> {
    let result = steps(&mut Ui::new(app));
    if result.is_err() {
        let _ = app.screenshot("failure");
    }
    save_state(app, directory, tag, evidence, coverage);
    for file in app.screenshots() {
        let stem = file.trim_end_matches(".png");
        for extension in [".png", ".snapshot.json", ".trace.json"] {
            let renamed = format!("{tag}-{stem}{extension}");
            if fs::rename(
                directory.join(format!("{stem}{extension}")),
                directory.join(&renamed),
            )
            .is_ok()
            {
                evidence.push(renamed);
            }
        }
    }
    evidence.extend(
        [".stderr.log", ".stdout.log", ".exit-report.json"]
            .iter()
            .map(|suffix| format!("{tag}{suffix}"))
            .filter(|log| directory.join(log).is_file()),
    );
    result
}

/// Ends `app` with SIGKILL and records the status it reported.
fn crash(app: &mut App<'_>, directory: &Path, tag: &str, evidence: &mut Vec<String>) -> Outcome {
    let status = app.kill()?;
    let file = format!("{tag}.killed.txt");
    io(
        fs::write(directory.join(&file), format!("{status}\n")),
        "cannot record the termination",
    )?;
    evidence.push(file);
    Ok(())
}

fn run_recovery(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    coverage: &mut Coverage,
) -> ScenarioReport {
    let started = Instant::now();
    let directory = artifacts.join(RECOVERY);
    let state = directory.join("state");
    let source = directory.join("fixtures/workspace/app/src/main.rs");
    let mut evidence = Vec::new();
    let outcome = (|| {
        let launch = |tag| App::launch(server, setup, &state, &directory, tag);
        let mut app = launch("first")?;
        let original = io(fs::read_to_string(&source), "cannot read the fixture")?;
        let resource = instance(
            &mut app,
            &directory,
            "first",
            &mut evidence,
            coverage,
            |ui| {
                let resource = scenarios::open_workspace_main(ui)?;
                scenarios::replace_source_text(ui, BEFORE_FIRST_CRASH)?;
                expect_recovered(&state, &[BEFORE_FIRST_CRASH])?;
                ui.checkpoint("edited-before-crash")?;
                Ok(resource)
            },
        )?;
        crash(&mut app, &directory, "first", &mut evidence)?;
        expect_file(&source, &original)?;

        let mut app = launch("second")?;
        instance(
            &mut app,
            &directory,
            "second",
            &mut evidence,
            coverage,
            |ui| {
                scenarios::discard_recovered_source(ui, &resource)?;
                expect_recovered(&state, &[])?;
                ui.expect_text_contains("doc.source", "fn main() {")?;
                ui.expect_text("doc.save-state", "Saved")?;
                scenarios::replace_source_text(ui, BEFORE_SECOND_CRASH)?;
                expect_recovered(&state, &[BEFORE_SECOND_CRASH])
            },
        )?;
        crash(&mut app, &directory, "second", &mut evidence)?;
        expect_file(&source, &original)?;

        let mut app = launch("third")?;
        instance(
            &mut app,
            &directory,
            "third",
            &mut evidence,
            coverage,
            |ui| {
                scenarios::restore_recovered_source(
                    ui,
                    &resource,
                    scenarios::RECOVERY_RESTORE,
                    BEFORE_SECOND_CRASH,
                    "Modified",
                )?;
                expect_file(&source, &original)?;
                ui.click("doc.source")?;
                ui.press("ctrl-s")?;
                ui.expect_text("doc.save-state", "Saved")?;
                expect_file(&source, BEFORE_SECOND_CRASH)?;
                expect_recovered(&state, &[])?;
                scenarios::replace_source_text(ui, BEFORE_THIRD_CRASH)?;
                expect_recovered(&state, &[BEFORE_THIRD_CRASH])
            },
        )?;
        crash(&mut app, &directory, "third", &mut evidence)?;
        io(
            fs::write(&source, CHANGED_AFTER_CRASH),
            "cannot change the fixture",
        )?;

        let mut app = launch("fourth")?;
        instance(
            &mut app,
            &directory,
            "fourth",
            &mut evidence,
            coverage,
            |ui| {
                scenarios::restore_recovered_source(
                    ui,
                    &resource,
                    "escape",
                    BEFORE_THIRD_CRASH,
                    "Conflict: file changed on disk",
                )?;
                ui.click("doc.source")?;
                ui.press("ctrl-s")?;
                ui.expect_text_contains("status.message", "Save As or Reload")?;
                ui.checkpoint("stale-save-refused")?;
                expect_file(&source, CHANGED_AFTER_CRASH)?;
                ui.click("doc.source")?;
                ui.press("ctrl-a")?;
                ui.type_text(AFTER_STALE_RESTORE)?;
                ui.expect_text("doc.source", AFTER_STALE_RESTORE)?;
                ui.expect_text("doc.save-state", "Conflict: file changed on disk")?;
                expect_recovered(&state, &[AFTER_STALE_RESTORE])
            },
        )?;
        crash(&mut app, &directory, "fourth", &mut evidence)?;
        expect_file(&source, CHANGED_AFTER_CRASH)?;

        // The second interruption must not turn the conflict into a plain edit.
        let mut app = launch("fifth")?;
        instance(
            &mut app,
            &directory,
            "fifth",
            &mut evidence,
            coverage,
            |ui| {
                scenarios::restore_recovered_source(
                    ui,
                    &resource,
                    scenarios::RECOVERY_RESTORE,
                    AFTER_STALE_RESTORE,
                    "Conflict: file changed on disk",
                )?;
                ui.click("doc.source")?;
                ui.press("ctrl-s")?;
                ui.expect_text_contains("status.message", "Save As or Reload")?;
                ui.checkpoint("stale-save-refused-after-second-crash")?;
                expect_file(&source, CHANGED_AFTER_CRASH)?;
                ui.press("ctrl-q")?;
                ui.click("dialog.discard.confirm")
            },
        )?;
        confirm_exit(
            &mut app,
            &[
                ("ui.key_down", "ctrl-q"),
                ("dialog.closed", "discard.confirm"),
                ("document.discarded", ""),
            ],
            coverage,
        )?;
        expect_recovered(&state, &[])?;
        expect_file(&source, CHANGED_AFTER_CRASH)?;

        // A draft is never applied to the file its path now points to. It is saved to a new file.
        io(fs::write(&source, &original), "cannot restore the fixture")?;
        let mut app = launch("redirect-edit")?;
        instance(
            &mut app,
            &directory,
            "redirect-edit",
            &mut evidence,
            coverage,
            |ui| {
                scenarios::open_workspace_main(ui)?;
                scenarios::replace_source_text(ui, BEFORE_REDIRECT)?;
                expect_recovered(&state, &[BEFORE_REDIRECT])
            },
        )?;
        crash(&mut app, &directory, "redirect-edit", &mut evidence)?;
        let other = source.with_file_name("redirected.rs");
        io(fs::copy(&source, &other), "cannot copy the source")?;
        io(fs::remove_file(&source), "cannot remove the source")?;
        io(
            std::os::unix::fs::symlink(&other, &source),
            "cannot replace the source with a symlink",
        )?;
        let copy = directory.join(DRAFT_COPY);
        let mut app = launch("redirect-restore")?;
        instance(
            &mut app,
            &directory,
            "redirect-restore",
            &mut evidence,
            coverage,
            |ui| {
                ui.click(scenarios::RECOVERY_RESTORE)?;
                ui.expect_present(scenarios::DRAFT_SAVE)?;
                ui.checkpoint("draft-refused")?;
                ui.click(scenarios::DRAFT_SAVE)?;
                ui.choose_save_path(None)?;
                ui.expect_present(scenarios::DRAFT_SAVE)?;
                ui.click(scenarios::DRAFT_SAVE)?;
                ui.choose_save_path(Some(DRAFT_COPY))?;
                ui.expect_text_contains("status.message", "Saved the recovered changes")?;
                ui.expect_absent(scenarios::DRAFT_SAVE)?;
                ui.checkpoint("draft-saved-to-new-file")?;
                expect_file(&copy, BEFORE_REDIRECT)?;
                expect_file(&other, &original)?;
                expect_recovered(&state, &[])?;
                ui.press("escape")?;
                ui.expect_absent(scenarios::DRAFT_CLOSE)?;
                ui.press("ctrl-q")
            },
        )?;
        confirm_exit(
            &mut app,
            &[
                ("ui.key_down", "ctrl-q"),
                ("command.executed", "workbench.exit"),
            ],
            coverage,
        )?;

        let corrupt = b"{ \"schema\": 1, \"documents\": [ truncated";
        io(
            fs::write(state.join("recovery.json"), corrupt),
            "cannot damage the recovery file",
        )?;
        let mut app = launch("sixth")?;
        instance(
            &mut app,
            &directory,
            "sixth",
            &mut evidence,
            coverage,
            |ui| {
                ui.click(BOTTOM_OUTPUT)?;
                ui.expect_output_contains("could not be read")?;
                ui.expect_absent(scenarios::RECOVERY_RESTORE)?;
                ui.checkpoint("corrupt-recovery-set-aside")?;
                ui.press("ctrl-q")
            },
        )?;
        confirm_exit(
            &mut app,
            &[
                ("ui.key_down", "ctrl-q"),
                ("command.executed", "workbench.exit"),
            ],
            coverage,
        )?;
        let moved = state.join("recovery.json.corrupt-1");
        if io(fs::read(&moved), "cannot read the quarantined file")? != corrupt {
            return Err(format!(
                "{} does not hold the damaged bytes",
                moved.display()
            ));
        }
        Ok(())
    })();
    finish(
        RECOVERY,
        RECOVERY_PROVES,
        started,
        outcome,
        evidence,
        &directory,
    )
}

const SESSION: &str = "session-restore-across-restart";
const SESSION_PROVES: &str = "after File > Exit the next start reopens the plain Cargo workspace and the configured project, the source tabs in their order, the active tab, each cursor, the active project and its selected target; a deleted project and a deleted file are skipped and named in Output; File > Recent Projects reopens a closed project and removes a deleted one; --no-restore starts with an empty window and keeps the recent projects; no project configuration is written";

/// The source tab, line and column a session leaves its cursor at.
type Cursor = (String, usize, usize);

/// Moves the cursor of the active source document to `line` and `column`
/// with the keyboard and checks the position the editor shows.
fn move_cursor(ui: &mut Ui<'_>, line: usize, column: usize) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    for _ in 1..line {
        ui.press("down")?;
    }
    for _ in 1..column {
        ui.press("right")?;
    }
    ui.expect_text_contains("doc.position", &format!("Ln {line}, Col {column}"))
}

/// Checks that the tab of each cursor shows the cursor where it was left,
/// ending on the first tab.
fn expect_cursors(ui: &mut Ui<'_>, cursors: &[Cursor]) -> Outcome {
    for (tab, line, column) in cursors.iter().rev() {
        ui.click(tab)?;
        ui.expect_selected(tab, true)?;
        ui.expect_focused("doc.source")?;
        ui.expect_text_contains("doc.position", &format!("Ln {line}, Col {column}"))?;
    }
    Ok(())
}

/// Keeps a copy of the state file as `<tag>.state.json`.
fn keep_state(state: &Path, directory: &Path, tag: &str, evidence: &mut Vec<String>) -> Outcome {
    let file = format!("{tag}.state.json");
    io(
        fs::copy(state.join("state.json"), directory.join(&file)),
        "cannot keep the state file",
    )?;
    evidence.push(file);
    Ok(())
}

/// The exit a user makes through File > Exit, as the exit report records it.
const MENU_EXIT: [(&str, &str); 3] = [
    ("ui.mouse_down", ""),
    ("ui.activate", "menu.file.exit"),
    ("command.executed", "workbench.exit"),
];

/// The exit a user makes with Ctrl+Q, as the exit report records it.
const KEY_EXIT: [(&str, &str); 3] = [
    ("ui.key_down", "ctrl-q"),
    ("ui.activate", "key.ctrl-q"),
    ("command.executed", "workbench.exit"),
];

fn run_session(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    coverage: &mut Coverage,
) -> ScenarioReport {
    let started = Instant::now();
    let directory = artifacts.join(SESSION);
    let state = directory.join("state");
    let fixtures = directory.join("fixtures");
    let mut evidence = Vec::new();
    let outcome = (|| {
        let mut app = App::launch(server, setup, &state, &directory, "first")?;
        let metadata = fixtures.join("workspace/.retrowork");
        io(
            fs::remove_dir_all(&metadata),
            "prepare a plain Cargo workspace",
        )?;
        let configuration = fixtures.join("finder-alpha/.retrowork/project.toml");
        let written = io(
            fs::read(&configuration),
            "cannot read a project configuration",
        )?;
        let cursors = instance(
            &mut app,
            &directory,
            "first",
            &mut evidence,
            coverage,
            |ui| {
                scenarios::open_project(ui, "workspace", "workspace")?;
                ui.double_click(&scenarios::project_node("target:app:bin:app"))?;
                ui.expect_text_contains("doc.source", "fn main() {")?;
                ui.double_click(&scenarios::project_node("target:greeter:lib:greeter"))?;
                ui.expect_text_contains("doc.source", "pub fn greeting")?;
                move_cursor(ui, 2, 5)?;
                let tabs = scenarios::source_tabs(ui)?;
                let [main, greeter] = <[String; 2]>::try_from(tabs)
                    .map_err(|tabs| format!("expected two source tabs, found {tabs:?}"))?;
                ui.click(&main)?;
                move_cursor(ui, 2, 9)?;
                ui.click(scenarios::FILES_TAB)?;
                ui.expect_selected(&scenarios::file_node("app/src/main.rs"), true)?;
                scenarios::open_project(ui, "finder-alpha", "alpha")?;
                let folder = "view.projects.tree.node.p2/file:src";
                let reader = "view.projects.tree.node.p2/file:src/reader.rs";
                scenarios::reveal_project_item(ui, folder)?;
                ui.click(folder)?;
                scenarios::reveal_project_item(ui, reader)?;
                ui.double_click(reader)?;
                ui.expect_text("doc.source", "alpha source")?;
                scenarios::open_project(ui, "finder-beta", "beta")?;
                ui.click(&main)?;
                ui.click(&scenarios::project_node("target:app:bin:app"))?;
                ui.expect_selected(&scenarios::project_node("target:app:bin:app"), true)?;
                ui.checkpoint("before-exit")?;
                ui.click("menu.file")?;
                ui.click("menu.file.exit")?;
                Ok(vec![(main, 2, 9), (greeter, 2, 5)])
            },
        )?;
        confirm_exit(&mut app, &MENU_EXIT, coverage)?;
        keep_state(&state, &directory, "first", &mut evidence)?;
        let beta = io(
            fs::canonicalize(fixtures.join("finder-beta")),
            "cannot find the beta project",
        )?;
        let reader = io(
            fs::canonicalize(fixtures.join("finder-alpha/src/reader.rs")),
            "cannot find the alpha source",
        )?;
        io(fs::remove_dir_all(&beta), "cannot delete the beta project")?;
        io(fs::remove_file(&reader), "cannot delete the alpha source")?;

        let mut app = App::launch(server, setup, &state, &directory, "second")?;
        instance(
            &mut app,
            &directory,
            "second",
            &mut evidence,
            coverage,
            |ui| {
                ui.expect_trace(
                    0,
                    &[(
                        "project.restored",
                        "Restored 2 projects; 1 could not be reopened (see Output)",
                    )],
                )?;
                let tabs = scenarios::source_tabs(ui)?;
                let expected: Vec<_> = cursors.iter().map(|(tab, ..)| tab.clone()).collect();
                if tabs != expected {
                    return Err(format!("the source tabs are {tabs:?}, not {expected:?}"));
                }
                ui.expect_selected(&expected[0], true)?;
                ui.expect_selected(&scenarios::project_node("target:app:bin:app"), true)?;
                ui.expect_present("view.projects.tree.node.p2/project")?;
                ui.expect_absent("view.projects.tree.node.p3/project")?;
                ui.click(BOTTOM_OUTPUT)?;
                ui.expect_output_contains(&format!(
                    "Could not reopen project {} from the last session",
                    beta.display()
                ))?;
                ui.expect_output_contains(&format!(
                    "`{}`: the file no longer exists",
                    reader.display()
                ))?;
                expect_cursors(ui, &cursors)?;
                ui.checkpoint("restored")?;

                let alpha = "view.projects.tree.node.p2/project";
                scenarios::reveal_project_item(ui, alpha)?;
                ui.click(alpha)?;
                ui.click("menu.file")?;
                ui.click("menu.file.close-project")?;
                ui.expect_absent("view.projects.tree.node.p2/project")?;
                scenarios::reopen_recent(ui, "finder-alpha", "Opened alpha (")?;
                ui.expect_present("view.projects.tree.node.p3/project")?;
                scenarios::reopen_recent(
                    ui,
                    "finder-beta",
                    "no longer exists; it was removed from Recent Projects",
                )?;
                ui.click("menu.file")?;
                let entries = ui.expect_count(&format!("{}.", scenarios::RECENT_PROJECTS), 2)?;
                if (entries.with_prefix(scenarios::RECENT_PROJECTS).iter())
                    .any(|entry| entry.label.ends_with("/finder-beta"))
                {
                    return Err("the deleted project is still a recent project".into());
                }
                ui.checkpoint("recent-projects")?;
                ui.press("escape")?;
                ui.expect_absent(scenarios::RECENT_PROJECTS)?;
                ui.press("ctrl-q")
            },
        )?;
        confirm_exit(&mut app, &KEY_EXIT, coverage)?;
        keep_state(&state, &directory, "second", &mut evidence)?;

        let mut app = App::launch_with(
            server,
            setup,
            &state,
            &directory,
            "third",
            &["--no-restore"],
        )?;
        instance(
            &mut app,
            &directory,
            "third",
            &mut evidence,
            coverage,
            |ui| {
                ui.click(scenarios::PROJECTS_TAB)?;
                ui.expect_text(
                    "view.projects.tree.empty",
                    "Use File > Open Folder to start.",
                )?;
                ui.expect_count("doc.tab.", 0)?;
                ui.checkpoint("empty-start")?;
                scenarios::reopen_recent(ui, "workspace", "Opened workspace (")?;
                ui.expect_present(&scenarios::project_node("unit:app"))?;
                ui.checkpoint("recent-project-in-empty-start")?;
                ui.press("ctrl-q")
            },
        )?;
        confirm_exit(&mut app, &KEY_EXIT, coverage)?;
        keep_state(&state, &directory, "third", &mut evidence)?;
        if metadata.exists() {
            return Err(format!("{} was created", metadata.display()));
        }
        if io(
            fs::read(&configuration),
            "cannot read a project configuration",
        )? != written
        {
            return Err(format!("{} was changed", configuration.display()));
        }
        Ok(())
    })();
    finish(
        SESSION,
        SESSION_PROVES,
        started,
        outcome,
        evidence,
        &directory,
    )
}

/// Leaves two recent projects behind, then reopens one through broken
/// pointer input in a start with `--no-restore`. The reopening must fail.
fn session_control(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    name: &'static str,
    fault: Fault,
) -> ControlReport {
    let directory = artifacts.join("negative-controls").join(name);
    let state = directory.join("state");
    let result = (|| {
        let mut app = App::launch(server, setup, &state, &directory, "first")?;
        {
            let mut ui = Ui::new(&mut app);
            scenarios::open_project(&mut ui, "finder-alpha", "alpha")?;
            scenarios::open_project(&mut ui, "finder-beta", "beta")?;
            ui.press("ctrl-q")?;
        }
        let status = app.wait_for_exit(Duration::from_secs(600))?;
        if !status.success() {
            return Err(format!("the application exited with {status}"));
        }
        let mut app = App::launch_with(
            server,
            setup,
            &state,
            &directory,
            "second",
            &["--no-restore"],
        )?;
        let outcome = {
            let mut broken = Sabotage::new(&mut app, fault, Duration::from_millis(1500));
            scenarios::reopen_recent(&mut Ui::new(&mut broken), "finder-beta", "Opened beta (")
        };
        app.screenshot("after")?;
        Ok::<_, String>(outcome)
    })();
    let (detected, failure) = match result {
        Ok(Err(failure)) => (true, Some(failure)),
        Ok(Ok(())) => (false, None),
        Err(error) => (false, Some(format!("could not run: {error}"))),
    };
    println!(
        "  {} negative control {name} ({fault:?} in {SESSION})",
        if detected { "PASS" } else { "FAIL" }
    );
    ControlReport {
        name,
        fault: format!("{fault:?}"),
        scenario: SESSION,
        detected,
        failure: failure.map(|text| text.lines().next().unwrap_or_default().to_owned()),
    }
}

/// Waits for the application to quit by itself after the user asked it to,
/// then checks its exit report: the process must exit with success, and the
/// trace it wrote on the way out must show `expected` in order. The controls
/// that trace shows were operated count towards coverage.
fn confirm_exit(app: &mut App<'_>, expected: &[(&str, &str)], coverage: &mut Coverage) -> Outcome {
    let status = app.wait_for_exit(Duration::from_secs(600))?;
    if !status.success() {
        return Err(format!("the application exited with {status}"));
    }
    let report = app.exit_report()?;
    let mut wanted = expected.iter().peekable();
    for event in &report.trace {
        if let Some((kind, detail)) = wanted.peek()
            && event.kind == *kind
            && event.detail.contains(detail)
        {
            wanted.next();
        }
    }
    if let Some((kind, detail)) = wanted.next() {
        return Err(format!(
            "the exit report has no `{kind} {detail}` in the expected order {expected:?}"
        ));
    }
    coverage.inventory.extend(report.inventory);
    coverage.exercised.extend(
        report
            .trace
            .into_iter()
            .filter(|event| event.kind == "ui.activate")
            .map(|event| event.detail),
    );
    Ok(())
}

/// Runs scenarios with deliberately broken input. Each must fail; one that
/// passes means the suite would not notice dead input wiring.
fn run_negative_controls(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    only: Option<&str>,
) -> Vec<ControlReport> {
    let controls = [
        (
            scenarios::DROPPED_SAMPLE_COMMENT,
            Fault::DropKeyboard,
            scenarios::SAMPLE_LANGUAGE,
        ),
        (
            scenarios::DROPPED_COVERAGE,
            Fault::DropPointer,
            scenarios::TEST_COVERAGE,
        ),
        (
            scenarios::DROPPED_CARGO_CHECK,
            Fault::DropPointer,
            scenarios::CARGO_ACTIONS,
        ),
        (
            scenarios::DROPPED_DEPENDENCY_CONFIRM,
            Fault::DropPointer,
            scenarios::CARGO_DEPENDENCY_CHANGES,
        ),
        (
            scenarios::DROPPED_DEPENDENCIES,
            Fault::DropPointer,
            scenarios::CARGO_DEPENDENCIES,
        ),
        (
            scenarios::DROPPED_CARGO_CREATION,
            Fault::DropPointer,
            scenarios::CARGO_CREATION,
        ),
        (
            scenarios::DROPPED_ATTACH,
            Fault::DropKeyboard,
            scenarios::DEBUG_TEST_ATTACH,
        ),
        (
            scenarios::DROPPED_DEBUG_BREAKPOINT,
            Fault::DropPointer,
            scenarios::DEBUG_RUST,
        ),
        (
            scenarios::DROPPED_DEBUG_FRAME,
            Fault::DropPointer,
            scenarios::DEBUG_RUST,
        ),
        (
            scenarios::DROPPED_GUTTER_CLICK,
            Fault::DropPointer,
            scenarios::GUTTER_MARKS,
        ),
        (
            scenarios::DROPPED_FILE_RENAME,
            Fault::DropPointer,
            scenarios::SOURCE_FILES,
        ),
        (
            "dropped-pointer",
            Fault::DropPointer,
            "tree-selection-opens-log",
        ),
        (
            "misaimed-pointer",
            // 40 px lower is a different tree row.
            Fault::MisaimPointer { dx: 0., dy: 40. },
            "tree-selection-opens-log",
        ),
        (
            "dropped-keyboard",
            Fault::DropKeyboard,
            "filter-by-keyboard",
        ),
        (
            "dropped-keyboard-opening-a-project",
            Fault::DropKeyboard,
            "project-open-and-browse",
        ),
        (
            "dropped-pointer-with-an-external-change",
            Fault::DropPointer,
            "external-changes-to-open-source",
        ),
        (
            "dropped-typing-into-rust-source",
            Fault::DropTypedText,
            "rust-syntax-highlighting",
        ),
        (
            "dropped-pointer-restarting-rust-analyzer",
            Fault::DropPointer,
            "rust-analyzer-lifecycle",
        ),
        (
            "dropped-keyboard-navigating-rust",
            Fault::DropKeyboard,
            "rust-analyzer-diagnostics-and-navigation",
        ),
        (
            scenarios::DROPPED_SEMANTIC_SETTING,
            Fault::DropTypedText,
            scenarios::RUST_SEMANTIC_HIGHLIGHTING,
        ),
        (
            scenarios::MISAIMED_MODULE_TREE,
            Fault::MisaimPointer { dx: 0., dy: 24. },
            scenarios::RUST_MODULE_TREE,
        ),
        (
            scenarios::DROPPED_OPEN_CARGO_CHECKOUT,
            Fault::DropKeyboard,
            scenarios::OPEN_CARGO_CHECKOUT,
        ),
        (
            scenarios::DROPPED_OPEN_FOLDER,
            Fault::DropPointer,
            scenarios::OPEN_FOLDER,
        ),
        (
            scenarios::MISAIMED_OPEN_FOLDER,
            Fault::MisaimPointer { dx: 0., dy: 24. },
            scenarios::OPEN_FOLDER,
        ),
        (
            scenarios::DROPPED_MACRO_EXPANSION,
            Fault::DropPointer,
            scenarios::RUST_MACRO_EXPANSION,
        ),
        (
            scenarios::DROPPED_OUTLINE_SHORTCUT,
            Fault::DropKeyboard,
            scenarios::RUST_OUTLINE,
        ),
        (
            "dropped-keyboard-searching-rust-symbols",
            Fault::DropKeyboard,
            scenarios::RUST_SYMBOL_NAVIGATION,
        ),
        (
            scenarios::DROPPED_DEFINITION_CONTROL,
            Fault::DropControl,
            scenarios::RUST_DEFINITION,
        ),
        (
            scenarios::DROPPED_EDIT_DISCLOSURE,
            Fault::DropPointer,
            scenarios::LANGUAGE_EDIT_PREVIEW,
        ),
        (
            "dropped-pointer-applying-language-edit",
            Fault::DropPointer,
            scenarios::LANGUAGE_EDIT_PREVIEW,
        ),
        (
            scenarios::DROPPED_COMPLETION_PICK,
            Fault::DropPointer,
            scenarios::RUST_COMPLETION_IMPORT,
        ),
        (
            scenarios::DROPPED_EXTRACT_SHORTCUT,
            Fault::DropKeyboard,
            scenarios::RUST_EXTRACT_FUNCTION,
        ),
        (
            scenarios::DROPPED_MATCH_ACTION,
            Fault::DropPointer,
            scenarios::RUST_MISSING_ITEMS,
        ),
        (
            scenarios::DROPPED_PROJECT_RELOAD,
            Fault::DropPointer,
            scenarios::PROJECT_REFRESH,
        ),
        (
            scenarios::DROPPED_FORMAT_SHORTCUT,
            Fault::DropKeyboard,
            scenarios::RUST_FORMATTING,
        ),
        (
            "dropped-keyboard-assisting-rust",
            Fault::DropKeyboard,
            "rust-analyzer-assistance",
        ),
        (
            scenarios::DROPPED_GIT_CHANGES,
            Fault::DropKeyboard,
            scenarios::GIT_REVIEW,
        ),
        (
            scenarios::DROPPED_ROW_ICONS,
            Fault::DropKeyboard,
            scenarios::PROJECT_ROW_ICONS,
        ),
        (
            scenarios::DROPPED_GIT_COMMIT,
            Fault::DropPointer,
            scenarios::GIT_REVIEW,
        ),
        (
            scenarios::DROPPED_GIT_REVIEW,
            Fault::DropKeyboard,
            scenarios::GIT_REVIEW,
        ),
        (
            scenarios::DROPPED_MODULE_RETRY,
            Fault::DropPointer,
            scenarios::MODULE_RECOVERY,
        ),
        (
            scenarios::DROPPED_MARKED_EDIT,
            Fault::DropKeyboard,
            scenarios::GIT_MARKS,
        ),
        (
            scenarios::DROPPED_BRANCH_PICKER,
            Fault::DropKeyboard,
            scenarios::GIT_SYNC,
        ),
        (
            scenarios::DROPPED_PROJECT_SEARCH,
            Fault::DropKeyboard,
            scenarios::PROJECT_TEXT_SEARCH,
        ),
        (
            scenarios::DROPPED_PROJECT_REPLACEMENT,
            Fault::DropPointer,
            scenarios::PROJECT_REPLACEMENT,
        ),
        (
            "dropped-keyboard-finding-files",
            Fault::DropKeyboard,
            "file-finder-search-and-open",
        ),
        (
            "dropped-pointer-finding-files",
            Fault::DropPointer,
            "file-finder-search-and-open",
        ),
        (
            "dropped-keyboard-with-live-file-changes",
            Fault::DropKeyboard,
            "file-finder-live-changes",
        ),
        (
            scenarios::DROPPED_LAUNCH_CONFIRMATION,
            Fault::DropPointer,
            scenarios::CARGO_EDITOR_TEST,
        ),
        (
            scenarios::DROPPED_RERUN_SHORTCUT,
            Fault::DropKeyboard,
            scenarios::CURSOR_RUN,
        ),
        (
            scenarios::DROPPED_EVERYDAY_RENAME,
            Fault::DropPointer,
            scenarios::EVERYDAY_RUST,
        ),
        (
            "dropped-pointer-configuring-cargo",
            Fault::DropPointer,
            "cargo-configuration-and-test-results",
        ),
        (
            "dropped-keyboard-configuring-builds",
            Fault::DropKeyboard,
            "configurations-dialog-controls",
        ),
        (
            "dropped-pointer-reconfiguring-rust",
            Fault::DropPointer,
            "rust-analysis-follows-build-configuration",
        ),
        (
            "dropped-pointer-opening-rust-policy",
            Fault::DropPointer,
            scenarios::RUST_POLICY,
        ),
        (
            "dropped-typing-editing-settings",
            Fault::DropTypedText,
            "settings-precedence-and-live-reload",
        ),
        (
            scenarios::DROPPED_SHORTCUT,
            Fault::DropKeyboard,
            scenarios::KEYBOARD_SHORTCUTS,
        ),
        (
            "dropped-keyboard-indenting-and-theming",
            Fault::DropKeyboard,
            "editor-and-appearance-settings",
        ),
        (
            "dropped-typing-editing-appearance",
            Fault::DropTypedText,
            "editor-and-appearance-settings",
        ),
        (
            "dropped-pointer-resizing-docks",
            Fault::DropPointer,
            "dock-layout-controls",
        ),
        (
            scenarios::DROPPED_PANE_DIVIDER,
            Fault::DropPointer,
            scenarios::SIDE_PANES,
        ),
        (
            scenarios::MISAIMED_PANE_DIVIDER,
            // 40 px lower is inside Outline, below its divider and tab.
            Fault::MisaimPointer { dx: 0., dy: 40. },
            scenarios::SIDE_PANES,
        ),
        (
            scenarios::DROPPED_FOLLOWED_TAB,
            Fault::DropPointer,
            scenarios::FOLLOW_FILE,
        ),
        (
            scenarios::MISAIMED_FOLLOWED_TAB,
            // About one tab to the left is the middle of the first project's
            // tab, which names the same file with its folders, clear of its
            // close button.
            Fault::MisaimPointer { dx: -210., dy: 0. },
            scenarios::FOLLOW_FILE,
        ),
        (
            scenarios::DROPPED_PROBLEM_DETAILS,
            Fault::DropKeyboard,
            scenarios::PROBLEM_DETAILS,
        ),
        (
            scenarios::MISAIMED_TOOLBAR_RUN,
            // 28 px left of Run's centre is inside the Run Configuration selector.
            Fault::MisaimPointer { dx: -28., dy: 0. },
            scenarios::TOOLBAR_TARGETS,
        ),
        (
            scenarios::DROPPED_GROUP_TAB,
            Fault::DropPointer,
            scenarios::EDITOR_GROUPS,
        ),
        (
            scenarios::MISAIMED_GROUP_TAB,
            // 80 px right of the centre of the `main.rs` tab is the title of
            // the `notes.rs` tab beside it, clear of its close button.
            Fault::MisaimPointer { dx: 80., dy: 0. },
            scenarios::EDITOR_GROUPS,
        ),
        (
            "misaimed-pointer-opening-settings",
            // 40 px lower is below the menu bar, so the File menu never opens.
            Fault::MisaimPointer { dx: 0., dy: 40. },
            "settings-precedence-and-live-reload",
        ),
    ];
    let mut reports: Vec<_> = controls
        .into_iter()
        .filter(|(_, _, scenario)| only.is_none_or(|only| only == *scenario))
        .map(|(name, fault, scenario)| {
            let directory = artifacts.join("negative-controls").join(name);
            let result = (|| {
                let mut app = launch_shared_app(server, setup, &directory, scenario)?;
                let _target = if name == scenarios::DROPPED_ATTACH {
                    let target = AttachFixture::start(&directory)?;
                    scenarios::prepare_attach_process(&mut Ui::new(&mut app))?;
                    Some(target)
                } else {
                    None
                };
                let run = scenarios::find(scenario)
                    .expect("control scenarios exist")
                    .run;
                let prepared = matches!(
                    scenario,
                    "rust-analyzer-diagnostics-and-navigation"
                        | "rust-analyzer-assistance"
                        | "configurations-dialog-controls"
                );
                let main = prepared
                    .then(|| scenarios::open_workspace_main(&mut Ui::new(&mut app)))
                    .transpose()?;
                if scenario == scenarios::RUST_MODULE_TREE {
                    let mut ui = Ui::new(&mut app);
                    scenarios::open_project(&mut ui, "module-tree", "module-tree")?;
                    scenarios::prepare_module_tree(&mut ui)?;
                }
                if scenario == scenarios::RUST_MACRO_EXPANSION {
                    scenarios::prepare_macro_expansion(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::SAMPLE_LANGUAGE {
                    scenarios::prepare_sample_language(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::RUST_OUTLINE {
                    let mut ui = Ui::new(&mut app);
                    scenarios::select_workspace_main(&mut ui)?;
                    ui.click("doc.source")?;
                    ui.expect_focused("doc.source")?;
                }
                if scenario == scenarios::RUST_SYMBOL_NAVIGATION {
                    scenarios::prepare_rust_symbol_navigation(&mut Ui::new(&mut app))?;
                }
                let definition_pointer = if scenario == scenarios::RUST_DEFINITION {
                    let mut ui = Ui::new(&mut app);
                    scenarios::select_workspace_main(&mut ui)?;
                    scenarios::wait_for_rust_symbol_navigation(&mut ui)?;
                    Some(scenarios::prepare_definition_pointer(&mut ui)?)
                } else {
                    None
                };
                if scenario == scenarios::RUST_SEMANTIC_HIGHLIGHTING {
                    scenarios::open_semantic_settings(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::LANGUAGE_EDIT_PREVIEW {
                    scenarios::select_workspace_main(&mut Ui::new(&mut app))?;
                    scenarios::enlarge_edit_preview(&mut Ui::new(&mut app))?;
                    scenarios::prepare_workspace_rename(&mut Ui::new(&mut app), true)?;
                }
                if scenario == "rust-analyzer-assistance" {
                    scenarios::prepare_rust_assistance(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::RUST_EXTRACT_FUNCTION {
                    scenarios::prepare_rust_extraction(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::RUST_MISSING_ITEMS {
                    scenarios::prepare_match_action(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::PROJECT_REFRESH {
                    scenarios::prepare_project_reload(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::RUST_FORMATTING {
                    scenarios::prepare_rust_formatting(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::RUST_COMPLETION_IMPORT {
                    scenarios::prepare_rust_completion_import(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::RUST_POLICY {
                    let mut ui = Ui::new(&mut app);
                    scenarios::wait_for_policy_fixture(&mut ui)?;
                    ui.click("menu.run")?;
                    ui.expect_present("menu.run.rust-project-settings")?;
                }
                if scenario == scenarios::OPEN_FOLDER {
                    scenarios::prepare_open_folder(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::FOLLOW_FILE {
                    scenarios::prepare_followed_tabs(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::CURSOR_RUN {
                    scenarios::prepare_rerun_shortcut(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::CARGO_EDITOR_TEST {
                    scenarios::request_unsaved_cargo_test(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::EVERYDAY_RUST {
                    scenarios::prepare_everyday_rename(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::SOURCE_FILES {
                    scenarios::prepare_file_rename_control(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::CARGO_DEPENDENCIES {
                    scenarios::open_dependencies(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::CARGO_DEPENDENCY_CHANGES {
                    scenarios::prepare_dependency_change(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::CARGO_ACTIONS {
                    scenarios::prepare_cargo_check(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::TEST_COVERAGE {
                    scenarios::prepare_coverage(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::CARGO_CREATION {
                    scenarios::prepare_cargo_creation(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::TOOLBAR_TARGETS {
                    scenarios::prepare_toolbar_run(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::EDITOR_GROUPS {
                    scenarios::prepare_groups(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::PROBLEM_DETAILS {
                    let mut ui = Ui::new(&mut app);
                    scenarios::prepare_problem_details(&mut ui)?;
                    scenarios::select_problem_by_keyboard(&mut ui)?;
                }
                if name == scenarios::DROPPED_DEBUG_FRAME {
                    scenarios::prepare_debug_frame(&mut Ui::new(&mut app))?;
                } else if name == scenarios::DROPPED_DEBUG_BREAKPOINT {
                    scenarios::prepare_debug(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::GUTTER_MARKS {
                    let mut ui = Ui::new(&mut app);
                    scenarios::select_workspace_main(&mut ui)?;
                    scenarios::prepare_gutter_marks(&mut ui)?;
                }
                if scenario == scenarios::PROJECT_TEXT_SEARCH {
                    scenarios::prepare_project_text_search(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::PROJECT_REPLACEMENT {
                    scenarios::prepare_project_replacement(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::MODULE_RECOVERY {
                    let application = directory.join(scenarios::APPLICATION);
                    io(fs::remove_file(application), "remove the application")?;
                    scenarios::explain_missing_worker(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::GIT_MARKS {
                    scenarios::prepare_git_marks(&mut Ui::new(&mut app))?;
                }
                if name == scenarios::DROPPED_GIT_REVIEW {
                    scenarios::prepare_git_review(&mut Ui::new(&mut app))?;
                }
                if name == scenarios::DROPPED_GIT_COMMIT {
                    scenarios::prepare_git_commit(&mut Ui::new(&mut app))?;
                }
                let outcome = {
                    let mut broken = Sabotage::new(&mut app, fault, Duration::from_millis(1500));
                    let mut ui = Ui::new(&mut broken);
                    match (scenario, main) {
                        (scenarios::KEYBOARD_SHORTCUTS, _) => scenarios::open_by_shortcut(&mut ui),
                        (scenarios::DEBUG_TEST_ATTACH, _) => scenarios::attach_selected_process(&mut ui),
                        (scenarios::CARGO_ACTIONS, _) => scenarios::choose_cargo_check(&mut ui),
                        (scenarios::TEST_COVERAGE, _) => scenarios::choose_coverage(&mut ui),
                        (scenarios::CARGO_DEPENDENCY_CHANGES, _) => {
                            scenarios::confirm_dependency_change(&mut ui)
                        }
                        (scenarios::CARGO_CREATION, _) => scenarios::choose_cargo_binary(&mut ui),
                        (scenarios::PROBLEM_DETAILS, _) => scenarios::open_problem_by_enter(&mut ui),
                        (scenarios::TOOLBAR_TARGETS, _) => scenarios::run_from_toolbar(&mut ui),
                        (scenarios::EDITOR_GROUPS, _) => scenarios::switch_group_tab(&mut ui),
                        (scenarios::GIT_REVIEW, _) if name == scenarios::DROPPED_GIT_CHANGES => {
                            scenarios::open_git_changes(&mut ui)
                        }
                        (scenarios::PROJECT_ROW_ICONS, _) => scenarios::open_git_changes(&mut ui),
                        (scenarios::GIT_REVIEW, _) if name == scenarios::DROPPED_GIT_COMMIT => {
                            scenarios::click_git_commit(&mut ui)
                        }
                        (scenarios::GIT_REVIEW, _) => scenarios::next_git_change(&mut ui),
                        (scenarios::MODULE_RECOVERY, _) => scenarios::retry_modules(&mut ui),
                        (scenarios::GIT_MARKS, _) => scenarios::extend_marked_line(&mut ui),
                        (scenarios::GIT_SYNC, _) => scenarios::open_branch_shortcut(&mut ui),
                        (scenarios::FOLLOW_FILE, _) => scenarios::switch_followed_tab(&mut ui),
                        (scenarios::PROJECT_TEXT_SEARCH, _) => {
                            scenarios::open_project_text_search(&mut ui)
                        }
                        (scenarios::PROJECT_REPLACEMENT, _) => {
                            scenarios::confirm_project_replacement(&mut ui)
                        }
                        ("rust-analyzer-diagnostics-and-navigation", Some(main)) => {
                            scenarios::diagnose_and_navigate_rust(&mut ui, &main)
                        }
                        (scenarios::RUST_MODULE_TREE, _) => scenarios::expand_module_tree(&mut ui),
                        (scenarios::OPEN_CARGO_CHECKOUT, _) => scenarios::request_open_folder(&mut ui),
                        (scenarios::OPEN_FOLDER, _) => scenarios::choose_open_folder(&mut ui),
                        (scenarios::SAMPLE_LANGUAGE, _) => scenarios::comment_sample_language(&mut ui),
                        (scenarios::RUST_MACRO_EXPANSION, _) => {
                            scenarios::choose_macro_expansion(&mut ui)
                        }
                        (scenarios::RUST_OUTLINE, _) => scenarios::toggle_outline_by_shortcut(&mut ui, false),
                        (scenarios::RUST_SYMBOL_NAVIGATION, _) => {
                            scenarios::navigate_rust_symbols(&mut ui)
                        }
                        (scenarios::RUST_DEFINITION, _) => {
                            scenarios::follow_method_definition(&mut ui, definition_pointer.expect("definition pointer prepared"))
                        }
                        (scenarios::RUST_SEMANTIC_HIGHLIGHTING, _) => {
                            scenarios::disable_light_semantic_colors(&mut ui)
                        }
                        (scenarios::LANGUAGE_EDIT_PREVIEW, _)
                            if name == scenarios::DROPPED_EDIT_DISCLOSURE =>
                        {
                            scenarios::set_preview_file_collapsed(&mut ui, true)
                        }
                        (scenarios::LANGUAGE_EDIT_PREVIEW, _) => {
                            scenarios::apply_workspace_rename(&mut ui)
                        }
                        ("rust-analyzer-assistance", _) => {
                            scenarios::request_rust_assistance(&mut ui)
                        }
                        (scenarios::RUST_EXTRACT_FUNCTION, _) => {
                            scenarios::request_rust_extraction(&mut ui)
                        }
                        (scenarios::RUST_MISSING_ITEMS, _) => {
                            scenarios::pick_match_action(&mut ui)
                        }
                        (scenarios::PROJECT_REFRESH, _) => {
                            scenarios::choose_project_reload(&mut ui)
                        }
                        (scenarios::RUST_FORMATTING, _) => {
                            scenarios::format_document_by_shortcut(&mut ui)
                        }
                        (scenarios::CARGO_DEPENDENCIES, _) => {
                            scenarios::expand_dependencies(&mut ui)
                        }
                        (scenarios::RUST_COMPLETION_IMPORT, _) => {
                            scenarios::accept_rust_completion_import(&mut ui)
                        }
                        ("configurations-dialog-controls", _) => {
                            scenarios::edit_workspace_configurations(&mut ui)
                        }
                        (scenarios::RUST_POLICY, _) => scenarios::choose_rust_policy(&mut ui),
                        (scenarios::CURSOR_RUN, _) => scenarios::request_rerun_shortcut(&mut ui),
                        (scenarios::EVERYDAY_RUST, _) => scenarios::apply_everyday_rename(&mut ui),
                        (scenarios::CARGO_EDITOR_TEST, _) => {
                            scenarios::approve_cargo_manifest(&mut ui)
                        }
                        (scenarios::SOURCE_FILES, _) => {
                            scenarios::confirm_file_rename(&mut ui, scenarios::MOVED_MODULE)
                        }
                        (scenarios::DEBUG_RUST, _) if name == scenarios::DROPPED_DEBUG_FRAME => {
                            scenarios::click_debug_caller(&mut ui)
                        }
                        (scenarios::DEBUG_RUST, _) => scenarios::toggle_debug_breakpoint(&mut ui),
                        (scenarios::GUTTER_MARKS, _) => {
                            scenarios::toggle_gutter_mark(&mut ui, true)
                        }
                        _ => run(&mut ui),
                    }
                };
                if scenario == scenarios::EVERYDAY_RUST && outcome.is_err() {
                    scenarios::expect_everyday_rename_unapplied(&mut Ui::new(&mut app))?;
                }
                if name == scenarios::DROPPED_GIT_COMMIT && outcome.is_err() {
                    scenarios::expect_git_commit_undelivered(&mut Ui::new(&mut app))?;
                }
                if scenario == scenarios::MODULE_RECOVERY && outcome.is_err() {
                    scenarios::expect_modules_unread(&mut Ui::new(&mut app))?;
                }
                if name == scenarios::DROPPED_PROJECT_REPLACEMENT && outcome.is_err() {
                    scenarios::expect_project_replacement_pending(&mut Ui::new(&mut app))?;
                }
                if matches!(name, scenarios::DROPPED_DEPENDENCY_CONFIRM | scenarios::DROPPED_CARGO_CHECK | scenarios::DROPPED_COVERAGE | scenarios::MISAIMED_TOOLBAR_RUN)
                    && outcome.is_err()
                {
                    Ui::new(&mut app).expect_no_trace(0, "task.started")?;
                }
                if scenario == scenarios::PROBLEM_DETAILS && outcome.is_err() {
                    scenarios::expect_problem_details_closed(&mut Ui::new(&mut app))?;
                }
                if name == scenarios::DROPPED_ATTACH && outcome.is_err() {
                    Ui::new(&mut app).expect_no_trace(0, "debug.attach")?;
                }
                if scenario == scenarios::SIDE_PANES && outcome.is_err() {
                    Ui::new(&mut app).expect_no_trace(0, "layout.changed")?;
                }
                app.screenshot("after")?;
                Ok::<_, String>(outcome)
            })();
            let (detected, failure) = match result {
                // The scenario failed because of the fault: detected.
                Ok(Err(failure)) => {
                    let expected = match name {
                        scenarios::DROPPED_SEMANTIC_SETTING => {
                            "timed out waiting for `doc.source` to read \"[editor]\""
                        }
                        scenarios::DROPPED_ATTACH | scenarios::DROPPED_PROBLEM_DETAILS => {
                            "trace has no `ui.key_down enter`"
                        }
                        scenarios::MISAIMED_TOOLBAR_RUN => {
                            "trace has no `ui.activate toolbar.projects.run`"
                        }
                        scenarios::DROPPED_GROUP_TAB | scenarios::MISAIMED_GROUP_TAB => {
                            "timed out waiting for `doc.tab.projects.source:"
                        }
                        scenarios::DROPPED_SHORTCUT => "trace has no `ui.activate key.ctrl-alt-shift-k`",
                        scenarios::DROPPED_CARGO_CHECK => "trace has no `ui.activate menu.run.cargo.check`",
                        scenarios::DROPPED_COVERAGE => "trace has no `ui.activate menu.run.cargo.coverage`",
                        scenarios::DROPPED_DEPENDENCY_CONFIRM => {
                            "trace has no `dialog.closed dependency-command.confirm`"
                        }
                        scenarios::DROPPED_DEPENDENCIES => {
                            "trace has no `project.dependency-toggled p1/package:workspace-app/dependencies`"
                        }
                        scenarios::DROPPED_CARGO_CREATION => {
                            "trace has no `ui.activate view.cargo.new-project.input.binary`"
                        }
                        scenarios::DROPPED_GIT_CHANGES | scenarios::DROPPED_ROW_ICONS => {
                            "trace has no `ui.activate key.ctrl-alt-g`"
                        }
                        scenarios::DROPPED_GIT_COMMIT => {
                            "trace has no `ui.activate view.git.changes.input.commit`"
                        }
                        scenarios::DROPPED_GIT_REVIEW => {
                            "trace has no `ui.activate key.ctrl-alt-j`"
                        }
                        scenarios::DROPPED_MODULE_RETRY => {
                            "trace has no `project.source-tree-opened"
                        }
                        scenarios::DROPPED_MARKED_EDIT => {
                            "timed out waiting for Ln 7, Col 9"
                        }
                        scenarios::DROPPED_FOLLOWED_TAB | scenarios::MISAIMED_FOLLOWED_TAB => {
                            "timed out waiting for `view.projects.tree.node.` to show Some(\"p2/"
                        }
                        scenarios::DROPPED_BRANCH_PICKER => {
                            "trace has no `ui.activate key.ctrl-alt-b`"
                        }
                        scenarios::DROPPED_PROJECT_SEARCH => {
                            "trace has no `ui.activate key.ctrl-shift-f`"
                        }
                        scenarios::DROPPED_PROJECT_REPLACEMENT => {
                            "trace has no `ui.activate doc.project-replace.apply`"
                        }
                        "dropped-keyboard-opening-a-project" => {
                            "timed out waiting for `view.projects.tree.node.p1/unit:app`"
                        }
                        "dropped-keyboard-configuring-builds" => {
                            "trace has no `ui.key_down alt-shift-f10`"
                        }
                        scenarios::DROPPED_EDIT_DISCLOSURE => {
                            "trace has no `diff.file-collapsed app/src/main.rs`"
                        }
                        "dropped-pointer-applying-language-edit" => {
                            "trace has no `ui.activate view.language-server.assist.preview.apply`"
                        }
                        "dropped-keyboard-assisting-rust" => {
                            "trace has no `ui.activate key.ctrl-alt-d`"
                        }
                        scenarios::DROPPED_EXTRACT_SHORTCUT => {
                            "trace has no `ui.activate key.alt-enter`"
                        }
                        scenarios::DROPPED_MATCH_ACTION => {
                            "trace has no `ui.activate source.choices.row."
                        }
                        scenarios::DROPPED_PROJECT_RELOAD => {
                            "trace has no `ui.activate menu.project.reload-project`"
                        }
                        scenarios::DROPPED_FORMAT_SHORTCUT => {
                            "trace has no `ui.activate key.alt-shift-f`"
                        }
                        scenarios::DROPPED_COMPLETION_PICK => {
                            "timed out waiting for `status.message`"
                        }
                        scenarios::MISAIMED_MODULE_TREE => {
                            "trace has no `project.source-tree-toggled p1/target:module-tree:lib:module_tree`"
                        }
                        scenarios::DROPPED_OPEN_CARGO_CHECKOUT => "trace has no `dialog.opened folder`",
                        scenarios::DROPPED_OPEN_FOLDER | scenarios::MISAIMED_OPEN_FOLDER => {
                            "trace has no `ui.activate menu.file.open-folder`"
                        }
                        scenarios::DROPPED_MACRO_EXPANSION => {
                            "trace has no `ui.activate menu.code.expand-macro`"
                        }
                        scenarios::DROPPED_SAMPLE_COMMENT => "timed out waiting for `doc.source`",
                        scenarios::DROPPED_OUTLINE_SHORTCUT => {
                            "trace has no `ui.activate key.ctrl-alt-u`"
                        }
                        "dropped-keyboard-searching-rust-symbols" => {
                            "trace has no `ui.activate key.ctrl-t`"
                        }
                        scenarios::DROPPED_DEFINITION_CONTROL => {
                            "trace has no `ui.activate doc.definition-click`"
                        }
                        "dropped-keyboard-navigating-rust" => {
                            "timed out waiting for `doc.position`"
                        }
                        "dropped-pointer-opening-rust-policy" => {
                            "trace has no `ui.activate menu.run.rust-project-settings`"
                        }
                        scenarios::DROPPED_RERUN_SHORTCUT => "trace has no `ui.key_down ctrl-f6`",
                        scenarios::DROPPED_EVERYDAY_RENAME => {
                            "trace has no `ui.activate view.language-server.assist.preview.apply`"
                        }
                        scenarios::DROPPED_LAUNCH_CONFIRMATION => {
                            "timed out waiting for `dialog.save-manifests-before-launch.confirm`"
                        }
                        scenarios::DROPPED_FILE_RENAME => "trace has no `file.renamed",
                        scenarios::DROPPED_PANE_DIVIDER | scenarios::MISAIMED_PANE_DIVIDER => {
                            "timed out waiting for `dock.left-lower` to be 300 high"
                        }
                        scenarios::DROPPED_DEBUG_BREAKPOINT
                        | scenarios::DROPPED_DEBUG_FRAME
                        | scenarios::DROPPED_GUTTER_CLICK => "trace has no `ui.mouse_down",
                        _ => "",
                    };
                    (failure.starts_with(expected), Some(failure))
                }
                Ok(Ok(())) => (false, None),
                // The application did not even start: not evidence of anything.
                Err(error) => (false, Some(format!("could not run: {error}"))),
            };
            println!(
                "  {} negative control {name} ({fault:?} in {scenario})",
                if detected { "PASS" } else { "FAIL" }
            );
            ControlReport {
                name,
                fault: format!("{fault:?}"),
                scenario,
                detected,
                failure: failure.map(|text| text.lines().next().unwrap_or_default().to_owned()),
            }
        })
        .collect();
    let wanted = |scenario| only.is_none_or(|only| only == scenario);
    if wanted(scenarios::SOURCE_TESTS) {
        reports.push(wrong_source_test_control(server, setup, artifacts));
    }
    if wanted(scenarios::EXTERNAL_TERMINAL) {
        for (name, fault) in [
            (scenarios::DROPPED_TERMINAL, Fault::DropPointer),
            (scenarios::DROPPED_TERMINAL_SHORTCUT, Fault::DropKeyboard),
        ] {
            reports.push(terminal_negative_control(
                server, setup, artifacts, name, fault,
            ));
        }
    }
    if wanted(scenarios::INSTALLED_APP) {
        reports.push(packaging::negative_control(server, setup, artifacts));
    }
    if wanted("native-plugin-view") {
        reports.push(stale_frame_control(server, setup, artifacts));
    }
    for (control, name, fault) in [
        (
            &TOOLCHAIN_HEALTH_CONTROL,
            scenarios::DROPPED_TOOLCHAIN_HEALTH,
            Fault::DropPointer,
        ),
        (
            &STATUS_RETRY_CONTROL,
            scenarios::DROPPED_STATUS_RETRY,
            Fault::DropPointer,
        ),
        (
            &STATUS_DETAILS_CONTROL,
            scenarios::MISAIMED_STATUS_DETAILS,
            // 40 px higher is the editor above the status bar.
            Fault::MisaimPointer { dx: 0.0, dy: -40.0 },
        ),
        (
            &LANGUAGE_HEALTH_CONTROL,
            "dropped-pointer-opening-language-server-log",
            Fault::DropPointer,
        ),
        (
            &FIND_CONTROL,
            "dropped-keyboard-finding-and-replacing",
            Fault::DropKeyboard,
        ),
        (
            &FIND_CONTROL,
            "dropped-pointer-finding-and-replacing",
            Fault::DropPointer,
        ),
        (
            &FIND_CONTROL,
            "misaimed-pointer-in-the-find-bar",
            // 40 px lower is below the bar's buttons, inside the editor text.
            Fault::MisaimPointer { dx: 0., dy: 40. },
        ),
        (
            &LINES_CONTROL,
            "dropped-keyboard-editing-lines",
            Fault::DropKeyboard,
        ),
        (
            &LINES_CONTROL,
            "dropped-pointer-editing-lines",
            Fault::DropPointer,
        ),
        (
            &LINES_CONTROL,
            "misaimed-pointer-in-the-edit-menu",
            // One menu row lower: another item, or none, takes the click.
            Fault::MisaimPointer { dx: 0., dy: 24. },
        ),
        (
            &CONTEXT_CONTROL,
            "dropped-pointer-in-context-menus",
            Fault::DropPointer,
        ),
        (
            &CONTEXT_CONTROL,
            "dropped-keyboard-in-context-menus",
            Fault::DropKeyboard,
        ),
        (
            &CONTEXT_CONTROL,
            "misaimed-pointer-in-context-menus",
            // One text line or menu row lower: the right-click leaves the
            // selection, or another item takes the click.
            Fault::MisaimPointer { dx: 0., dy: 24. },
        ),
        (
            &PALETTE_CONTROL,
            "misaimed-pointer-in-the-command-palette",
            // One palette row lower: another entry, or none, takes the click.
            Fault::MisaimPointer { dx: 0., dy: 32. },
        ),
        (
            &OVERWRITE_CONTROL,
            "dropped-pointer-replacing-a-file",
            Fault::DropPointer,
        ),
        (
            &OVERWRITE_CONTROL,
            "misaimed-pointer-in-the-replace-question",
            // 40 px lower is below the question's buttons.
            Fault::MisaimPointer { dx: 0., dy: 40. },
        ),
        (
            &OVERWRITE_CONTROL,
            "misdirected-pointer-to-cancel",
            // The button left of Replace: the question is answered the wrong way.
            Fault::MisaimPointer { dx: -81., dy: 0. },
        ),
        (
            &OVERWRITE_KEY_CONTROL,
            "dropped-keyboard-refusing-a-replacement",
            Fault::DropKeyboard,
        ),
        (
            &HISTORY_CONTROL,
            "dropped-keyboard-walking-history",
            Fault::DropKeyboard,
        ),
    ] {
        if wanted(control.scenario) {
            reports.push(source_control(
                server, setup, artifacts, control, name, fault,
            ));
        }
    }
    if wanted(EDIT_RECOVERY) {
        reports.push(edit_recovery_control(server, setup, artifacts));
    }
    for (name, fault, control) in [
        (
            "dropped-pointer-restoring-recovered-text",
            Fault::DropPointer,
            scenarios::RECOVERY_RESTORE,
        ),
        (
            "dropped-keyboard-restoring-recovered-text",
            Fault::DropKeyboard,
            "escape",
        ),
    ] {
        if wanted(RECOVERY) {
            reports.push(recovery_control(
                server, setup, artifacts, name, fault, control,
            ));
        }
    }
    for (name, fault) in [
        (
            "dropped-pointer-reopening-a-recent-project",
            Fault::DropPointer,
        ),
        (
            "misaimed-pointer-reopening-a-recent-project",
            // One menu row lower: the File menu does not open, or the
            // neighbouring entry is chosen.
            Fault::MisaimPointer { dx: 0., dy: 24. },
        ),
    ] {
        if wanted(SESSION) {
            reports.push(session_control(server, setup, artifacts, name, fault));
        }
    }
    reports
}

/// Misaims the gutter click at the sibling but delivers the Run Test menu click normally.
fn wrong_source_test_control(server: &XServer, setup: &Setup, artifacts: &Path) -> ControlReport {
    use scenarios::{SOURCE_TESTS, WRONG_SOURCE_TEST};
    let directory = artifacts.join("negative-controls").join(WRONG_SOURCE_TEST);
    let result = (|| {
        let mut app = launch_shared_app(server, setup, &directory, SOURCE_TESTS)?;
        let failure = scenarios::detect_wrong_source_test(&mut app)?;
        app.screenshot("after")?;
        Ok(failure)
    })();
    println!(
        "  {} negative control {WRONG_SOURCE_TEST}",
        if result.is_ok() { "PASS" } else { "FAIL" }
    );
    ControlReport {
        name: WRONG_SOURCE_TEST,
        fault: "Pointer landed on the sibling test".into(),
        scenario: SOURCE_TESTS,
        detected: result.is_ok(),
        failure: Some(
            result
                .unwrap_or_else(|error| error)
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned(),
        ),
    }
}

fn terminal_negative_control(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    name: &'static str,
    fault: Fault,
) -> ControlReport {
    let scenario = scenarios::EXTERNAL_TERMINAL;
    let directory = artifacts.join("negative-controls").join(name);
    let result = (|| {
        let mut app = launch_shared_app(server, setup, &directory, scenario)?;
        let context = fault == Fault::DropPointer;
        let mark = {
            let mut ui = Ui::new(&mut app);
            if context {
                scenarios::open_terminal_context(&mut ui)?;
            } else {
                ui.visible(&scenarios::project_node("project"))?;
            }
            ui.trace_mark()?
        };
        let missed = {
            let mut input = Sabotage::new(&mut app, fault, Duration::from_millis(1200));
            let mut ui = Ui::new(&mut input);
            if context {
                scenarios::launch_from_terminal_context(&mut ui)
            } else {
                scenarios::launch_terminal_shortcut(&mut ui)
            }
        };
        Ui::new(&mut app).expect_no_trace(mark, "terminal.started")?;
        app.screenshot("after")?;
        Ui::new(&mut app).expect_file("terminal-receipts", "")?;
        missed
    })();
    let failure = result.err();
    let detected = failure
        .as_ref()
        .is_some_and(|error| error.starts_with("trace has no `terminal.started"));
    ControlReport {
        name,
        fault: format!("{fault:?}"),
        scenario,
        detected,
        failure,
    }
}

/// A negative control for a scenario that works in the active source: the
/// source is opened and set up with working input, then the steps run with
/// broken input.
struct SourceControl {
    scenario: &'static str,
    /// Parts of the ids a failure must name. A failure before the steps, such
    /// as a project that did not open, would not show that input is checked.
    named: &'static [&'static str],
    /// Brings the source to where the steps start.
    prepare: fn(&mut Ui<'_>) -> Outcome,
    steps: fn(&mut Ui<'_>) -> Outcome,
}

/// The controls of the find scenario: the bar and the editor's state.
const FIND_CONTROL: SourceControl = SourceControl {
    scenario: "find-replace-and-go-to-line",
    named: &[
        "doc.find.",
        "doc.goto.",
        "doc.source",
        "doc.save-state",
        "doc.position",
        "doc.selection",
    ],
    prepare: scenarios::prepare_find_matches,
    steps: scenarios::step_through_matches,
};

/// The controls of the line editing scenario: the Edit menu and the text.
const LINES_CONTROL: SourceControl = SourceControl {
    scenario: "line-editing-and-brackets",
    named: &["menu.edit.", "doc.source", "doc.position", "doc.selection"],
    prepare: scenarios::prepare_line_source,
    steps: scenarios::indent_and_comment_lines,
};

/// The controls of the context menu scenario: the editor's menu and the
/// text it acts on.
const CONTEXT_CONTROL: SourceControl = SourceControl {
    scenario: "context-menus",
    named: &[
        "context.",
        "doc.source",
        "doc.selection",
        "doc.position",
        "doc.caret",
    ],
    prepare: |ui| ui.click("doc.source"),
    steps: scenarios::cut_copy_and_paste_by_context_menu,
};

/// The controls of the command palette scenario: its field and rows.
const PALETTE_CONTROL: SourceControl = SourceControl {
    scenario: "command-palette",
    named: &["palette.", "doc.selection"],
    prepare: scenarios::prepare_line_source,
    steps: scenarios::pick_palette_rows,
};

/// The controls of the navigation history scenario: the Go menu and the
/// place the editor shows.
const HISTORY_CONTROL: SourceControl = SourceControl {
    scenario: "navigation-history",
    named: &["menu.go", "doc.position"],
    prepare: scenarios::prepare_navigation_history,
    steps: scenarios::walk_navigation_history,
};

/// The controls of the overwrite scenario that use the pointer on its question.
const OVERWRITE_CONTROL: SourceControl = SourceControl {
    scenario: "save-as-overwrite",
    named: &["dialog.overwrite.", "doc.save-state"],
    prepare: scenarios::ask_to_replace,
    steps: scenarios::agree_to_replace,
};

/// The overwrite question answered from the keyboard.
const OVERWRITE_KEY_CONTROL: SourceControl = SourceControl {
    scenario: "save-as-overwrite",
    named: &["dialog.overwrite."],
    prepare: scenarios::ask_to_replace,
    steps: scenarios::escape_the_replace_question,
};

/// Drops only the new Project Health menu item activation.
const TOOLCHAIN_HEALTH_CONTROL: SourceControl = SourceControl {
    scenario: scenarios::PROJECT_TOOLCHAIN,
    named: &["dock.bottom.tab.projects.health", "projects.show-health"],
    prepare: |ui| ui.click("menu.project"),
    steps: scenarios::choose_toolchain_health,
};

/// Drops the click on the log command after Tools is open.
const LANGUAGE_HEALTH_CONTROL: SourceControl = SourceControl {
    scenario: scenarios::LANGUAGE_HEALTH,
    named: &["dock.bottom.tab.language-server.log"],
    prepare: scenarios::open_tools_during_analysis,
    steps: scenarios::open_language_server_log,
};

/// Drops the Check now click after a compiler error in the second workspace.
/// Points beside the Cargo status after the compiler error, so its scope stays hidden.
const STATUS_DETAILS_CONTROL: SourceControl = SourceControl {
    scenario: scenarios::RUST_STATUS,
    named: &["status.cargo"],
    prepare: scenarios::prepare_status_retry,
    steps: scenarios::read_check_failure,
};

const STATUS_RETRY_CONTROL: SourceControl = SourceControl {
    scenario: scenarios::RUST_STATUS,
    named: &["status.check-now"],
    prepare: scenarios::prepare_status_retry,
    steps: scenarios::retry_status_check,
};

/// Opens a source, prepares it with working input, then runs the control's
/// steps with broken input. Only a failure that names one of the control's
/// parts counts.
fn source_control(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    control: &SourceControl,
    name: &'static str,
    fault: Fault,
) -> ControlReport {
    let scenario = control.scenario;
    let directory = artifacts.join("negative-controls").join(name);
    let result = (|| {
        let mut app = launch_shared_app(server, setup, &directory, scenario)?;
        {
            let mut ui = Ui::new(&mut app);
            if scenario == scenarios::LANGUAGE_HEALTH {
                scenarios::open_health_main(&mut ui)?;
            } else if scenario == scenarios::PROJECT_TOOLCHAIN {
                scenarios::select_workspace_main(&mut ui)?;
            } else if scenario != scenarios::RUST_STATUS {
                scenarios::open_workspace_main(&mut ui)?;
            }
            (control.prepare)(&mut ui)?;
        }
        let outcome = {
            let mut broken = Sabotage::new(&mut app, fault, Duration::from_millis(1500));
            (control.steps)(&mut Ui::new(&mut broken))
        };
        app.screenshot("after")?;
        Ok::<_, String>(outcome)
    })();
    let (detected, failure) = match result {
        Ok(Err(failure)) => {
            let first = failure.lines().next().unwrap_or_default().to_owned();
            (
                control.named.iter().any(|part| first.contains(part)),
                Some(first),
            )
        }
        Ok(Ok(())) => (false, None),
        Err(error) => (false, Some(format!("could not run: {error}"))),
    };
    println!(
        "  {} negative control {name} ({fault:?} in {scenario})",
        if detected { "PASS" } else { "FAIL" }
    );
    ControlReport {
        name,
        fault: format!("{fault:?}"),
        scenario,
        detected,
        failure,
    }
}

/// Drops only the Apply click after the keyboard opens the refactoring preview.
fn edit_recovery_control(server: &XServer, setup: &Setup, artifacts: &Path) -> ControlReport {
    let name = scenarios::DROPPED_EDIT_RECOVERY;
    let directory = artifacts.join("negative-controls").join(name);
    let fault = Fault::DropPointer;
    let result = (|| {
        let mut app = launch_shared_app(server, setup, &directory, EDIT_RECOVERY)?;
        {
            let mut ui = Ui::new(&mut app);
            prepare_interrupted_edit(&mut ui)?;
            ui.visible(scenarios::EDIT_APPLY)?;
        }
        let failure = {
            let mut broken = Sabotage::new(&mut app, fault, Duration::from_millis(1500));
            scenarios::start_workspace_refactor(&mut Ui::new(&mut broken))
        };
        let failure = match failure {
            Err(reason) if !reason.contains("trace has no `ui.activate") => return Err(reason),
            failure => failure,
        };
        Ui::new(&mut app).expect_present(scenarios::EDIT_APPLY)?;
        if directory.join(EDIT_PAUSE).exists() {
            return Err("the refactor reached the disk despite the dropped click".into());
        }
        app.screenshot("after")?;
        Ok::<_, String>(failure)
    })();
    let (detected, failure) = match result {
        Ok(Err(reason)) => (true, Some(reason)),
        Ok(Ok(())) => (false, None),
        Err(reason) => (false, Some(reason)),
    };
    println!(
        "  {} negative control {name}",
        if detected { "PASS" } else { "FAIL" }
    );
    ControlReport {
        name,
        fault: format!("{fault:?}"),
        scenario: EDIT_RECOVERY,
        detected,
        failure,
    }
}

/// Leaves recovered text behind with a forced termination, then answers the
/// next start's recovery dialog through broken input. The restore must fail.
fn recovery_control(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    name: &'static str,
    fault: Fault,
    control: &str,
) -> ControlReport {
    let directory = artifacts.join("negative-controls").join(name);
    let state = directory.join("state");
    let result = (|| {
        let mut app = App::launch(server, setup, &state, &directory, "first")?;
        let resource = {
            let mut ui = Ui::new(&mut app);
            let resource = scenarios::open_workspace_main(&mut ui)?;
            scenarios::replace_source_text(&mut ui, BEFORE_FIRST_CRASH)?;
            resource
        };
        expect_recovered(&state, &[BEFORE_FIRST_CRASH])?;
        app.kill()?;
        let mut app = App::launch(server, setup, &state, &directory, "second")?;
        let outcome = {
            let mut broken = Sabotage::new(&mut app, fault, Duration::from_millis(1500));
            scenarios::restore_recovered_source(
                &mut Ui::new(&mut broken),
                &resource,
                control,
                BEFORE_FIRST_CRASH,
                "Modified",
            )
        };
        app.screenshot("after")?;
        Ok::<_, String>(outcome)
    })();
    let (detected, failure) = match result {
        Ok(Err(failure)) => (true, Some(failure)),
        Ok(Ok(())) => (false, None),
        Err(error) => (false, Some(format!("could not run: {error}"))),
    };
    println!(
        "  {} negative control {name} ({fault:?} in {RECOVERY})",
        if detected { "PASS" } else { "FAIL" }
    );
    ControlReport {
        name,
        fault: format!("{fault:?}"),
        scenario: RECOVERY,
        detected,
        failure: failure.map(|text| text.lines().next().unwrap_or_default().to_owned()),
    }
}

/// Holds old pixels across real input and requires the frame check to reject them.
fn stale_frame_control(server: &XServer, setup: &Setup, artifacts: &Path) -> ControlReport {
    let directory = artifacts.join("negative-controls/stale-pixels");
    let result = (|| {
        let mut app = App::launch(server, setup, &directory.join("state"), &directory, "app")?;
        let mut ui = Ui::new(&mut app);
        scenarios::open_native_sample(&mut ui)?;
        app.screenshot("before")?;
        let before = app.snapshot()?;
        let (width, height, pixels) = app.capture_pixels()?;
        if !retrowork_testkit::e2e::pixels_match_frame(&pixels, width, height, &before) {
            return Err("could not establish the initial painted frame".to_owned());
        }
        let mut ui = Ui::new(&mut app);
        ui.click("view.sample.counter.increment")?;
        ui.expect_text("view.sample.counter.value", "Count: 1")?;
        let after = app.snapshot()?;
        let detected = !retrowork_testkit::e2e::pixels_match_frame(&pixels, width, height, &after);
        app.screenshot("after")?;
        Ok::<_, String>(detected)
    })();
    let detected = matches!(result, Ok(true));
    println!(
        "  {} negative control stale-pixels",
        if detected { "PASS" } else { "FAIL" }
    );
    ControlReport {
        name: "stale-pixels",
        fault: "Previous painted frame paired with current semantics".into(),
        scenario: "native-plugin-view",
        detected,
        failure: result.err(),
    }
}
