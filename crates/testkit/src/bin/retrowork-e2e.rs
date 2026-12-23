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
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use retrowork_testkit::{
    driver::{Outcome, Ui, UiDriver},
    e2e::{App, InputBackend, Setup, XServer, copy_dir},
    scenarios::{self, BOTTOM_OUTPUT, SCENARIOS, Scenario},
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
  --only <SCENARIO>          Run one scenario, such as installed-application
  --shard <INDEX/COUNT>      Run part of the native suite (1-based, e.g. 2/4)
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
    only: Option<String>,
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
        for (name, proves) in selected_scenarios(&args) {
            println!("{name:<44} {proves}");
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
        only: None,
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
            "--only" => args.only = Some(value("--only")?),
            "--shard" => args.shard = Some(Shard::parse(&value("--shard")?)?),
            "--artifacts" => args.artifacts = Some(value("--artifacts")?.into()),
            "--packages" => args.packages = value("--packages")?.into(),
            "--fixtures" => args.fixtures = value("--fixtures")?.into(),
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    if args.only.is_some() && args.shard.is_some() {
        return Err("--only and --shard cannot be used together".into());
    }
    if let Some(only) = &args.only
        && !scenarios::find(only).is_some_and(|scenario| scenario.native)
        && only != SESSION
    {
        return Err(format!("no scenario `{only}`; see --list"));
    }
    if selected_scenarios(&args).next().is_none() {
        return Err("this shard has no scenarios; use fewer shards".into());
    }
    Ok(Some(args))
}

/// Partitions the default suite in its existing order, including session restore.
/// Packaging remains a separate run and appears in the unfiltered listing.
fn selected_scenarios(args: &Args) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
    SCENARIOS
        .iter()
        .filter(|scenario| scenario.native)
        .map(|scenario| (scenario.name, scenario.proves))
        .chain([(SESSION, SESSION_PROVES)])
        .filter(|(name, _)| {
            args.only.as_deref().map_or(
                *name != scenarios::INSTALLED_APP || (args.list && args.shard.is_none()),
                |only| only == *name,
            )
        })
        .enumerate()
        .filter(|(position, _)| {
            args.shard
                .as_ref()
                .is_none_or(|shard| position % shard.count == shard.index - 1)
        })
        .map(|(_, scenario)| scenario)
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
    let started_unix_seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |now| now.as_secs());
    let mut reports = Vec::new();
    for (name, _) in selected_scenarios(&args) {
        if name == SESSION {
            reports.push(run_session(&server, &setup, &artifacts));
            continue;
        }
        let scenario = scenarios::find(name).expect("selected scenario is registered");
        let report = if name == scenarios::INSTALLED_APP {
            packaging::run(&server, &setup, &artifacts, scenario)
        } else {
            run_shared(&server, &setup, &artifacts, scenario)
        };
        reports.push(report);
    }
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

    let passed = !reports.is_empty() && reports.iter().all(|report| report.status == "passed");
    let mut report = Report {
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
    println!(
        "retrowork-e2e: {} scenarios, {failed} failed; duration: {} ms; report: {}",
        report.scenarios.len(),
        report.duration_ms,
        report_path.display()
    );
    Ok(report.passed)
}

/// Saves the last frame's elements and the event trace next to the
/// screenshots.
fn save_state(app: &mut App<'_>, directory: &Path, tag: &str, evidence: &mut Vec<String>) {
    if let Ok(snapshot) = app.snapshot()
        && let Ok(json) = serde_json::to_vec_pretty(&snapshot)
        && fs::write(directory.join(format!("{tag}.snapshot.json")), json).is_ok()
    {
        evidence.push(format!("{tag}.snapshot.json"));
    }
    if let Ok(trace) = app.trace_since(0)
        && let Ok(json) = serde_json::to_vec_pretty(&trace)
        && fs::write(directory.join(format!("{tag}.trace.json")), json).is_ok()
    {
        evidence.push(format!("{tag}.trace.json"));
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

/// Starts the application for `scenario`, with a saved project session when
/// the scenario starts from an open project.
fn launch_shared_app<'a>(
    server: &'a XServer,
    setup: &Setup,
    directory: &Path,
    scenario: &str,
) -> Outcome<App<'a>> {
    let state = directory.join("state");
    let (workspace, open) = match scenario {
        scenarios::PROJECT_TEXT_SEARCH => {
            return App::launch_configured(server, setup, &state, directory, "app", |command| {
                command.env(
                    "RETROWORK_TEST_PAUSE_SEARCH",
                    directory.join(scenarios::SEARCH_PAUSE),
                );
            });
        }
        scenarios::GIT_REVIEW => {
            let workspace = directory.join("git-project");
            scenarios::seed_git(&workspace)?;
            let open = serde_json::json!([{ "root": workspace }]);
            (workspace, open)
        }
        scenarios::DEBUG_RUST => {
            let workspace = directory.join("fixtures/debug-rust");
            let open = serde_json::json!([{ "root": workspace }]);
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
    if scenario == scenarios::DEBUG_RUST {
        let mut layout = retrowork_platform::DockLayout::default();
        // Room for every problem of the scenario at once.
        layout.bottom.size = 320.;
        saved["layout"] = serde_json::to_value(layout).map_err(|error| error.to_string())?;
    }
    io(
        retrowork_platform::StateStore::new(state.join("state.json")).save(&saved),
        "seed the saved project session",
    )?;
    App::launch(server, setup, &state, directory, "app")
}

fn run_shared(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    scenario: &Scenario,
) -> ScenarioReport {
    let started = Instant::now();
    let directory = artifacts.join(scenario.name);
    let mut evidence = Vec::new();
    let outcome = (|| {
        let mut app = launch_shared_app(server, setup, &directory, scenario.name)?;
        println!("       started in {:.1?}", app.startup);
        let outcome = (scenario.run)(&mut Ui::new(&mut app));
        // Evidence of the final state, pass or fail.
        let last = if outcome.is_ok() { "final" } else { "failure" };
        let shot = app.screenshot(last);
        save_state(&mut app, &directory, "app", &mut evidence);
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

/// Runs `steps` against one application instance tagged `tag` and keeps its
/// evidence: screenshots get the tag as prefix so later instances keep them.
fn instance<T>(
    app: &mut App<'_>,
    directory: &Path,
    tag: &str,
    evidence: &mut Vec<String>,
    steps: impl FnOnce(&mut Ui<'_>) -> Outcome<T>,
) -> Outcome<T> {
    let result = steps(&mut Ui::new(app));
    if result.is_err() {
        let _ = app.screenshot("failure");
    }
    save_state(app, directory, tag, evidence);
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

fn run_session(server: &XServer, setup: &Setup, artifacts: &Path) -> ScenarioReport {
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
        let cursors = instance(&mut app, &directory, "first", &mut evidence, |ui| {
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
        })?;
        confirm_exit(&mut app, &MENU_EXIT)?;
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
        instance(&mut app, &directory, "second", &mut evidence, |ui| {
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
        })?;
        confirm_exit(&mut app, &KEY_EXIT)?;
        keep_state(&state, &directory, "second", &mut evidence)?;

        let mut app = App::launch_with(
            server,
            setup,
            &state,
            &directory,
            "third",
            &["--no-restore"],
        )?;
        instance(&mut app, &directory, "third", &mut evidence, |ui| {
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
        })?;
        confirm_exit(&mut app, &KEY_EXIT)?;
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

/// Waits for the application to quit by itself after the user asked it to,
/// then checks its exit report: the process must exit with success, and the
/// trace it wrote on the way out must show `expected` in order.
fn confirm_exit(app: &mut App<'_>, expected: &[(&str, &str)]) -> Outcome {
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
    Ok(())
}
