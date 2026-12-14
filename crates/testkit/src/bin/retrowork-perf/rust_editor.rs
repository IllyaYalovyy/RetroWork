//! Native editor measurements with a fresh rust-analyzer for each indexing sample.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use retrowork_cargo::Toolchain;
use retrowork_platform::{TraceEvent, task};
use retrowork_testkit::{
    driver::{Outcome, UiDriver},
    e2e::{App, Setup, USER_SETTINGS, XServer},
    perf::{Samples, Unit},
    scenarios::{COMPLETION_ROW, SOURCE_CHOICES},
};
use retrowork_workbench::semantics::UiSnapshot;
use serde_json::{Value, json};

use super::{
    GIVE_UP, LARGE_WORKSPACE_UNITS, center, generate_workspace, io, record, settle, settle_frame,
    timed_frame,
};

const WORKSPACE: &str = "editor";
const SOURCE: &str = "unit00/src/lib.rs";
const SOURCE_LINE: &str = "pub fn probe() { let _ = unit01::retrowork_perf_ans";
const TYPED_LINE: &str = "pub fn probe() { let _ = unit01::retrowork_perf_answ";
const POSITION: &str = "Ln 1, Col 52";
const TYPED_POSITION: &str = "Ln 1, Col 53";
const ANSWER: &str = "retrowork_perf_answer";
const STATUS: &str = "status.item.0";
const READY: &str = "editor: Analysis ready";
const PROGRESS_EVENT: &str = "language-server.progress";
const MODULES: usize = 48;
const FUNCTIONS: usize = 32;
const SAMPLES: usize = 10;
const QUIET: Duration = Duration::from_millis(250);

#[derive(Clone, Copy)]
enum Action {
    Type,
    Complete,
}

impl Action {
    const ALL: [Self; 2] = [Self::Type, Self::Complete];

    fn key(self) -> &'static str {
        match self {
            Self::Type => "w",
            Self::Complete => "ctrl-space",
        }
    }

    fn metric(self, phase: Phase) -> &'static str {
        match (self, phase) {
            (Self::Type, Phase::Indexing) => "rust_typing_indexing",
            (Self::Type, Phase::Warm) => "rust_typing_warm",
            (Self::Complete, Phase::Indexing) => "rust_completion_indexing",
            (Self::Complete, Phase::Warm) => "rust_completion_warm",
        }
    }

    fn answered(self, snapshot: &UiSnapshot) -> bool {
        match self {
            Self::Type => source_at(snapshot, TYPED_LINE, TYPED_POSITION),
            Self::Complete => {
                source_at(snapshot, SOURCE_LINE, POSITION)
                    && snapshot
                        .find("doc.caret")
                        .is_some_and(|node| node.visible.is_some())
                    && snapshot
                        .find(SOURCE_CHOICES)
                        .is_some_and(|node| node.visible.is_some())
                    && snapshot.with_prefix(COMPLETION_ROW).iter().any(|node| {
                        node.visible.is_some()
                            && node.label.split([' ', '(']).next() == Some(ANSWER)
                    })
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Indexing,
    Warm,
}

impl Phase {
    const ALL: [Self; 2] = [Self::Indexing, Self::Warm];

    fn observed(self, snapshot: &UiSnapshot) -> bool {
        let status = snapshot.text(STATUS).unwrap_or_default();
        match self {
            Self::Indexing => {
                status == "editor: Indexing" || status.starts_with("editor: Indexing ")
            }
            Self::Warm => status == READY,
        }
    }
}

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
struct WorkspaceSize {
    packages: usize,
    rust_files: usize,
    rust_bytes: usize,
    generated_functions: usize,
}

/// Uses the discovery fixture's packages and targets, with independent libraries
/// of generated modules and a path dependency for the completion probe.
fn generate(root: &Path) -> Outcome<WorkspaceSize> {
    generate_workspace(root, LARGE_WORKSPACE_UNITS)?;
    let mut size = WorkspaceSize {
        packages: LARGE_WORKSPACE_UNITS,
        rust_files: 0,
        rust_bytes: 0,
        generated_functions: LARGE_WORKSPACE_UNITS * MODULES * FUNCTIONS,
    };
    for unit in 0..LARGE_WORKSPACE_UNITS {
        let package = root.join(format!("unit{unit:02}"));
        let mut library = match unit {
            0 => format!("{SOURCE_LINE}\n; }}\n"),
            1 => format!(
                "pub fn retrowork_perf_ans() -> u32 {{ 0 }}\npub fn {ANSWER}() -> u32 {{ 42 }}\n"
            ),
            _ => String::new(),
        };
        // Keep the dependency's generated modules out of the probe's completion list.
        let visibility = if unit == 1 { "" } else { "pub " };
        for module in 0..MODULES {
            let name = format!("part{module:02}");
            writeln!(library, "{visibility}mod {name};").expect("writing to String cannot fail");
            let mut source = String::new();
            for n in 0..FUNCTIONS {
                let value = unit * MODULES * FUNCTIONS + module * FUNCTIONS + n;
                writeln!(
                    source,
                    "pub fn value_{n:02}(input: u32) -> u32 {{ input.wrapping_add({value}) }}"
                )
                .expect("writing to String cannot fail");
            }
            io(
                fs::write(package.join(format!("src/{name}.rs")), &source),
                "write Rust module",
            )?;
            size.rust_bytes += source.len();
            size.rust_files += 1;
        }
        io(
            fs::write(package.join("src/lib.rs"), library),
            "write Rust library",
        )?;
        for path in ["src/lib.rs", "src/main.rs", "tests/it.rs"] {
            size.rust_bytes +=
                io(fs::metadata(package.join(path)), "read Rust source size")?.len() as usize;
            size.rust_files += 1;
        }
    }
    let manifest = root.join("unit00/Cargo.toml");
    let mut text = io(fs::read_to_string(&manifest), "read probe manifest")?;
    text.push_str("\n[dependencies]\nunit01 = { path = \"../unit01\" }\n");
    io(fs::write(manifest, text), "write probe manifest")?;
    Ok(size)
}

fn source_at(snapshot: &UiSnapshot, line: &str, position: &str) -> bool {
    snapshot.text("doc.source") == Some(line)
        && snapshot
            .text("doc.position")
            .is_some_and(|text| text.split(" · ").nth(1) == Some(position))
}

fn input_ready(snapshot: &UiSnapshot) -> bool {
    source_at(snapshot, SOURCE_LINE, POSITION)
        && snapshot.window_active
        && snapshot.find("doc.source").is_some_and(|node| node.focused)
        && snapshot.find(SOURCE_CHOICES).is_none()
}

fn click(app: &mut App<'_>, id: &str) -> Outcome {
    let (x, y) = center(app, id)?;
    app.pointer_click(x, y, 1)
}

/// Hides any previous completion and returns the caret to the probe prefix.
fn prepare(app: &mut App<'_>) -> Outcome {
    app.key("escape")?;
    click(app, "doc.source")?;
    app.key("ctrl-home")?;
    app.key("end")?;
    settle(app, "the original focused probe", input_ready)
}

fn warm(app: &mut App<'_>) -> Outcome<UiSnapshot> {
    let started = Instant::now();
    let mut ready = None;
    loop {
        let snapshot = app.snapshot()?;
        if Phase::Warm.observed(&snapshot) && input_ready(&snapshot) {
            let (since, before) = ready.get_or_insert_with(|| (Instant::now(), snapshot.clone()));
            if since.elapsed() >= QUIET {
                if events(app, before, &snapshot)?
                    .iter()
                    .all(|event| event.kind != PROGRESS_EVENT)
                {
                    return Ok(snapshot);
                }
                ready = None;
            }
        } else {
            ready = None;
        }
        if started.elapsed() >= GIVE_UP {
            return Err("Rust analysis did not settle with the probe focused".into());
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// Restarts through Tools and waits for reported indexing with the editor focused.
fn restart_indexing(app: &mut App<'_>) -> Outcome<(UiSnapshot, UiSnapshot)> {
    let ready = warm(app)?;
    click(app, "menu.tools")?;
    click(app, "menu.tools.restart-language-servers")?;
    let indexing = settle_frame(app, "rust-analyzer indexing the focused probe", |s| {
        Phase::Indexing.observed(s) && input_ready(s)
    })?;
    Ok((ready, indexing))
}

/// Confirms the observed indexing began after the restart. Reads the trace
/// after measurement to keep the extra round trip out of the dispatch path.
fn restart_trace(
    app: &mut App<'_>,
    ready: &UiSnapshot,
    indexing: &UiSnapshot,
) -> Outcome<Vec<TraceEvent>> {
    let mut trace = events(app, ready, indexing)?;
    let restart = trace
        .iter()
        .find(|event| event.kind == "command.executed" && event.detail == "language-server.restart")
        .ok_or("the Tools menu did not restart rust-analyzer")?
        .seq;
    trace.retain(|event| {
        event.seq == restart
            || (event.kind == PROGRESS_EVENT
                && event.seq > restart
                && event.detail.ends_with(": Progress began: Indexing"))
    });
    if trace.len() < 2 {
        return Err("no new indexing interval began after the Rust analyzer restart".into());
    }
    Ok(trace)
}

fn events(app: &mut App<'_>, before: &UiSnapshot, after: &UiSnapshot) -> Outcome<Vec<TraceEvent>> {
    let mut events = app.trace_since(before.trace_seq)?;
    events.retain(|event| event.seq <= after.trace_seq);
    if after.trace_seq < before.trace_seq
        || after.trace_seq - before.trace_seq != events.len() as u64
    {
        return Err("missing events between the sampled Rust editor frames".into());
    }
    Ok(events)
}

/// Requires the right key to reach the workbench and the completion command
/// to execute. An indexing transition after dispatch is allowed in the result.
fn qualify(action: Action, phase: Phase, events: &[TraceEvent]) -> Outcome<u64> {
    let key = events
        .iter()
        .find(|event| event.kind == "ui.key_down" && event.detail == action.key())
        .ok_or("the measured key never reached the workbench")?;
    let dispatched = match action {
        Action::Type => key,
        Action::Complete => events
            .iter()
            .find(|event| {
                event.seq > key.seq
                    && event.kind == "command.executed"
                    && event.detail == "language-server.complete"
            })
            .ok_or("the measured shortcut never executed completion")?,
    };
    if events.iter().any(|event| {
        event.kind == PROGRESS_EVENT && (phase == Phase::Warm || event.seq < dispatched.seq)
    }) {
        return Err("Rust analysis changed phase before dispatch or during a warm sample".into());
    }
    Ok(dispatched.seq)
}

/// Times a single key and keeps its ordered phase and input evidence.
fn sample(
    app: &mut App<'_>,
    action: Action,
    phase: Phase,
    before: &UiSnapshot,
    evidence: Option<&Path>,
) -> Outcome<(f64, Value)> {
    let metric = action.metric(phase);
    let (elapsed, after) = timed_frame(app, |app| app.key(action.key()), |s| action.answered(s))
        .map_err(|error| format!("{metric}: {error}"))?;
    if after.frame <= before.frame {
        return Err(format!("{metric}: input did not produce a new frame"));
    }
    let events = events(app, before, &after)?;
    let dispatch = qualify(action, phase, &events).map_err(|error| format!("{metric}: {error}"))?;
    if phase == Phase::Warm && !phase.observed(&after) {
        return Err(format!(
            "{metric}: analysis was not ready in the result frame"
        ));
    }
    if let Some(directory) = evidence {
        let frames = json!({ "before": before, "after": after, "events": events });
        io(
            fs::write(
                directory.join(format!("{metric}.json")),
                serde_json::to_vec(&frames).map_err(|error| error.to_string())?,
            ),
            "write Rust sample evidence",
        )?;
        app.screenshot(metric)?;
    }
    Ok((
        elapsed,
        json!({
            "metric": metric, "milliseconds": elapsed,
            "before_frame": before.frame, "before_status": before.text(STATUS), "before_trace_seq": before.trace_seq,
            "dispatch_seq": dispatch, "after_frame": after.frame, "after_status": after.text(STATUS),
            "after_trace_seq": after.trace_seq, "events": events,
        }),
    ))
}

fn reset(app: &mut App<'_>, action: Action) -> Outcome {
    if matches!(action, Action::Type) {
        app.key("ctrl-z")?;
    }
    prepare(app)
}

/// Requires the same source tree that the Rust plugin passes to the analyzer.
fn require_rust_sources(analyzer: &task::ProcessSpec) -> Outcome {
    if let Some(sources) = analyzer.env.get("RUST_SRC_PATH")
        && Path::new(sources).join("Cargo.toml").is_file()
    {
        return Ok(());
    }
    Err("the workspace rust-analyzer requires Rust standard library sources (rust-src)".into())
}

fn tool_versions(root: &Path) -> Outcome<Value> {
    let toolchain = Toolchain::probe(root, &task::Cancellation::default());
    let analyzer = toolchain.analyzer(root)?;
    require_rust_sources(&analyzer)?;
    let version = |spec: task::ProcessSpec| {
        let captured = task::capture(
            &spec.args(["--version"]),
            16 * 1024,
            Duration::from_secs(10),
        )?;
        if !captured.outcome.succeeded() || captured.stdout.trim().is_empty() {
            return Err(format!(
                "could not read the workspace tool version: {}",
                captured.stderr
            ));
        }
        Ok(captured.stdout.trim().to_owned())
    };
    Ok(json!({
        "toolchain": toolchain.summary(),
        "rustc": version(toolchain.pin(task::ProcessSpec::new("rustc", root))?)?,
        "cargo": version(toolchain.pin(task::ProcessSpec::new("cargo", root))?)?,
        "rust_analyzer": version(analyzer)?,
    }))
}

fn require_counts(metrics: &BTreeMap<String, Samples>) -> Outcome {
    for action in Action::ALL {
        for phase in Phase::ALL {
            let name = action.metric(phase);
            let count = metrics.get(name).map_or(0, |series| series.values.len());
            if count != SAMPLES {
                return Err(format!(
                    "{name}: expected {SAMPLES} samples, measured {count}"
                ));
            }
        }
    }
    Ok(())
}

/// Runs one discarded cycle, then pairs a restarted analyzer with warmed
/// analysis on that same process. Each cycle uses exactly one indexing key.
pub(super) fn measure(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    metrics: &mut BTreeMap<String, Samples>,
) -> Outcome<Value> {
    let fixtures = artifacts.join("rust-fixtures");
    let size = generate(&fixtures.join(WORKSPACE))?;
    let setup = Setup {
        demo: setup.demo.clone(),
        packages: setup.packages.clone(),
        input: setup.input,
        sockets: setup.sockets.clone(),
        fixtures,
    };
    let directory = artifacts.join("rust-editor");
    let settings = directory.join(USER_SETTINGS);
    io(
        fs::create_dir_all(settings.parent().expect("settings have a parent")),
        "create Rust sample settings directory",
    )?;
    io(
        fs::write(settings, "[rust]\nprime-analysis-caches = true\n"),
        "enable Rust cache priming",
    )?;
    let mut app = App::launch(server, &setup, &directory.join("state"), &directory, "app")?;
    let tools = tool_versions(&directory.join("fixtures").join(WORKSPACE))?;
    let renderer = app
        .require_renderer()
        .map_err(|error| format!("cannot identify the Rust editor renderer: {error}"))?;
    app.key("ctrl-o")?;
    app.choose_folder(Some(&format!("fixtures/{WORKSPACE}")))?;
    click(&mut app, "menu.file")?;
    click(&mut app, "menu.file.open-file")?;
    app.choose_file(Some(&format!("fixtures/{WORKSPACE}/{SOURCE}")))?;
    prepare(&mut app)?;
    let mut proof = Vec::new();
    for run in 0..=SAMPLES {
        for action in Action::ALL {
            let (ready, before) = restart_indexing(&mut app)?;
            let evidence = (run == 1).then_some(directory.as_path());
            let (indexing, mut indexing_proof) =
                sample(&mut app, action, Phase::Indexing, &before, evidence)?;
            indexing_proof["restart"] = json!(restart_trace(&mut app, &ready, &before)?);
            reset(&mut app, action)?;
            let before = warm(&mut app)?;
            sample(&mut app, action, Phase::Warm, &before, None)?;
            reset(&mut app, action)?;
            let before = warm(&mut app)?;
            let warm = sample(&mut app, action, Phase::Warm, &before, evidence)?;
            reset(&mut app, action)?;
            if run > 0 {
                for (phase, (elapsed, entry)) in [
                    (Phase::Indexing, (indexing, indexing_proof)),
                    (Phase::Warm, warm),
                ] {
                    record(metrics, action.metric(phase), Unit::Milliseconds, elapsed);
                    proof.push(entry);
                }
            }
        }
    }
    require_counts(metrics)?;
    app.key("ctrl-q")?;
    if !app.wait_for_exit(Duration::from_secs(10))?.success() {
        return Err("the Rust editor benchmark instance failed to exit".into());
    }
    Ok(json!({
        "workspace": size, "tools": tools, "renderer": renderer,
        "samples_per_metric": SAMPLES, "warm_quiet_ms": QUIET.as_millis(),
        "discarded_cycles_per_action": 1, "warm_up_requests_per_restart": 1,
        "proof": proof,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use retrowork_testkit::perf::{Budgets, judge};
    use retrowork_workbench::semantics::{Rect, Role, UiNode};

    #[test]
    fn generated_crates_have_repeatable_sources_and_a_cross_crate_answer() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first/editor");
        let second = temp.path().join("second/editor");
        let size = generate(&first).unwrap();
        assert_eq!(size, generate(&second).unwrap());
        assert_eq!(size.rust_files, LARGE_WORKSPACE_UNITS * (MODULES + 3));
        let mut rust_files = 0;
        let mut rust_bytes = 0;
        for unit in 0..LARGE_WORKSPACE_UNITS {
            let package = format!("unit{unit:02}");
            for relative in ["src", "tests"] {
                let dir = first.join(&package).join(relative);
                for entry in fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    let source = fs::read(&path).unwrap();
                    assert_eq!(
                        source,
                        fs::read(second.join(path.strip_prefix(&first).unwrap())).unwrap()
                    );
                    rust_files += 1;
                    rust_bytes += source.len();
                }
            }
        }
        assert_eq!((rust_files, rust_bytes), (size.rust_files, size.rust_bytes));
        assert_eq!(
            fs::read_to_string(first.join(SOURCE))
                .unwrap()
                .lines()
                .next(),
            Some(SOURCE_LINE)
        );
        assert!(
            fs::read_to_string(first.join("unit00/Cargo.toml"))
                .unwrap()
                .contains("unit01 = { path = \"../unit01\" }")
        );
        let dependency = fs::read_to_string(first.join("unit01/src/lib.rs")).unwrap();
        assert!(dependency.contains(&format!("pub fn {ANSWER}()")));
        assert!(!dependency.contains("pub mod "));
        assert_eq!(
            dependency
                .lines()
                .filter(|line| line.starts_with("mod part"))
                .count(),
            MODULES
        );
    }

    #[test]
    fn analyzer_requires_the_resolved_standard_library_sources() {
        let directory = tempfile::tempdir().unwrap();
        let mut analyzer = task::ProcessSpec::new("rust-analyzer", directory.path());
        assert!(require_rust_sources(&analyzer).is_err());
        analyzer.env.insert(
            "RUST_SRC_PATH".into(),
            directory.path().display().to_string(),
        );
        assert!(require_rust_sources(&analyzer).is_err());
        fs::write(directory.path().join("Cargo.toml"), "[workspace]\n").unwrap();
        require_rust_sources(&analyzer).unwrap();
    }

    #[test]
    fn rust_budget_gate_rejects_missing_samples_and_over_budget_series() {
        let budgets =
            Budgets::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../perf/budgets.toml"))
                .unwrap();
        let mut metrics = BTreeMap::new();
        for action in Action::ALL {
            for phase in Phase::ALL {
                let name = action.metric(phase);
                for _ in 0..SAMPLES {
                    record(&mut metrics, name, Unit::Milliseconds, 1.0);
                }
                let budget = &budgets.metric[name];
                let series = metrics.get_mut(name).unwrap();
                assert!(judge(name, Some(series), Some(budget)).passed());
                series.values[SAMPLES - 1] = 60_000.0;
                assert!(
                    !judge(name, Some(series), Some(budget))
                        .violations
                        .is_empty()
                );
                series.values[SAMPLES - 1] = 1.0;
            }
        }
        require_counts(&metrics).unwrap();
        metrics
            .get_mut(Action::Type.metric(Phase::Warm))
            .unwrap()
            .values
            .pop();
        assert!(require_counts(&metrics).unwrap_err().contains("measured 9"));
    }

    #[test]
    fn endpoints_require_the_matching_caret_and_visible_completion() {
        let bounds = Rect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 20.0,
        };
        let node = |id: &str, label: &str| UiNode {
            id: id.into(),
            label: label.into(),
            role: Role::Text,
            value: None,
            selected: false,
            disabled_reason: None,
            focused: false,
            bounds,
            visible: Some(bounds),
        };
        let mut snapshot = UiSnapshot {
            frame: 1,
            width: 1200.0,
            height: 780.0,
            scale: 1.0,
            window_active: true,
            trace_seq: 0,
            nodes: vec![
                node("doc.source", TYPED_LINE),
                node("doc.position", "Modified · Ln 1, Col 52 · Rust · Spaces: 4"),
                node("doc.caret", "Caret"),
                node(SOURCE_CHOICES, "Completion"),
                node(&format!("{COMPLETION_ROW}0"), "retrowork_perf_answer()"),
            ],
            marker: None,
            errors: vec![],
        };
        assert_eq!(SOURCE_LINE.chars().count() + 1, 52);
        assert_eq!(TYPED_LINE.chars().count() + 1, 53);
        assert!(!Action::Type.answered(&snapshot));
        snapshot.nodes[1].label = "Modified · Ln 1, Col 53 · Rust · Spaces: 4".into();
        assert!(Action::Type.answered(&snapshot));

        snapshot.nodes[0].label = SOURCE_LINE.into();
        snapshot.nodes[1].label = "Saved · Ln 1, Col 52 · Rust · Spaces: 4".into();
        snapshot.nodes[0].focused = true;
        assert!(!input_ready(&snapshot));
        snapshot.nodes[3].visible = None;
        assert!(!Action::Complete.answered(&snapshot));
        snapshot.nodes[3].visible = Some(bounds);
        snapshot.nodes[4].visible = None;
        assert!(!Action::Complete.answered(&snapshot));
        snapshot.nodes[4].visible = Some(bounds);
        assert!(Action::Complete.answered(&snapshot));
        snapshot.nodes[2].visible = None;
        assert!(!Action::Complete.answered(&snapshot));
        snapshot.nodes[2].visible = Some(bounds);
        snapshot.nodes[4].label = "retrowork_perf_answer_other()".into();
        assert!(!Action::Complete.answered(&snapshot));
        snapshot.nodes.truncate(3);
        assert!(input_ready(&snapshot));
    }

    #[test]
    fn qualification_requires_the_input_and_rejects_phase_changes_before_dispatch() {
        let event = |seq, kind: &str, detail: &str| TraceEvent {
            seq,
            kind: kind.into(),
            detail: detail.into(),
        };
        let key = event(1, "ui.key_down", "ctrl-space");
        let command = event(3, "command.executed", "language-server.complete");
        let progress_end = event(4, PROGRESS_EVENT, "Progress ended: Indexing");
        assert!(
            qualify(
                Action::Complete,
                Phase::Indexing,
                std::slice::from_ref(&command)
            )
            .is_err()
        );
        assert!(
            qualify(
                Action::Complete,
                Phase::Indexing,
                std::slice::from_ref(&key)
            )
            .is_err()
        );
        assert!(
            qualify(
                Action::Complete,
                Phase::Indexing,
                &[
                    key.clone(),
                    event(2, PROGRESS_EVENT, "Progress ended: Indexing"),
                    command.clone(),
                ]
            )
            .is_err()
        );
        let events = [key, command, progress_end];
        assert_eq!(
            qualify(Action::Complete, Phase::Indexing, &events).unwrap(),
            3
        );
        assert!(qualify(Action::Complete, Phase::Warm, &events).is_err());
        assert!(qualify(Action::Type, Phase::Warm, &events).is_err());
        assert_eq!(
            qualify(Action::Type, Phase::Warm, &[event(1, "ui.key_down", "w")]).unwrap(),
            1
        );
    }
}
