//! Verification status exercised through the same controls on both window drivers.

use std::{fs, io, os::unix::fs::PermissionsExt, path::Path, time::Duration};

use crate::{
    driver::{FileChange, Outcome, Ui},
    e2e::link_toolchain,
    scenarios::{
        ANALYSIS_STATUS, HEALTH_TAB, PROBLEMS_TAB, TASK_HEADER, git::git_fixture, health_entry,
        project_node, replace_source_text,
    },
};

/// Exercises workspace discovery, Rust analysis, and Cargo verification from the status bar.
pub const RUST_STATUS: &str = "rust-and-cargo-status";
/// The window of the status scenario, in logical pixels: about half of a
/// wide screen, where every label must still be whole.
pub const NARROW_WINDOW: (u16, u16) = (900, 780);
/// Drops the click that retries a failed Cargo check in the second workspace.
pub const DROPPED_STATUS_RETRY: &str = "dropped-cargo-status-retry";
/// Points beside the Cargo status instead of at it, so its details stay hidden.
pub const MISAIMED_STATUS_DETAILS: &str = "misaimed-pointer-reading-cargo-details";
const WORKSPACE: &str = "status.workspace";
const CARGO: &str = "status.cargo";
const CHECK: &str = "status.check-now";
const GIT: &str = "status.git";
const ENABLE_CHECKS: &str = "status.enable-checks";
const BUILD_OUTPUT: &str = "dock.bottom.tab.projects.output";
const PROBLEM_ROWS: &str = "view.projects.problems.row.";
const FIRST: &str = "fixtures/verify-alpha";
const SECOND: &str = "fixtures/verify-beta";
const SECOND_SOURCE: &str = "fixtures/verify-beta/src/main.rs";
const CLEAN: &str = "fn main() { let _value: u8 = 1; }";
const BROKEN: &str = "fn main() { let _value: u8 = \"wrong\"; }";

fn long_error_source() -> String {
    format!(
        "{BROKEN} // {}",
        "x".repeat(retrowork_platform::task::MAX_LINE_BYTES + 1024)
    )
}

/// Creates two small Cargo projects and tool gates around real Cargo and rust-analyzer.
pub fn seed_verification(directory: &Path) -> Outcome {
    let tools = directory.join("verification-tools");
    link_toolchain(&tools)?;
    let bin = tools.join("bin");
    let to_outcome = |err: io::Error| err.to_string();
    let wrapper = |tool: &str, body: &str| -> Outcome {
        let path = bin.join(tool);
        let real = fs::read_link(&path).map_err(to_outcome)?;
        fs::remove_file(&path).map_err(to_outcome)?;
        executable(
            &path,
            &format!("#!/bin/sh\nREAL={}\n{body}", shell_path(&real)),
        )
        .map_err(to_outcome)
    };
    let compiler = bin.join("hold-compiler");
    executable(
        &compiler,
        r#"#!/bin/sh
case " $* " in
    *" --crate-name verify_"*)
        if [ -f ".hold-${VERIFY_COMMAND}" ]; then
            printf "in compiler" > ".entered-${VERIFY_COMMAND}"
            while [ -f ".hold-${VERIFY_COMMAND}" ]; do sleep .05; done
        fi ;;
esac
exec "$@"
"#,
    )
    .map_err(to_outcome)?;
    wrapper(
        "cargo",
        &format!(
            r#"
case "$1" in
    metadata)
        gate=.hold-discovery
        if [ "${{VERIFY_ANALYZER:-}}" = 1 ]; then gate=.hold-index; fi
        while [ -f "$gate" ]; do sleep .05; done ;;
    check|build)
        if [ -f ".hold-$1" ]; then
            export VERIFY_COMMAND="$1" RUSTC_WRAPPER={}
        fi
        if [ "$1" = check ] && [ -f .hold-check-exit ]; then
            "$REAL" "$@"
            result=$?
            while [ -f .hold-check-exit ]; do sleep .05; done
            exit "$result"
        fi ;;
esac
exec "$REAL" "$@"
"#,
            shell_path(&compiler)
        ),
    )?;
    wrapper(
        "rust-analyzer",
        r#"
if [ "$#" -ne 0 ]; then exec "$REAL" "$@"; fi
export VERIFY_ANALYZER=1
exec 3<&0
"$REAL" "$@" <&3 &
server=$!
exec 3<&-
(while kill -0 "$server" 2>/dev/null; do
    if [ -f ".stop-analyzer" ]; then kill -TERM "$server"; break; fi
    sleep .05
done) &
watch=$!
wait "$server"
result=$?
kill "$watch" 2>/dev/null
wait "$watch" 2>/dev/null
exit "$result"
"#,
    )?;
    for (folder, name, branch) in [
        (FIRST, "verify-alpha", "main"),
        (SECOND, "verify-beta", "fix-types"),
    ] {
        let project = directory.join(folder);
        fs::create_dir_all(project.join("src")).map_err(to_outcome)?;
        git_fixture(&project, &["init", "-q", "-b", branch])?;
        fs::create_dir_all(project.join(".retrowork")).map_err(to_outcome)?;
        let write =
            |file: &str, text: &str| fs::write(project.join(file), text).map_err(to_outcome);
        write(
            "Cargo.toml",
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n"
            ),
        )?;
        write(".gitignore", "/target\n")?;
        write(
            "rust-toolchain.toml",
            &format!("[toolchain]\npath = {}\n", serde_json::json!(tools)),
        )?;
        write(
            ".retrowork/project.toml",
            &format!(
                "version = 1\nname = \"{name}\"\nprovider = \"cargo\"\n[[build]]\nname = \"Debug\"\n[build.environment]\nCARGO_TARGET_DIR = {}\n[[build]]\nname = \"Release\"\nprofile = \"release\"\n[build.environment]\nCARGO_TARGET_DIR = {}\n",
                serde_json::json!(project.join("target")),
                serde_json::json!(project.join("target"))
            ),
        )?;
        if folder == SECOND {
            write("src/main.rs", &long_error_source())?;
        } else {
            write("src/main.rs", CLEAN)?;
        }
    }
    for gate in [".hold-discovery", ".hold-index", ".hold-build"] {
        fs::write(directory.join(FIRST).join(gate), "").map_err(to_outcome)?;
    }
    for gate in [".hold-index", ".hold-check", ".hold-check-exit"] {
        fs::write(directory.join(SECOND).join(gate), "").map_err(to_outcome)?;
    }
    Ok(())
}

fn shell_path(path: &Path) -> String {
    retrowork_platform::task::shell_word(path.to_str().expect("fixture path is UTF-8")).into_owned()
}

fn executable(path: &Path, body: &str) -> io::Result<()> {
    fs::write(path, body)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

fn open(ui: &mut Ui<'_>, directory: &str) -> Outcome {
    ui.press("ctrl-o")?;
    ui.choose_folder(Some(directory))
}

fn close_bottom(ui: &mut Ui<'_>) -> Outcome {
    if ui
        .wait_for("status bar", |frame| frame.find(WORKSPACE).is_some())?
        .find("dock.bottom")
        .is_some()
    {
        ui.press("ctrl-j")?;
    }
    ui.expect_absent("dock.bottom")
}

/// Waits until each of `ids` is drawn whole inside the window and none
/// overlaps another, as the narrow window of this scenario must allow.
fn expect_whole(ui: &mut Ui<'_>, ids: &[&str]) -> Outcome {
    ui.wait_for(&format!("{ids:?} to be drawn whole"), |frame| {
        let shown = ids
            .iter()
            .map(|id| {
                frame
                    .find(id)
                    .filter(|node| {
                        node.visible == Some(node.bounds)
                            && node.bounds.x + node.bounds.width <= frame.width
                    })
                    .map(|node| node.bounds)
            })
            .collect::<Option<Vec<_>>>();
        shown.is_some_and(|shown| {
            shown.iter().enumerate().all(|(index, a)| {
                shown[index + 1..].iter().all(|b| {
                    a.x + a.width <= b.x
                        || b.x + b.width <= a.x
                        || a.y + a.height <= b.y
                        || b.y + b.height <= a.y
                })
            })
        })
    })
    .map(drop)
}

/// The editor's place and save state, and the status of the project, its
/// branch and Cargo, all whole in the narrow window.
fn expect_compact_status(ui: &mut Ui<'_>) -> Outcome {
    let (width, _) = ui.window_size()?;
    if width > f32::from(NARROW_WINDOW.0) {
        return Err(format!("the window is {width} wide, not narrow"));
    }
    expect_whole(
        ui,
        &["doc.position", WORKSPACE, GIT, CARGO, ANALYSIS_STATUS],
    )
}

/// Waits until `id` shows a spinner and no bar, or neither once its work
/// has stopped.
fn expect_spinner(ui: &mut Ui<'_>, id: &str, working: bool) -> Outcome {
    let spinner = format!("{id}.spinner");
    let bar = format!("{id}.progress");
    ui.wait_for(&format!("`{id}` to be working: {working}"), |frame| {
        frame.find(&spinner).is_some() == working && frame.find(&bar).is_none()
    })
    .map(drop)
}

fn first_project(ui: &mut Ui<'_>) -> Outcome {
    open(ui, FIRST)?;
    ui.expect_text_contains(WORKSPACE, "Discovering verify-alpha")?;
    expect_spinner(ui, WORKSPACE, true)?;
    ui.expect_text("status.message", "Opening project verify-alpha…")?;
    ui.expect_tooltip(WORKSPACE, "fixtures/verify-alpha")?;
    ui.checkpoint("discovering")?;
    ui.change_file(&format!("{FIRST}/.hold-discovery"), FileChange::Remove)?;
    ui.expect_text(WORKSPACE, "Workspace: verify-alpha")?;
    expect_spinner(ui, WORKSPACE, false)?;
    ui.double_click(&project_node("target:verify-alpha:bin:verify-alpha"))?;
    ui.expect_text("doc.source", CLEAN)?;
    close_bottom(ui)?;
    ui.expect_text(CARGO, "Cargo: Unchecked")?;
    ui.expect_text(GIT, "Git: main")?;
    ui.expect_present(ENABLE_CHECKS)?;
    expect_whole(ui, &[WORKSPACE, GIT, CARGO, CHECK, ENABLE_CHECKS])?;
    ui.checkpoint("unchecked")?;

    ui.press("f11")?;
    ui.expect_text_contains(CARGO, "Building")?;
    ui.expect_selected(BUILD_OUTPUT, true)?;
    super::expect_build_line(ui, "Compiling verify-alpha")?;
    ui.expect_tooltip(CARGO, "Compiling verify-alpha")?;
    expect_spinner(ui, CARGO, true)?;
    close_bottom(ui)?;
    ui.click("doc.source")?;
    ui.wait_for("rust-analyzer work while Cargo is building", |frame| {
        frame.text(ANALYSIS_STATUS).is_some_and(|text| {
            ["Indexing", "Fetching", "Loading", "Roots Scanned"]
                .iter()
                .any(|activity| text.contains(activity))
        }) && frame
            .text(CARGO)
            .is_some_and(|text| text.contains("Building"))
    })?;
    ui.checkpoint("indexing-and-building")?;
    ui.click(CARGO)?;
    ui.expect_selected(BUILD_OUTPUT, true)?;
    close_bottom(ui)?;
    ui.click("doc.source")?;
    ui.change_file(&format!("{FIRST}/.hold-index"), FileChange::Remove)?;
    ui.change_file(&format!("{FIRST}/.hold-build"), FileChange::Remove)?;
    ui.expect_text(CARGO, "Cargo: Build passed")?;
    ui.expect_tooltip(
        CARGO,
        "Build passed · verify-alpha · bin verify-alpha · Debug",
    )?;
    expect_spinner(ui, CARGO, false)?;
    ui.expect_text(ANALYSIS_STATUS, "Analysis ready")?;
    expect_spinner(ui, ANALYSIS_STATUS, false)?;
    ui.expect_focused("doc.source")?;

    ui.change_file(&format!("{FIRST}/.stop-analyzer"), FileChange::Write(""))?;
    ui.expect_text(ANALYSIS_STATUS, "Analysis unavailable")?;
    ui.expect_text(&format!("{ANALYSIS_STATUS}.severity"), "error")?;
    ui.expect_tooltip(ANALYSIS_STATUS, "Click to open Project Health.")?;
    expect_spinner(ui, ANALYSIS_STATUS, false)?;
    ui.expect_focused("doc.source")?;
    ui.press("end")?;
    ui.type_text(" ")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.expect_text_contains(ANALYSIS_STATUS, "Analysis unavailable")?;
    ui.press("ctrl-z")?;
    ui.expect_absent("dock.bottom")?;
    expect_compact_status(ui)?;
    ui.checkpoint("analyzer-stopped")?;
    ui.click(ANALYSIS_STATUS)?;
    ui.expect_selected(HEALTH_TAB, true)?;
    let failed = health_entry(
        ui,
        "Language Server (rust-analyzer)",
        "stopped unexpectedly",
    )?;
    super::expect_label(ui, &format!("{failed}/action"), "↻ Restart Language Server")?;
    ui.change_file(&format!("{FIRST}/.stop-analyzer"), FileChange::Remove)?;
    ui.double_click(&format!("{failed}/action"))?;
    ui.expect_text(ANALYSIS_STATUS, "Analysis ready")?;
    ui.expect_absent(&format!("{ANALYSIS_STATUS}.severity"))
}

/// Reaches a broken check in the second workspace with the repair saved but unchecked.
pub fn prepare_status_retry(ui: &mut Ui<'_>) -> Outcome {
    ui.allowing(Duration::from_secs(45), |ui| {
        first_project(ui)?;
        open(ui, SECOND)?;
        ui.expect_text(WORKSPACE, "Workspace: verify-beta")?;
        ui.expect_text(GIT, "Git: fix-types")?;
        ui.expect_text(CARGO, "Cargo: Unchecked")?;
        ui.double_click("view.projects.tree.node.p2/target:verify-beta:bin:verify-beta")?;
        ui.expect_file(SECOND_SOURCE, &long_error_source())?;
        ui.expect_text_contains("doc.source", BROKEN)?;
        ui.expect_text_contains(ANALYSIS_STATUS, "Fetching")?;
        close_bottom(ui)?;
        ui.expect_text("doc.save-state", "Saved")?;
        let checking = ui.trace_mark()?;
        ui.click(CHECK)?;
        ui.expect_trace(
            checking,
            &[("ui.activate", CHECK), ("task.started", "check")],
        )?;
        ui.expect_text_contains(CARGO, "Checking")?;
        super::expect_build_line(ui, "Checking verify-beta")?;
        ui.expect_tooltip(CARGO, "Checking verify-beta")?;
        expect_spinner(ui, CARGO, true)?;
        ui.checkpoint("checking")?;
        close_bottom(ui)?;
        ui.click("doc.source")?;
        ui.change_file(&format!("{SECOND}/.hold-check"), FileChange::Remove)?;
        ui.expect_text(CARGO, "Cargo: Check source errors · Checking")?;
        ui.expect_text(&format!("{CARGO}.severity"), "error")?;
        expect_spinner(ui, CARGO, true)?;
        ui.expect_focused("doc.source")?;
        ui.press("home")?;
        ui.type_text(" ")?;
        ui.expect_text("doc.save-state", "Modified")?;
        ui.expect_text_contains(CARGO, "Cargo: Check source errors")?;
        ui.press("ctrl-z")?;
        ui.expect_absent("dock.bottom")?;
        expect_compact_status(ui)?;
        ui.expect_no_trace(checking, "task.finished")?;
        ui.checkpoint("compiler-error-dock-closed")?;
        ui.click(CARGO)?;
        ui.expect_selected(PROBLEMS_TAB, true)?;
        ui.expect_text_contains(
            "view.projects.problems.summary",
            "Check source errors · verify-beta",
        )?;
        ui.wait_for("Cargo's mismatched types in the check result", |frame| {
            frame.with_prefix(PROBLEM_ROWS).iter().any(|row| {
                row.value
                    .as_deref()
                    .is_some_and(|cells| cells.contains("mismatched types"))
            })
        })?;
        ui.checkpoint("compiler-error")?;
        ui.change_file(&format!("{SECOND}/.hold-check-exit"), FileChange::Remove)?;
        ui.change_file(&format!("{SECOND}/.hold-index"), FileChange::Remove)?;
        ui.expect_text(CARGO, "Cargo: Check source errors")?;
        expect_spinner(ui, CARGO, false)?;
        ui.expect_text(&format!("{CARGO}.severity"), "error")?;
        ui.click("menu.run")?;
        ui.click("menu.run.cargo.clean")?;
        ui.expect_text_contains("status.message", "Clean bin verify-beta: succeeded")?;
        ui.expect_text(CARGO, "Cargo: Check source errors")?;
        ui.click(CARGO)?;
        ui.expect_selected(PROBLEMS_TAB, true)?;
        ui.wait_for("the retained Cargo error after Clean", |frame| {
            frame.with_prefix(PROBLEM_ROWS).iter().any(|row| {
                row.value.as_deref().is_some_and(|cells| {
                    cells.contains("mismatched types") && cells.ends_with("\tCargo")
                })
            })
        })?;
        ui.checkpoint("retained-compiler-error")?;
        replace_source_text(ui, "fn main() { let _value: u16 = false; }")?;
        super::reach_dock_tab(ui, "bottom", PROBLEMS_TAB)?;
        ui.expect_absent("view.projects.problems.summary")?;
        ui.wait_for("a new analyzer diagnostic in ordinary Problems", |frame| {
            frame.with_prefix(PROBLEM_ROWS).iter().any(|row| {
                row.value
                    .as_deref()
                    .is_some_and(|cells| cells.contains("expected u16, found bool"))
            })
        })?;
        ui.checkpoint("live-problems")?;
        replace_source_text(ui, CLEAN)?;
        ui.press("ctrl-s")?;
        ui.expect_text("doc.save-state", "Saved")?;
        ui.expect_text(CARGO, "Cargo: Check source errors")
    })
}

/// Points at the Cargo status to read the scope of the failed check.
pub fn read_check_failure(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_tooltip(
        CARGO,
        "Check source errors · verify-beta · bin verify-beta · Debug",
    )?;
    ui.checkpoint("check-failure-details")
}

/// Retries using the visible status control and verifies the result identifies the second project.
pub fn retry_status_check(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(CHECK)?;
    ui.expect_trace(mark, &[("ui.activate", CHECK), ("task.started", "check")])?;
    ui.expect_text(CARGO, "Cargo: Check passed")?;
    ui.expect_tooltip(
        CARGO,
        "Check passed · verify-beta · bin verify-beta · Debug",
    )?;
    ui.expect_absent(&format!("{CARGO}.severity"))?;
    ui.checkpoint("rechecked")
}

pub(super) fn rust_status(ui: &mut Ui<'_>) -> Outcome {
    prepare_status_retry(ui)?;
    read_check_failure(ui)?;
    finish_status(ui)
}

/// Rechecks and enables automatic verification from the status bar.
pub fn finish_status(ui: &mut Ui<'_>) -> Outcome {
    retry_status_check(ui)?;
    ui.click("menu.run")?;
    ui.click("menu.run.build-configuration.Release")?;
    ui.expect_text_contains(CARGO, "configuration changed")?;
    ui.checkpoint("configuration-changed")?;
    ui.click("menu.run")?;
    ui.click("menu.run.build-configuration.Debug")?;
    ui.click(ENABLE_CHECKS)?;
    ui.expect_text(CARGO, "Cargo: Check passed")?;
    ui.expect_present("view.rust.project-policy.node.warning")?;
    ui.double_click("view.rust.project-policy.node.enable")?;
    ui.expect_absent(ENABLE_CHECKS)?;
    super::close_rust_policy(ui)?;
    ui.expect_tooltip(
        CARGO,
        "Check passed · verify-beta workspace, all targets · Debug",
    )?;
    ui.click("menu.run")?;
    ui.click("menu.run.cargo.clean")?;
    ui.expect_text_contains("status.message", "Clean bin verify-beta: succeeded")?;
    super::reach_dock_tab(ui, "bottom", BUILD_OUTPUT)?;
    ui.expect_text_contains(TASK_HEADER, "Clean bin verify-beta: succeeded")?;
    super::expect_build_line(ui, "cargo clean")?;
    ui.checkpoint("clean-build-output")?;
    ui.click(CARGO)?;
    ui.expect_selected(BUILD_OUTPUT, true)?;
    ui.expect_text_contains(
        TASK_HEADER,
        "Check passed · verify-beta workspace, all targets",
    )?;
    super::expect_build_line(ui, "cargo check")?;
    ui.checkpoint("automatic-check-result")?;
    super::reach_dock_tab(ui, "bottom", BUILD_OUTPUT)?;
    ui.expect_text_contains(TASK_HEADER, "Clean bin verify-beta: succeeded")?;
    super::expect_build_line(ui, "cargo clean")?;
    ui.click("doc.source")?;
    ui.expect_focused("doc.source")?;
    close_bottom(ui)?;
    ui.double_click("view.projects.tree.node.p1/target:verify-alpha:bin:verify-alpha")?;
    ui.expect_text(WORKSPACE, "Workspace: verify-alpha")?;
    ui.expect_text(GIT, "Git: main")?;
    ui.click("menu.run")?;
    ui.click("menu.run.build-configuration.Release")?;
    ui.change_file(&format!("{FIRST}/.hold-check"), FileChange::Write(""))?;
    ui.change_file(&format!("{FIRST}/.entered-check"), FileChange::Write(""))?;
    let checking = ui.trace_mark()?;
    ui.click(CHECK)?;
    ui.expect_trace(
        checking,
        &[("ui.activate", CHECK), ("task.started", "check")],
    )?;
    ui.expect_text_contains(CARGO, "Checking")?;
    ui.expect_file(&format!("{FIRST}/.entered-check"), "in compiler")?;
    ui.checkpoint("unrelated-check-held")?;
    ui.double_click("view.projects.tree.node.p2/target:verify-beta:bin:verify-beta")?;
    ui.expect_text(WORKSPACE, "Workspace: verify-beta")?;
    close_bottom(ui)?;
    let mark = ui.trace_mark()?;
    let prefix = "fn verify_completion() {} fn main() { verify_com";
    replace_source_text(ui, &format!("{prefix}(); }}"))?;
    super::place_cursor(ui, 1, prefix.len() + 1)?;
    let matches = |label: &str| label.starts_with("verify_completion");
    super::reveal_import_completion(ui, matches)?;
    ui.expect_selected(&format!("{}0", super::COMPLETION_ROW), true)?;
    ui.press("enter")?;
    ui.expect_trace(mark, &[("ui.key_down", "enter")])?;
    ui.expect_text_contains("doc.source", "fn main() { verify_completion()")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.expect_text_contains(CARGO, "unsaved changes")?;
    ui.expect_file(SECOND_SOURCE, CLEAN)?;
    ui.expect_no_trace(mark, "rust.check.started")?;
    ui.expect_no_trace(checking, "task.finished")?;
    ui.checkpoint("completion-unsaved")?;
    ui.change_file(&format!("{FIRST}/.hold-check"), FileChange::Remove)?;
    ui.expect_trace(checking, &[("task.finished", "Check bin verify-alpha")])?;
    ui.click("doc.source")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_trace(
        mark,
        &[
            ("rust.check.started", "cargo check"),
            ("rust.check.published", "cargo check"),
        ],
    )?;
    ui.expect_text(CARGO, "Cargo: Check passed")?;
    ui.expect_tooltip(
        CARGO,
        "Check passed · verify-beta workspace, all targets · Debug",
    )?;
    let external = "fn main() { let _value: u8 = 2; }";
    ui.change_file(SECOND_SOURCE, FileChange::Replace(external))?;
    ui.expect_text("doc.source", external)?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_text_contains(CARGO, "saved sources changed")?;
    ui.checkpoint("external-reload-stale")
}
