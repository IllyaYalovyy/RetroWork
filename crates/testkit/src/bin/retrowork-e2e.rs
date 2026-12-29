//! End-to-end runner: drives the real demo executable in a real window.
//!
//! A full run covers the native scenarios, one for each everyday Rust
//! workflow. The installed application is checked only when it is asked for
//! with `--only installed-application`.
//!
//! Exit status: 0 when every scenario passed; 1 when a scenario failed; 2 when
//! the environment cannot run UI tests (the message says what is missing). It
//! never reports success for something it did not run.

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use retrowork_testkit::{
    driver::{Outcome, Ui},
    e2e::{App, InputBackend, Restarts, Setup, XServer, copy_dir, io, save_state},
    evidence,
    scenarios::{self, NATIVE, NativeRun, NativeScenario, Steps},
};
use serde::Serialize;

#[path = "retrowork-e2e/packaging.rs"]
mod packaging;

const USAGE: &str = "\
Drives the RetroWork demo executable through its real window.

Usage: retrowork-e2e [OPTIONS]

Options:
  --input <xtest|injected>   How input is delivered [default: xtest]
                             xtest:    X server events (operating-system input)
                             injected: events handed to the window in-process
  --only <SCENARIO>          Run this scenario, such as installed-application;
                             repeat it to run several
  --shard <INDEX/COUNT>      Run part of the chosen scenarios (1-based, e.g. 2/4)
                             Use a separate display and artifacts directory per shard
  --artifacts <DIR>          Where evidence is written [default: target/e2e]
  --packages <DIR>           Packages the application loads [default: ./packages]
  --fixtures <DIR>           Projects each instance can open as fixtures/<name>
                             [default: ./fixtures/projects]
  --list                     List scenarios and exit
  -h, --help                 Print this help

Environment:
  RETROWORK_E2E_DISPLAY      Use this X display instead of starting a nested Xwayland
";

struct Args {
    input: InputBackend,
    /// The chosen scenarios; none for the whole suite.
    only: Vec<String>,
    shard: Option<Shard>,
    list: bool,
    artifacts: Option<PathBuf>,
    packages: PathBuf,
    fixtures: PathBuf,
}

struct Shard {
    index: usize,
    count: usize,
}

impl Shard {
    fn parse(value: &str) -> Result<Self, String> {
        let invalid =
            || format!("invalid shard `{value}`; expected INDEX/COUNT with 1 <= INDEX <= COUNT");
        let (index, count) = value.split_once('/').ok_or_else(invalid)?;
        let index = index.parse::<usize>().map_err(|_| invalid())?;
        let count = count.parse::<usize>().map_err(|_| invalid())?;
        if index == 0 || index > count {
            return Err(invalid());
        }
        Ok(Self { index, count })
    }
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

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => return ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("retrowork-e2e: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if args.list {
        for scenario in selected_scenarios(&args) {
            println!("{:<44} {}", scenario.name, scenario.proves);
        }
        return ExitCode::SUCCESS;
    }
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
        only: Vec::new(),
        shard: None,
        list: false,
        artifacts: None,
        packages: PathBuf::from("packages"),
        fixtures: PathBuf::from("fixtures/projects"),
    };
    let mut raw = std::env::args().skip(1);
    while let Some(arg) = raw.next() {
        let mut value = |name: &str| raw.next().ok_or_else(|| format!("`{name}` needs a value"));
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(None);
            }
            "--list" => args.list = true,
            "--input" => {
                args.input = match value("--input")?.as_str() {
                    "xtest" => InputBackend::XTest,
                    "injected" => InputBackend::Injected,
                    other => return Err(format!("unknown input backend `{other}`")),
                }
            }
            "--only" => args.only.push(value("--only")?),
            "--shard" => args.shard = Some(Shard::parse(&value("--shard")?)?),
            "--artifacts" => args.artifacts = Some(value("--artifacts")?.into()),
            "--packages" => args.packages = value("--packages")?.into(),
            "--fixtures" => args.fixtures = value("--fixtures")?.into(),
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    let unknown = |only: &&String| scenarios::native(only).is_none();
    if let Some(only) = args.only.iter().find(unknown) {
        return Err(format!("no scenario `{only}`; see --list"));
    }
    if selected_scenarios(&args).next().is_none() {
        return Err("this shard has no scenarios; use fewer shards".into());
    }
    Ok(Some(args))
}

/// The native scenarios of this run in registry order: those named by
/// `--only`, or all but the installed application, which runs on its own and
/// appears only in a listing of the whole suite. A shard keeps the scenarios
/// whose position in that order falls to it.
fn selected_scenarios(args: &Args) -> impl Iterator<Item = &'static NativeScenario> + '_ {
    NATIVE
        .iter()
        .copied()
        .filter(|scenario| {
            if args.only.is_empty() {
                !scenario.is_installed() || (args.list && args.shard.is_none())
            } else {
                args.only.iter().any(|only| only == scenario.name)
            }
        })
        .enumerate()
        .filter(|(position, _)| {
            args.shard
                .as_ref()
                .is_none_or(|shard| position % shard.count == shard.index - 1)
        })
        .map(|(_, scenario)| scenario)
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
        named_packages: None,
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
    let started_unix_seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |now| now.as_secs());
    let mut reports = Vec::new();
    for scenario in selected_scenarios(&args) {
        reports.push(run_scenario(&server, &setup, &artifacts, scenario));
    }
    if let Some(installation) = reports.iter_mut().find(|report| {
        scenarios::native(&report.name).is_some_and(NativeScenario::is_installed)
            && report.status == "passed"
    }) {
        match packaging::remove(&setup, &artifacts.join(&installation.name)) {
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

    let passed = !reports.is_empty() && reports.iter().all(|report| report.status == "passed");
    let report = Report {
        schema: 1,
        tier: "rendered-window-e2e",
        input: setup.input.name(),
        operating_system_input: setup.input == InputBackend::XTest,
        display_kind: server.kind,
        display: server.display.clone(),
        renderer,
        application: setup.demo.display().to_string(),
        started_unix_seconds,
        duration_ms: started.elapsed().as_millis(),
        passed,
        scenarios: reports,
    };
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
    println!(
        "retrowork-e2e: {} scenarios, {failed} failed; duration: {} ms; report: {}",
        report.scenarios.len(),
        report.duration_ms,
        report_path.display()
    );
    Ok(report.passed)
}

/// Runs `scenario` with its own evidence folder in `artifacts` and reports
/// how it went.
fn run_scenario(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    scenario: &NativeScenario,
) -> ScenarioReport {
    let started = Instant::now();
    // The installed application runs for other reasons than the packages it uses.
    let setup = &Setup {
        named_packages: (!scenario.is_installed()).then_some(scenario.crates),
        ..setup.clone()
    };
    let directory = artifacts.join(scenario.name);
    let mut evidence = Vec::new();
    let outcome = match scenario.run {
        NativeRun::Fresh(steps)
        | NativeRun::GitProject(steps)
        | NativeRun::DebugProject(steps)
        | NativeRun::OtherComputer(steps) => run_once(
            server,
            setup,
            &directory,
            &scenario.run,
            steps,
            &mut evidence,
        ),
        NativeRun::Restarts(steps) => {
            let mut run = Restarts {
                server,
                setup,
                directory: directory.clone(),
                evidence: Vec::new(),
            };
            let outcome = steps(&mut run);
            evidence = run.evidence;
            outcome
        }
        NativeRun::Installed { bundled, external } => {
            packaging::run(server, setup, &directory, bundled, external, &mut evidence)
        }
    };
    if let NativeRun::OtherComputer(_) = scenario.run {
        scenarios::end_computer(&directory);
    }
    finish(scenario, started, outcome, evidence, &directory)
}

/// Reports `scenario` with the files it saved in `directory`. A run whose
/// steps passed fails here when a declared checkpoint is missing or a
/// checkpoint lacks its screenshot, state snapshot or trace.
fn finish(
    scenario: &NativeScenario,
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
    let outcome = outcome.and_then(|()| {
        let names: Vec<&str> = evidence.iter().map(String::as_str).collect();
        evidence::scenario_files(directory, scenario, &names)
            .map(drop)
            .map_err(|problems| format!("incomplete evidence: {}", problems.join("; ")))
    });
    let (name, duration) = (scenario.name, started.elapsed());
    match &outcome {
        Ok(()) => println!("  PASS {name} ({duration:.1?})"),
        Err(error) => println!("  FAIL {name} ({duration:.1?})\n       {error}"),
    }
    ScenarioReport {
        name: name.to_owned(),
        proves: scenario.proves.to_owned(),
        status: if outcome.is_ok() { "passed" } else { "failed" },
        duration_ms: duration.as_millis(),
        error: outcome.err(),
        evidence,
    }
}

/// Starts the application for a scenario that runs in one instance, as
/// `run` says, with a saved project session when it starts from an open
/// project.
fn launch_once<'a>(
    server: &'a XServer,
    setup: &Setup,
    directory: &Path,
    run: &NativeRun,
) -> Outcome<App<'a>> {
    let state = directory.join("state");
    let (workspace, open) = match run {
        NativeRun::GitProject(_) => {
            let workspace = directory.join("git-project");
            scenarios::seed_git(&workspace)?;
            let open = serde_json::json!([{ "root": workspace }]);
            (workspace, open)
        }
        NativeRun::DebugProject(_) => {
            let workspace = directory.join("fixtures/debug-rust");
            let open = serde_json::json!([{ "root": workspace }]);
            (workspace, open)
        }
        NativeRun::OtherComputer(_) => {
            let (demo, configure) = scenarios::seed_computer(directory, setup)?;
            let setup = Setup {
                demo,
                ..setup.clone()
            };
            return App::launch_configured(server, &setup, &state, directory, "app", configure);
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
    if let NativeRun::DebugProject(_) = run {
        let mut layout = retrowork_platform::DockLayout::default();
        // Room for every problem of the scenario at once.
        layout.bottom.size = 320.;
        saved["layout"] = serde_json::to_value(layout).map_err(|error| error.to_string())?;
    }
    io(
        retrowork_platform::StateStore::new(
            retrowork_platform::here().files(),
            state.join("state.json"),
        )
        .save(&saved),
        "seed the saved project session",
    )?;
    App::launch(server, setup, &state, directory, "app")
}

/// Starts the application as `run` says, performs `steps` and saves the
/// final state, pass or fail, adding the saved files to `evidence`.
fn run_once(
    server: &XServer,
    setup: &Setup,
    directory: &Path,
    run: &NativeRun,
    steps: Steps,
    evidence: &mut Vec<String>,
) -> Outcome {
    let mut app = launch_once(server, setup, directory, run)?;
    println!("       started in {:.1?}", app.startup);
    let outcome = steps(&mut Ui::new(&mut app));
    let last = if outcome.is_ok() { "final" } else { "failure" };
    let shot = app.screenshot(last);
    save_state(&mut app, directory, "app", evidence);
    evidence.extend(app.screenshots().iter().cloned());
    outcome.and(shot.map(drop))
}
