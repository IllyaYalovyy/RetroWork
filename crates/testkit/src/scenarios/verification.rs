//! Verification status exercised through the same controls on both window drivers.

use std::{fs, io, os::unix::fs::PermissionsExt, path::Path, time::Duration};

use crate::{
    driver::{FileChange, Outcome, Ui},
    e2e::link_toolchain,
    scenarios::{
        ANALYSIS_STATUS, HEALTH_TAB, PROBLEMS_TAB, TASK_HEADER, health_entry, project_node,
        replace_source_text,
    },
};

/// Exercises workspace discovery, Rust analysis, and Cargo verification from the status bar.
pub const RUST_STATUS: &str = "rust-and-cargo-status";
/// The skip reason for native suite runs of the status workflow.
pub const RUST_STATUS_NATIVE_SKIP: Option<&str> =
    Some("Flaky: the unchecked screenshot can fail to match its semantic frame; see #110");
/// Drops the click that retries a failed Cargo check in the second workspace.
pub const DROPPED_STATUS_RETRY: &str = "dropped-cargo-status-retry";
/// The native runner's skip reason for the dropped retry control.
pub const DROPPED_STATUS_RETRY_SKIP: Option<&str> = Some(
    "Flaky: Cargo metadata can time out opening verify-alpha before fault injection; see #108",
);
const WORKSPACE: &str = "status.workspace";
const CARGO: &str = "status.cargo";
const CHECK: &str = "status.check-now";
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
    for (folder, name) in [(FIRST, "verify-alpha"), (SECOND, "verify-beta")] {
        let project = directory.join(folder);
        fs::create_dir_all(project.join("src")).map_err(to_outcome)?;
        fs::create_dir_all(project.join(".retrowork")).map_err(to_outcome)?;
        let write =
            |file: &str, text: &str| fs::write(project.join(file), text).map_err(to_outcome);
        write(
            "Cargo.toml",
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n"
            ),
        )?;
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

fn first_project(ui: &mut Ui<'_>) -> Outcome {
    open(ui, FIRST)?;
    ui.expect_text_contains(WORKSPACE, "Discovering verify-alpha")?;
    ui.checkpoint("discovering")?;
    ui.change_file(&format!("{FIRST}/.hold-discovery"), FileChange::Remove)?;
    ui.expect_text(WORKSPACE, "Workspace: verify-alpha")?;
    ui.double_click(&project_node("target:verify-alpha:bin:verify-alpha"))?;
    ui.expect_text("doc.source", CLEAN)?;
    close_bottom(ui)?;
    ui.expect_text(CARGO, "Cargo: Unchecked")?;
    ui.expect_present("status.enable-checks")?;
    ui.checkpoint("unchecked")?;

    ui.press("f11")?;
    ui.expect_text_contains(CARGO, "Building")?;
    ui.expect_selected(BUILD_OUTPUT, true)?;
    super::expect_build_line(ui, "Compiling verify-alpha")?;
    ui.expect_text_contains(CARGO, "Compiling verify-alpha")?;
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
    ui.expect_text_contains(
        CARGO,
        "Build passed · verify-alpha · bin verify-alpha · Debug",
    )?;
    ui.expect_text_contains(ANALYSIS_STATUS, "Analysis ready")?;
    ui.expect_focused("doc.source")?;

    ui.change_file(&format!("{FIRST}/.stop-analyzer"), FileChange::Write(""))?;
    ui.expect_text_contains(ANALYSIS_STATUS, "Analysis unavailable")?;
    ui.expect_focused("doc.source")?;
    ui.press("end")?;
    ui.type_text(" ")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.expect_text_contains(ANALYSIS_STATUS, "Analysis unavailable")?;
    ui.press("ctrl-z")?;
    ui.expect_absent("dock.bottom")?;
    ui.visible(ANALYSIS_STATUS)?;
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
    ui.expect_text_contains(ANALYSIS_STATUS, "Analysis ready")
}

/// Reaches a broken check in the second workspace with the repair saved but unchecked.
pub fn prepare_status_retry(ui: &mut Ui<'_>) -> Outcome {
    ui.allowing(Duration::from_secs(45), |ui| {
        first_project(ui)?;
        open(ui, SECOND)?;
        ui.expect_text(WORKSPACE, "Workspace: verify-beta")?;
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
        ui.expect_text_contains(CARGO, "Checking verify-beta")?;
        ui.checkpoint("checking")?;
        close_bottom(ui)?;
        ui.click("doc.source")?;
        ui.change_file(&format!("{SECOND}/.hold-check"), FileChange::Remove)?;
        ui.expect_text_contains(CARGO, "Cargo: Check source errors · Checking")?;
        ui.expect_focused("doc.source")?;
        ui.press("home")?;
        ui.type_text(" ")?;
        ui.expect_text("doc.save-state", "Modified")?;
        ui.expect_text_contains(CARGO, "Cargo: Check source errors")?;
        ui.press("ctrl-z")?;
        ui.expect_absent("dock.bottom")?;
        ui.visible(CARGO)?;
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

/// Retries using the visible status control and verifies the result identifies the second project.
pub fn retry_status_check(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(CHECK)?;
    ui.expect_trace(mark, &[("ui.activate", CHECK), ("task.started", "check")])?;
    ui.expect_text_contains(
        CARGO,
        "Check passed · verify-beta · bin verify-beta · Debug",
    )?;
    ui.checkpoint("rechecked")
}

pub(super) fn rust_status(ui: &mut Ui<'_>) -> Outcome {
    prepare_status_retry(ui)?;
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
    ui.click("status.enable-checks")?;
    ui.expect_text(
        CARGO,
        "Cargo: Check passed · verify-beta · bin verify-beta · Debug",
    )?;
    ui.expect_present("view.rust.project-policy.node.warning")?;
    ui.double_click("view.rust.project-policy.node.enable")?;
    ui.expect_text_contains(
        CARGO,
        "Check passed · verify-beta workspace, all targets · Debug",
    )?;
    super::close_rust_policy(ui)?;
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
    ui.expect_text(
        CARGO,
        "Cargo: Check passed · verify-beta workspace, all targets · Debug",
    )?;
    let external = "fn main() { let _value: u8 = 2; }";
    ui.change_file(SECOND_SOURCE, FileChange::Replace(external))?;
    ui.expect_text("doc.source", external)?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_text_contains(CARGO, "saved sources changed")?;
    ui.checkpoint("external-reload-stale")
}
