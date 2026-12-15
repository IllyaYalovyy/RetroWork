//! Restarts and failure injection for the native Rust workspace workflow.

use super::*;

const MESSAGE: &str = "Repair the greeting expectation";
const DRAFT: &str = "// Recovered workspace draft\n";

/// Copies the fixture without an IDE project configuration.
pub(super) fn prepare_checkout(setup: &Setup, directory: &Path) -> Outcome {
    let fixtures = directory.join("fixtures");
    copy_dir(&setup.fixtures, &fixtures)?;
    io(
        fs::remove_file(
            fixtures
                .join("workspace")
                .join(retrowork_projects::config::CONFIG_PATH),
        ),
        "prepare an unconfigured Cargo checkout",
    )
}

pub(super) fn run(
    server: &XServer,
    setup: &Setup,
    artifacts: &Path,
    scenario: &Scenario,
    coverage: &mut Coverage,
) -> ScenarioReport {
    let started = Instant::now();
    let directory = artifacts.join(scenario.name);
    let state = directory.join("state");
    let workspace = directory.join("fixtures/workspace");
    let module = directory.join(scenarios::EVERYDAY_MODULE);
    let tools = directory.join("tools");
    let mut evidence = Vec::new();
    let outcome = (|| {
        prepare_checkout(setup, &directory)?;
        io(
            fs::create_dir(directory.join(".cargo")),
            "prepare private Cargo config directory",
        )?;
        initialize_git(&workspace)?;
        retrowork_testkit::e2e::link_toolchain(&tools)?;
        let launch = |tag| {
            App::launch_ordinary(server, setup, &state, &directory, tag, |command| {
                command.env("RUSTUP_TOOLCHAIN", &tools);
            })
        };
        let mut app = launch("first")?;
        let pid = app.pid();
        // The same instance keeps its source state across each tool failure.
        instance(
            &mut app,
            &directory,
            "first",
            &mut evidence,
            coverage,
            |ui| {
                (scenario.run)(ui)?;
                recover_workspace(ui, pid, &tools)?;
                scenarios::build_and_debug_everyday(ui)?;
                scenarios::search_everyday(ui)?;
                scenarios::commit_everyday(ui, MESSAGE)?;
                verify_commit(&workspace)?;
                scenarios::open_everyday_main(ui)?;
                ui.expect_text_contains("doc.gutter.3", "breakpoint")?;
                ui.press("ctrl-q")
            },
        )?;
        confirm_exit(&mut app, &KEY_EXIT, coverage)?;
        keep_state(&state, &directory, "first", &mut evidence)?;

        let saved = io(fs::read_to_string(&module), "read the committed module")?;
        let draft = format!("{DRAFT}{saved}");
        let mut app = launch("second")?;
        let resource = instance(
            &mut app,
            &directory,
            "second",
            &mut evidence,
            coverage,
            |ui| {
                ui.expect_trace(0, &[("project.restored", "Restored 1 project")])?;
                let tabs = scenarios::source_tabs(ui)?;
                let main = tab_ending(&tabs, "app/src/main.rs")?;
                let workflow = tab_ending(&tabs, "app/src/workflow.rs")?;
                ui.expect_selected(main, true)?;
                ui.expect_selected(&scenarios::project_node("target:app:bin:app"), true)?;
                ui.expect_text_contains("doc.gutter.3", "breakpoint")?;
                verify_commit(&workspace)?;
                ui.checkpoint("workspace-session-restored")?;
                ui.click(workflow)?;
                ui.click("doc.source")?;
                ui.press("ctrl-home")?;
                ui.type_text(DRAFT.trim_end())?;
                ui.press("enter")?;
                scenarios::expect_document(ui, &draft)?;
                ui.expect_text("doc.save-state", "Modified")?;
                expect_recovered(&state, &[&draft])?;
                expect_file(&module, &saved)?;
                ui.checkpoint("workspace-unsaved-before-interruption")?;
                Ok(workflow
                    .trim_start_matches("doc.tab.projects.source:")
                    .to_owned())
            },
        )?;
        crash(&mut app, &directory, "second", &mut evidence)?;
        expect_file(&module, &saved)?;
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
                    &draft,
                    "Modified",
                )?;
                expect_file(&module, &saved)?;
                ui.press("ctrl-s")?;
                ui.expect_text("doc.save-state", "Saved")?;
                expect_file(&module, &draft)?;
                expect_recovered(&state, &[])?;
                ui.press("ctrl-q")
            },
        )?;
        confirm_exit(&mut app, &KEY_EXIT, coverage)
    })();
    // Each checkpoint carries its own snapshot and trace. Keep the per-instance
    // summaries available locally without exporting a second copy of those records.
    evidence.retain(|file| {
        !["first", "second", "third"].iter().any(|tag| {
            file.strip_prefix(tag)
                .is_some_and(|suffix| matches!(suffix, ".snapshot.json" | ".trace.json"))
        })
    });
    finish(
        scenario.name,
        scenario.proves,
        started,
        outcome,
        evidence,
        &directory,
    )
}

fn recover_workspace(ui: &mut Ui<'_>, pid: u32, tools: &Path) -> Outcome {
    let original = ui.read_file(scenarios::EVERYDAY_MODULE)?;
    let tabs = scenarios::source_tabs(ui)?;
    let tab = tab_ending(&tabs, "app/src/workflow.rs")?;
    ui.click(tab)?;
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.type_text("// Unsaved during server recovery")?;
    let draft = format!("// Unsaved during server recovery{original}");
    scenarios::expect_document(ui, &draft)?;
    kill_analyzer(pid)?;
    let issue = scenarios::everyday_analyzer_issue(ui, "", "workspace-analyzer-killed")?;
    scenarios::recover_everyday_analyzer(ui, &issue, "workspace-analyzer-restarted")?;
    ui.click("doc.source")?;
    scenarios::expect_document(ui, &draft)?;
    let analyzer = tools.join("bin/rust-analyzer");
    let hidden = analyzer.with_extension("unavailable");
    io(fs::rename(&analyzer, &hidden), "hide the fixture analyzer")?;
    let missing = (|| {
        reload_workspace(ui)?;
        scenarios::everyday_analyzer_issue(ui, "rust-analyzer is missing", "workspace-tool-missing")
            .map(drop)
    })();
    io(fs::rename(hidden, analyzer), "restore the fixture analyzer")?;
    missing?;
    reload_workspace(ui)?;
    scenarios::expect_everyday_analyzer_ready(ui)?;
    ui.expect_file(scenarios::EVERYDAY_MODULE, &original)?;
    ui.click("doc.source")?;
    scenarios::expect_document(ui, &draft)?;
    scenarios::recover_everyday_manifest(ui)?;
    ui.click(tab)?;
    ui.click("doc.source")?;
    scenarios::expect_document(ui, &draft)?;
    ui.expect_file(scenarios::EVERYDAY_MODULE, &original)?;
    ui.press("ctrl-z")?;
    scenarios::expect_document(ui, &original)?;
    ui.expect_text("doc.save-state", "Saved")
}

fn reload_workspace(ui: &mut Ui<'_>) -> Outcome {
    scenarios::prepare_project_reload(ui)?;
    scenarios::choose_project_reload(ui)
}

/// Finds the app's analyzer among its direct children, including worker threads.
fn kill_analyzer(parent: u32) -> Outcome {
    let parent = PathBuf::from(format!("/proc/{parent}"));
    let mut children = BTreeSet::new();
    for thread in io(fs::read_dir(parent.join("task")), "read app threads")?.flatten() {
        if let Ok(ids) = fs::read_to_string(thread.path().join("children")) {
            children.extend(ids.split_whitespace().map(str::to_owned));
        }
    }
    children.retain(|pid| {
        fs::read_to_string(format!("/proc/{pid}/comm"))
            .is_ok_and(|name| name.trim() == "rust-analyzer")
    });
    if children.len() != 1 {
        return Err(format!("Expected one analyzer child, found {children:?}"));
    }
    let child = children.first().expect("one analyzer");
    let status = io(
        std::process::Command::new("kill")
            .args(["-KILL", child])
            .status(),
        "kill the fixture analyzer",
    )?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("SIGKILL for analyzer {child} returned {status}"))
    }
}

fn initialize_git(workspace: &Path) -> Outcome {
    for args in [
        &["init", "-b", "workspace-fixture"][..],
        &["config", "user.name", "Illya Yalovyy"],
        &[
            "config",
            "user.email",
            "1623643+IllyaYalovyy@users.noreply.github.com",
        ],
        &["config", "commit.gpgsign", "false"],
        &["config", "core.hooksPath", ".git/hooks"],
        &["add", "."],
        &["commit", "-m", "Seed the Rust workspace"],
    ] {
        scenarios::git_fixture(workspace, args)?;
    }
    Ok(())
}

fn verify_commit(workspace: &Path) -> Outcome {
    let git = |args: &[&str]| scenarios::git_fixture(workspace, args);
    if git(&["log", "-1", "--format=%s"])?.trim() != MESSAGE
        || git(&["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"])?
            != "app/src/main.rs\napp/src/workflow.rs\ngreeter/src/expectation.rs\n"
        || !git(&["status", "--porcelain"])?.is_empty()
    {
        return Err("The Git commit does not contain exactly the saved Rust change".into());
    }
    Ok(())
}

fn tab_ending<'a>(tabs: &'a [String], path: &str) -> Outcome<&'a str> {
    tabs.iter()
        .find(|tab| tab.ends_with(path))
        .map(String::as_str)
        .ok_or_else(|| format!("{path} was not restored in {tabs:?}"))
}
