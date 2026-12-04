//! Native interactions with the Git Changes view and the editor.

use std::{fs, path::Path};

use crate::driver::{Outcome, Ui};

/// Opens grouped Git status and changes a tracked source.
pub const GIT_CHANGES: &str = "git-project-and-editor-status";
/// Drops the shortcut assigned to Changes.
pub const DROPPED_GIT_CHANGES: &str = "dropped-git-changes-shortcut";

const CHANGES: &str = "view.git.changes.node.";
const PROJECT: &str = "view.projects.tree.node.p1/";
const TAB: &str = "dock.bottom.tab.git.changes";

/// Opens Changes through the shortcut and checks the routed input.
pub fn open_git_changes(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-alt-g")?;
    ui.expect_trace(mark, &[("ui.activate", "key.ctrl-alt-g")])?;
    ui.expect_selected(TAB, true)
}

fn git_row(ui: &mut Ui<'_>, suffix: &str) -> Outcome<String> {
    let matches = |id: &str| id.starts_with(CHANGES) && id.ends_with(suffix);
    let snapshot = ui.wait_for(suffix, |frame| {
        frame
            .nodes
            .iter()
            .any(|node| matches(&node.id) && node.visible.is_some())
    })?;
    Ok(snapshot
        .nodes
        .into_iter()
        .find(|node| matches(&node.id) && node.visible.is_some())
        .expect("visible row")
        .id)
}

fn gutter(ui: &mut Ui<'_>, line: usize, label: &str) -> Outcome {
    let id = format!("doc.gutter.{line}");
    ui.wait_for(label, |frame| {
        frame
            .find(&id)
            .and_then(|node| node.value.as_deref())
            .is_some_and(|value| value.contains(label))
    })?;
    Ok(())
}

pub(super) fn git_changes(ui: &mut Ui<'_>) -> Outcome {
    open_git_changes(ui)?;
    ui.wait_for("Git branch in the status bar", |frame| {
        frame
            .with_prefix("status.item.")
            .iter()
            .any(|node| node.label == "Git: git-fixture")
    })?;
    let unstaged = git_row(ui, ":file:src/note.txt")?;
    let staged_file = git_row(ui, ":file:src/staged.txt")?;
    let deleted = git_row(ui, ":file:src/removed.txt")?;
    let snapshot = ui.wait_for("Changes groups", |frame| {
        frame
            .with_prefix(CHANGES)
            .iter()
            .filter(|node| node.visible.is_some())
            .count()
            >= 5
    })?;
    let row = |label| {
        snapshot
            .with_prefix(CHANGES)
            .into_iter()
            .find(|node| node.label == label)
            .map(|node| node.id.as_str())
            .ok_or_else(|| format!("Changes row missing: {label}"))
    };
    let repository = snapshot
        .with_prefix(&format!("{CHANGES}repo:"))
        .first()
        .ok_or("Git worktree row missing")?
        .id
        .clone();
    for (id, child) in [
        (repository.as_str(), row("Staged")?),
        (row("Staged")?, staged_file.as_str()),
        (row("Unstaged")?, unstaged.as_str()),
    ] {
        ui.click(id)?;
        ui.expect_absent(child)?;
        ui.click(id)?;
        ui.visible(child)?;
    }
    expect_label(ui, &staged_file, "src/staged.txt [Added]")?;
    expect_label(ui, &unstaged, "src/note.txt [Modified]")?;
    ui.checkpoint("grouped-changes")?;
    expect_label(ui, &deleted, "src/removed.txt [Deleted]")?;
    ui.click(&deleted)?;
    ui.expect_selected(&deleted, true)?;
    activate_deleted(ui, &deleted)?;
    ui.expect_absent("doc.source")?;
    ui.checkpoint("changes-deleted")?;

    ui.double_click(&staged_file)?;
    ui.expect_text_contains("doc.source", "staged")?;
    ui.double_click(&unstaged)?;
    ui.expect_text_contains("doc.source", "changed")?;
    gutter(ui, 1, "Git: Modified")?;
    gutter(ui, 2, "Git: Deleted")?;
    ui.click(&format!("{PROJECT}file:src"))?;
    expect_label(
        ui,
        &format!("{PROJECT}file:src/note.txt"),
        "note.txt [Modified]",
    )?;
    expect_label(
        ui,
        &format!("{PROJECT}file:src/ignored.txt"),
        "ignored.txt [Ignored]",
    )?;
    ui.checkpoint("index-gutter")?;
    let deleted = format!("{PROJECT}git-deleted:file:src/removed.txt");
    let project = format!("{PROJECT}project");
    expect_label(ui, &deleted, "src/removed.txt [Deleted]")?;
    ui.expect_selected(&project, false)?;
    ui.click(&deleted)?;
    ui.expect_selected(&project, true)?;
    activate_deleted(ui, &deleted)?;
    ui.expect_selected(&project, true)?;
    ui.expect_text_contains("doc.source", "changed")?;
    ui.checkpoint("project-deleted")?;

    ui.click("doc.source")?;
    ui.press("ctrl-end")?;
    ui.type_text("extra")?;
    ui.press("enter")?;
    gutter(ui, 3, "Git: Added")?;
    ui.press("ctrl-s")?;
    ui.expect_file("git-project/src/note.txt", "changed\nkeep\nextra\n")?;
    gutter(ui, 3, "Git: Added")?;

    ui.click("dock.bottom.tab.output")?;
    ui.click("menu.view")?;
    let mark = ui.trace_mark()?;
    ui.click("menu.view.git-changes")?;
    ui.expect_trace(mark, &[("ui.activate", "menu.view.git-changes")])?;
    ui.expect_selected(TAB, true)?;
    ui.click("dock.bottom.tab.output")?;
    ui.click(TAB)?;
    ui.expect_selected(TAB, true)?;
    ui.checkpoint("saved-edit")
}

fn activate_deleted(ui: &mut Ui<'_>, row: &str) -> Outcome {
    const MESSAGE: &str = "This deleted file has no working copy to open";
    let mark = ui.trace_mark()?;
    ui.double_click(row)?;
    ui.expect_trace(mark, &[("ui.mouse_down", ""), ("command.failed", MESSAGE)])?;
    ui.expect_text_contains("status.message", MESSAGE)
}

fn expect_label(ui: &mut Ui<'_>, id: &str, label: &str) -> Outcome {
    ui.wait_for(label, |frame| {
        frame.find(id).is_some_and(|node| node.label == label)
    })?;
    Ok(())
}

fn io<T>(result: std::io::Result<T>, what: &str) -> Outcome<T> {
    result.map_err(|error| format!("{what}: {error}"))
}

/// Builds a Git fixture in the scenario's private directory.
pub fn seed_git(root: &Path) -> Outcome {
    let git = |args: &[&str]| -> Outcome {
        let output = io(
            std::process::Command::new("git")
                .current_dir(root)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args([
                    "-c",
                    "user.name=RetroWork",
                    "-c",
                    "user.email=test@example.invalid",
                ])
                .args(args)
                .output(),
            "run git for the Changes fixture",
        )?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            ))
        }
    };
    io(
        fs::create_dir_all(root.join(".retrowork")),
        "create project metadata directory",
    )?;
    io(
        fs::create_dir_all(root.join("src")),
        "create source directory",
    )?;
    io(
        fs::write(
            root.join(".retrowork/project.toml"),
            "version = 1\nname = \"git-project\"\nprovider = \"projects.files\"\n",
        ),
        "write project metadata",
    )?;
    io(
        fs::write(root.join(".gitignore"), "src/ignored.txt\n"),
        "write ignore rules",
    )?;
    io(
        fs::write(root.join("src/note.txt"), "old\nremove\nkeep\n"),
        "write tracked source",
    )?;
    io(
        fs::write(root.join("src/removed.txt"), "deleted source\n"),
        "write source to be deleted",
    )?;
    git(&["init", "-b", "git-fixture"])?;
    git(&["add", "."])?;
    git(&["commit", "-m", "Create Git fixture"])?;
    io(
        fs::remove_file(root.join("src/removed.txt")),
        "delete tracked source",
    )?;
    io(
        fs::write(root.join("src/note.txt"), "changed\nkeep\n"),
        "modify tracked source",
    )?;
    io(
        fs::write(root.join("src/staged.txt"), "staged\n"),
        "write staged source",
    )?;
    io(
        fs::write(root.join("src/ignored.txt"), "ignored\n"),
        "write ignored source",
    )?;
    git(&["add", "src/staged.txt"])
}
