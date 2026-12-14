//! Native input for Cargo dependency management.

use super::*;

/// Mutates a workspace member's dependencies through Cargo.
pub const CARGO_DEPENDENCY_CHANGES: &str = "cargo-dependency-changes";
/// Drops the click that approves a prepared Cargo invocation.
pub const DROPPED_DEPENDENCY_CONFIRM: &str = "dropped-cargo-dependency-confirm";

const WORKSPACE: &str = "dependency-edit";
const MANIFEST: &str = "dependency-edit/member/Cargo.toml";
const LOCK: &str = "dependency-edit/Cargo.lock";
const INPUT: &str = "view.cargo.dependencies.input";
const FORM_CLOSE: &str = "dialog.cargo.dependencies.close";
const PREVIEW: &str = "dialog.dependency-command.message";
const RUN: &str = "dialog.dependency-command.confirm";
const CANCEL: &str = "dialog.dependency-command.cancel";
const PACKAGE: &str = "package:member/dependencies";
const CRATE: &str = "fixture-crate";

fn wait_for_workspace(ui: &mut Ui<'_>) -> Outcome {
    ui.click(PROJECTS_TAB)?;
    let package = project_node(PACKAGE);
    let snapshot = ui.wait_for("the Cargo workspace or a discovery failure", |snapshot| {
        snapshot.find(&package).is_some()
            || snapshot
                .find("view.projects.tree.node.discovery-1")
                .is_some()
    })?;
    if snapshot.find(&package).is_some() {
        Ok(())
    } else {
        Err(snapshot
            .text("view.output.line.0")
            .unwrap_or("Cargo workspace discovery failed")
            .into())
    }
}

fn open_action(ui: &mut Ui<'_>, action: &str) -> Outcome {
    ui.click(PROJECTS_TAB)?;
    let row = project_node(PACKAGE);
    reveal_project_item(ui, &row)?;
    ui.right_click(&row)?;
    choose_context(ui, PROJECT_MENU, action, &format!("cargo.{action}"))?;
    ui.click(INPUT)
}

fn add(ui: &mut Ui<'_>, dependency: &str, features: &str, kind: &str) -> Outcome {
    open_action(ui, "add-dependency")?;
    ui.type_text(dependency)?;
    ui.click(&format!("{INPUT}.continue"))?;
    expect_label(ui, INPUT, "Features (optional)")?;
    if !features.is_empty() {
        ui.click(INPUT)?;
        ui.type_text(features)?;
    }
    ui.click(&format!("{INPUT}.{kind}"))
}

/// Prepares the Add command preview before the negative control drops confirmation.
pub fn prepare_dependency_change(ui: &mut Ui<'_>) -> Outcome {
    wait_for_workspace(ui)?;
    let mark = ui.trace_mark()?;
    add(ui, "fixture-crate@1", "extra,fast", "normal")?;
    ui.expect_text_contains(PREVIEW, " add --color never --manifest-path ")?;
    ui.expect_text_contains(
        PREVIEW,
        "Cargo.toml --features=extra,fast -- fixture-crate@1",
    )?;
    ui.expect_no_trace(mark, "task.started")
}

/// Approves the exact visible invocation and waits for the task to start.
pub fn confirm_dependency_change(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(RUN)?;
    ui.expect_trace(
        mark,
        &[
            ("dialog.closed", "dependency-command.confirm"),
            ("task.started", "cargo"),
        ],
    )
}

fn finish(ui: &mut Ui<'_>, mark: u64, result: &str) -> Outcome {
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(
            mark,
            &[("task.finished", result), ("project.refreshed", WORKSPACE)],
        )
    })?;
    ui.expect_selected(BUILD_OUTPUT_TAB, true)
}

fn apply(ui: &mut Ui<'_>, result: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    confirm_dependency_change(ui)?;
    finish(ui, mark, result)
}

fn remove(ui: &mut Ui<'_>, dependency: &str, kind: &str) -> Outcome {
    open_action(ui, "remove-dependency")?;
    ui.type_text(dependency)?;
    ui.click(&format!("{INPUT}.{kind}"))?;
    ui.expect_text_contains(PREVIEW, " remove --color never --manifest-path ")
}

fn update(ui: &mut Ui<'_>, spec: &str) -> Outcome {
    open_action(ui, "update-dependencies")?;
    if !spec.is_empty() {
        ui.type_text(spec)?;
    }
    ui.click(&format!("{INPUT}.preview"))
}

fn dirty_sibling_alias(ui: &mut Ui<'_>) -> Outcome {
    browse_files(ui, "member/src")?;
    let alias = file_node("member/src/sibling-draft.toml");
    reveal_project_item(ui, &alias)?;
    ui.double_click(&alias)?;
    ui.expect_text("doc.source", "[package]")?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text("# unsaved sibling manifest")?;
    ui.expect_text("doc.save-state", "Modified")?;

    let sibling = "dependency-edit/sibling/Cargo.toml";
    let manifest = ui.read_file(sibling)?;
    let lock = ui.read_file(LOCK)?;
    let mark = ui.trace_mark()?;
    update(ui, "")?;
    let snapshot = ui.wait_for(
        "a manifest refusal or the Cargo command preview",
        |snapshot| {
            snapshot.find(PREVIEW).is_some()
                || snapshot.text("status.message").is_some_and(|status| {
                    status.contains("Save or discard the edits")
                        && status.contains("sibling-draft.toml")
                })
        },
    )?;
    if snapshot.find(PREVIEW).is_some() {
        return Err("Cargo offered to update while the sibling manifest alias was dirty".into());
    }
    ui.expect_no_trace(mark, "task.started")?;
    ui.expect_file(sibling, &manifest)?;
    ui.expect_file(LOCK, &lock)?;
    ui.checkpoint("dirty-sibling-alias-blocked")?;

    ui.click(FORM_CLOSE)?;
    ui.expect_absent(INPUT)?;
    ui.expect_text("doc.source", "# unsaved sibling manifest")?;
    ui.click("doc.source")?;
    ui.press("ctrl-w")?;
    ui.click("dialog.discard.confirm")?;
    ui.expect_absent("dialog.discard.confirm")?;
    ui.expect_file(sibling, &manifest)
}

fn publish(ui: &mut Ui<'_>, version: &str) -> Outcome {
    let name = format!("fixture-crate-{version}");
    ui.change_file(
        &format!("pending/{name}"),
        FileChange::Rename(&format!("{WORKSPACE}/vendor/{name}")),
    )
}

pub(super) fn manage_dependencies(ui: &mut Ui<'_>) -> Outcome {
    wait_for_workspace(ui)?;
    let initial = ui.read_file(MANIFEST)?;
    let root_path = "dependency-edit/Cargo.toml";
    let root = ui.read_file(root_path)?;
    browse_files(ui, "member")?;
    let manifest = file_node("member/Cargo.toml");
    reveal_project_item(ui, &manifest)?;
    ui.double_click(&manifest)?;
    ui.expect_text("doc.source", "[package]")?;

    let mark = ui.trace_mark()?;
    prepare_dependency_change(ui)?;
    ui.checkpoint("add-command-preview")?;
    ui.click(CANCEL)?;
    ui.expect_absent(PREVIEW)?;
    ui.expect_no_trace(mark, "task.started")?;
    ui.expect_file(MANIFEST, &initial)?;

    dirty_manifest(ui, &initial)?;
    prepare_dependency_change(ui)?;
    apply(ui, "Add Dependency member: succeeded")?;
    expect_build_line(ui, "Adding fixture-crate")?;
    let added = ui.read_file(MANIFEST)?;
    if !added.contains("version = \"1\"") || !added.contains("features = [\"extra\", \"fast\"]") {
        return Err("Cargo did not write the requested version and features".into());
    }
    ui.click("doc.source")?;
    ui.press("ctrl-f")?;
    ui.type_text("fixture-crate")?;
    ui.expect_text("doc.find.count", "1/1")?;
    ui.press("escape")?;
    ui.expect_file(root_path, &root)?;
    reveal_project_item(ui, &project_node(PACKAGE))?;
    ui.click(&project_node(PACKAGE))?;
    expect_label(
        ui,
        &project_node(&format!("{PACKAGE}/0")),
        "fixture-crate 1.0.0",
    )?;
    ui.checkpoint("normal-dependency-added")?;

    for (kind, section) in [("dev", "dev-dependencies"), ("build", "build-dependencies")] {
        add(ui, CRATE, "", kind)?;
        ui.expect_text_contains(PREVIEW, &format!("--{kind} -- {CRATE}"))?;
        apply(ui, "Add Dependency member: succeeded")?;
        if !ui.read_file(MANIFEST)?.contains(&format!("[{section}]")) {
            return Err(format!("Cargo did not write [{section}]"));
        }
    }
    ui.checkpoint("all-dependency-kinds")?;

    dirty_sibling_alias(ui)?;
    for (version, spec) in [("1.1.0", CRATE), ("1.2.0", "")] {
        publish(ui, version)?;
        update(ui, spec)?;
        ui.expect_text_contains(PREVIEW, " update --color never --manifest-path ")?;
        if !spec.is_empty() {
            ui.expect_text_contains(PREVIEW, &format!("-- {spec}"))?;
        }
        apply(ui, "Update Dependencies member: succeeded")?;
        expect_build_line(ui, &format!("-> v{version}"))?;
        if !ui
            .read_file(LOCK)?
            .contains(&format!("version = \"{version}\""))
        {
            return Err(format!("Cargo.lock did not record {version}"));
        }
        ui.checkpoint(&format!("updated-{version}"))?;
    }

    let before_error = ui.read_file(MANIFEST)?;
    remove(ui, "missing-crate", "dev")?;
    apply(ui, "Remove Dependency member: failed")?;
    expect_build_line(ui, "error:")?;
    expect_build_line(ui, "missing-crate")?;
    ui.expect_file(MANIFEST, &before_error)?;
    ui.checkpoint("cargo-remove-error")?;

    for kind in ["normal", "dev", "build"] {
        remove(ui, CRATE, kind)?;
        apply(ui, "Remove Dependency member: succeeded")?;
    }
    ui.click(PROJECTS_TAB)?;
    ui.expect_absent(&project_node(&format!("{PACKAGE}/0")))?;
    let removed = ui.read_file(MANIFEST)?;
    if removed.contains(CRATE) || !removed.starts_with("# keep this edit\n") {
        return Err("Cargo did not remove the dependencies while retaining the saved edit".into());
    }
    ui.expect_file(root_path, &root)?;
    ui.checkpoint("dependencies-removed")
}

fn dirty_manifest(ui: &mut Ui<'_>, initial: &str) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.type_text("# keep this edit")?;
    ui.press("enter")?;
    ui.expect_text("doc.save-state", "Modified")?;
    let mark = ui.trace_mark()?;
    add(ui, "fixture-crate@1", "extra,fast", "normal")?;
    ui.expect_text_contains("status.message", "Save or discard the edits")?;
    ui.expect_absent(PREVIEW)?;
    ui.expect_no_trace(mark, "task.started")?;
    ui.expect_file(MANIFEST, initial)?;
    ui.checkpoint("dirty-manifest-blocked")?;
    ui.click(FORM_CLOSE)?;
    ui.click("doc.source")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_file(MANIFEST, &format!("# keep this edit\n{initial}"))
}
