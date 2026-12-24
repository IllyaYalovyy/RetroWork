//! Native interactions with the Git Changes view, the review and the editor.

use std::{fs, os::unix::fs::PermissionsExt as _, path::Path};

use super::{NativeRun, NativeScenario};
use crate::driver::{FileChange, Outcome, Ui};

pub(super) const SCENARIO: NativeScenario = NativeScenario {
    name: "editable-git-change-review",
    proves: "edits, stages and undoes changes in the review of a worktree, follows them in the Changes view and the ordinary editor, and commits",
    run: NativeRun::GitProject(git_changes),
    checkpoints: &[
        "grouped-changes",
        "review-deleted",
        "review-one-column",
        "review-side-by-side",
        "review-staged-change",
        "review-against-staged",
        "project-deleted",
        "ordinary-gutter",
        "dock-tab-navigation",
        "commit-hook-failed",
        "commit-created",
        "commit-amended",
    ],
};

const CHANGES: &str = "view.git.changes.node.";
const PROJECT: &str = "view.projects.tree.node.p1/";
const TAB: &str = "dock.left.tab.git.changes";
const NOTE_REVIEW: &str = "doc.review.src/note.txt";
const PLACE: &str = "doc.review.place";
const MESSAGE: &str = "view.git.changes.input";
const COMMIT: &str = "view.git.changes.input.commit";
const HISTORY: &str = "git-project/.git/logs/HEAD";
const NOTE: &str = "git-project/src/note.txt";
const SCROLL: &str = "git-project/src/view-scroll.txt";
const REJECT: &str = "git-project/.git/reject-commit";
const WORKING: &str = "changed\nkeep\nalpha\nbeta\ngamma\nomega\nnew end\n";
/// The working file after the scenario typed in the review.
const EDITED: &str = "changed\nkeep\nalpha\nbeta\ngamma\nomega\nnew end here\n";

/// Goes to the next change of the review and checks that the shortcut did it.
fn next_change(ui: &mut Ui<'_>, place: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-alt-j")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-alt-j"),
            ("command.executed", "review.next-change"),
        ],
    )?;
    ui.expect_text(PLACE, place)
}

/// The control `part` of `src/note.txt` in the review.
fn note(part: &str) -> String {
    format!("{NOTE_REVIEW}{part}")
}

/// Opens Changes through the shortcut and checks the routed input.
pub fn open_git_changes(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-alt-g")?;
    ui.expect_trace(mark, &[("ui.activate", "key.ctrl-alt-g")])?;
    ui.expect_selected(TAB, true)
}

pub(super) fn git_row(ui: &mut Ui<'_>, suffix: &str) -> Outcome<String> {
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
    ui.expect_text("status.git", "Git: git-fixture")?;
    inspect_changes(ui)?;
    review_changes(ui)?;
    edit_ordinary_source(ui)?;
    exercise_git_writes(ui)
}

/// Folds the groups of the Changes view and checks their rows.
fn inspect_changes(ui: &mut Ui<'_>) -> Outcome {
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
    expect_label(ui, &deleted, "src/removed.txt [Deleted]")?;
    ui.checkpoint("grouped-changes")
}

/// Works through the review: goes to files from the Changes view, edits the
/// working file, and stages and undoes single changes.
fn review_changes(ui: &mut Ui<'_>) -> Outcome {
    let unstaged = git_row(ui, ":file:src/note.txt")?;
    let deleted = git_row(ui, ":file:src/removed.txt")?;
    let staged_file = git_row(ui, ":file:src/staged.txt")?;
    ui.double_click(&deleted)?;
    ui.expect_selected("doc.review.src/removed.txt", true)?;
    ui.expect_text("doc.review.src/removed.txt", "Deleted +0 −1")?;
    ui.checkpoint("review-deleted")?;
    ui.double_click(&staged_file)?;
    ui.expect_selected("doc.review.src/staged.txt", true)?;
    ui.expect_text("doc.review.src/staged.txt.stage", "staged")?;
    ui.double_click(&unstaged)?;
    ui.expect_focused(&note(".source"))?;
    ui.expect_text(NOTE_REVIEW, "Modified +2 −3")?;
    ui.expect_text(PLACE, "1 of 5 changes")?;
    // There is no room for two columns until the user asks for them.
    ui.expect_absent(&note(".old"))?;
    ui.checkpoint("review-one-column")?;
    ui.click("doc.review.sides")?;
    ui.visible(&note(".old"))?;
    ui.expect_focused(&note(".source"))?;

    // The review follows what is typed in it.
    next_change(ui, "2 of 5 changes")?;
    ui.press("end")?;
    ui.type_text(" here")?;
    ui.expect_text(NOTE_REVIEW, "Modified +2 −3 unsaved")?;
    ui.expect_file(NOTE, WORKING)?;
    ui.checkpoint("review-side-by-side")?;

    // Staging one change saves the file and leaves the other change out.
    let mark = ui.trace_mark()?;
    let stage = note(".change.2.stage");
    ui.click(&stage)?;
    ui.expect_trace(mark, &[("ui.activate", &stage)])?;
    ui.expect_text(&stage, "staged")?;
    ui.expect_text(&note(".change.1.stage"), "not staged")?;
    ui.expect_file(NOTE, EDITED)?;
    group_row(ui, "Staged", ":file:src/note.txt")?;
    ui.expect_text(NOTE_REVIEW, "Modified +2 −3")?;
    ui.checkpoint("review-staged-change")?;

    ui.click(&note(".change.1.revert"))?;
    ui.expect_text(NOTE_REVIEW, "Modified +1 −1 unsaved")?;
    ui.press("ctrl-z")?;
    ui.expect_text(NOTE_REVIEW, "Modified +2 −3")?;

    // The change that is staged is no change against the index.
    ui.click("doc.review.base")?;
    ui.click("doc.review.base.index")?;
    ui.expect_text(NOTE_REVIEW, "Modified +1 −2")?;
    ui.checkpoint("review-against-staged")?;
    ui.click("doc.review.base")?;
    ui.click("doc.review.base.commit")?;
    ui.expect_text(NOTE_REVIEW, "Modified +2 −3")?;

    // The header opens the file on its own.
    ui.click(&note(".open"))?;
    ui.expect_focused("doc.source")?;
    // The caret is where the undone edit left it.
    ui.expect_text("doc.source", "keep")
}

/// Edits the file in its own tab and checks its marks and its project rows.
fn edit_ordinary_source(ui: &mut Ui<'_>) -> Outcome {
    gutter(ui, 1, "Git: Modified relative to index")?;
    gutter(ui, 2, "Git: Deleted")?;
    super::reach_dock_tab(ui, "left", super::PROJECTS_TAB)?;
    let note_row = format!("{PROJECT}file:src/note.txt");
    expect_label(ui, &note_row, "note.txt [Modified]")?;
    ui.expect_selected(&note_row, true)?;
    expect_label(
        ui,
        &format!("{PROJECT}file:src/ignored.txt"),
        "ignored.txt [Ignored]",
    )?;
    let deleted = format!("{PROJECT}git-deleted:file:src/removed.txt");
    let project = format!("{PROJECT}project");
    expect_label(ui, &deleted, "src/removed.txt [Deleted]")?;
    ui.expect_selected(&project, false)?;
    ui.click(&deleted)?;
    ui.expect_selected(&project, true)?;
    activate_deleted(ui, &deleted)?;
    ui.expect_selected(&project, true)?;
    ui.expect_text("doc.source", "keep")?;
    ui.checkpoint("project-deleted")?;

    ui.click("doc.source")?;
    ui.press("ctrl-end")?;
    ui.type_text("extra")?;
    ui.press("shift-home")?;
    gutter(ui, 8, "Git: Added")?;
    ui.expect_text_contains("doc.selection", "extra")?;
    ui.press("end")?;
    ui.press("enter")?;
    ui.press("ctrl-s")?;
    ui.expect_file(NOTE, &format!("{EDITED}extra\n"))?;
    gutter(ui, 8, "Git: Added relative to index")?;
    ui.checkpoint("ordinary-gutter")?;

    ui.expect_selected(TAB, false)?;
    ui.click("menu.view")?;
    let mark = ui.trace_mark()?;
    ui.click("menu.view.git-changes")?;
    ui.expect_trace(mark, &[("ui.activate", "menu.view.git-changes")])?;
    ui.expect_selected(TAB, true)?;
    super::reach_dock_tab(ui, "left", super::PROJECTS_TAB)?;
    super::reach_dock_tab(ui, "left", TAB)?;
    ui.checkpoint("dock-tab-navigation")
}

/// Clicks Commit and proves that the pointer reached the submission control.
pub fn click_git_commit(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(COMMIT)?;
    ui.expect_trace(mark, &[("ui.activate", COMMIT)])
}

fn write_message(ui: &mut Ui<'_>, text: &str) -> Outcome {
    ui.click(MESSAGE)?;
    ui.expect_focused(MESSAGE)?;
    ui.press("ctrl-a")?;
    ui.type_text(text)?;
    ui.expect_text(MESSAGE, text)
}

fn group_row(ui: &mut Ui<'_>, group: &str, path: &str) -> Outcome<String> {
    let snapshot = ui.wait_for(path, |frame| {
        frame
            .with_prefix(&format!("{CHANGES}{group}:"))
            .iter()
            .any(|node| node.id.ends_with(path) && node.visible.is_some())
    })?;
    Ok(snapshot
        .with_prefix(&format!("{CHANGES}{group}:"))
        .into_iter()
        .find(|node| node.id.ends_with(path) && node.visible.is_some())
        .expect("visible change")
        .id
        .clone())
}

fn file_action(ui: &mut Ui<'_>, row: &str, item: &str) -> Outcome {
    ui.right_click(row)?;
    let id = format!("context.tree.git.changes.{item}");
    let mark = ui.trace_mark()?;
    ui.click(&id)?;
    ui.expect_trace(mark, &[("ui.activate", &id)])
}

fn exercise_git_writes(ui: &mut Ui<'_>) -> Outcome {
    let staged = group_row(ui, "Staged", ":file:src/staged.txt")?;
    file_action(ui, &staged, "unstage-file")?;
    let unstaged = group_row(ui, "Unstaged", ":file:src/staged.txt")?;
    ui.expect_absent(&staged)?;
    file_action(ui, &unstaged, "stage-file")?;
    group_row(ui, "Staged", ":file:src/staged.txt")?;
    ui.expect_absent(&unstaged)?;

    // The change at the caret by keyboard: staged, taken out again, undone.
    let note_row = group_row(ui, "Unstaged", ":file:src/note.txt")?;
    ui.double_click(&note_row)?;
    ui.expect_text(PLACE, "1 of 5 changes")?;
    ui.press("ctrl-alt-a")?;
    ui.expect_text(&note(".change.1.stage"), "staged")?;
    ui.press("ctrl-alt-a")?;
    ui.expect_text(&note(".change.1.stage"), "not staged")?;
    ui.press("ctrl-alt-r")?;
    ui.expect_text(NOTE_REVIEW, "Modified +2 −1 unsaved")?;
    ui.press("ctrl-s")?;
    let after = format!(
        "old\nremove\n{}extra\n",
        EDITED.strip_prefix("changed\n").unwrap()
    );
    ui.expect_file(NOTE, &after)?;
    ui.click(&note(".open"))?;
    ui.expect_focused("doc.source")?;
    ui.press("ctrl-end")?;
    ui.type_text("unsaved draft")?;
    ui.expect_text_contains("doc.source", "unsaved draft")?;
    ui.expect_text("doc.save-state", "Modified")?;
    let note_row = group_row(ui, "Unstaged", ":file:src/note.txt")?;
    file_action(ui, &note_row, "discard-file")?;
    ui.expect_text_contains("status.message", "has unsaved edits")?;
    ui.expect_absent("dialog.git-discard.message")?;
    file_action(ui, &note_row, "stage-file")?;
    ui.expect_text_contains(
        "status.message",
        "Staged content may differ from unsaved editor text",
    )?;
    ui.expect_text_contains("doc.source", "unsaved draft")?;
    ui.expect_file(NOTE, &after)?;

    let scroll = group_row(ui, "Unstaged", ":file:src/view-scroll.txt")?;
    let before = ui.read_file(SCROLL)?;
    file_action(ui, &scroll, "discard-file")?;
    ui.expect_text_contains("dialog.git-discard.message", "all unstaged changes")?;
    ui.expect_text_contains("dialog.git-discard.message", "src/view-scroll.txt")?;
    let external = format!("{before}new external change\n");
    ui.change_file(SCROLL, FileChange::Write(&external))?;
    ui.click("dialog.git-discard.confirm")?;
    ui.expect_text_contains("status.message", "changed in the meantime")?;
    ui.expect_absent("dialog.git-discard.message")?;
    ui.expect_file(SCROLL, &external)?;
    file_action(ui, &scroll, "discard-file")?;
    ui.click("dialog.git-discard.confirm")?;
    ui.expect_text_contains("status.message", "Discarded file changes")?;
    ui.expect_absent("dialog.git-discard.message")?;
    ui.expect_file(
        SCROLL,
        before.strip_suffix("append\n").expect("fixture append"),
    )?;

    let history = ui.read_file(HISTORY)?;
    ui.change_file(REJECT, FileChange::Write("reject\n"))?;
    write_message(ui, "Compose selected changes")?;
    ui.press("enter")?;
    ui.expect_text_contains("status.message", "Git commit failed")?;
    ui.expect_output_contains("fixture hook refused the commit")?;
    ui.expect_file(HISTORY, &history)?;
    ui.checkpoint("commit-hook-failed")?;
    ui.change_file(REJECT, FileChange::Remove)?;
    ui.click(TAB)?;
    ui.expect_text(MESSAGE, "Compose selected changes")?;
    click_git_commit(ui)?;
    ui.expect_text_contains("status.message", "Created commit")?;
    let created = ui.read_file(HISTORY)?;
    if !created.contains("RetroWork Native <native@example.invalid>")
        || !created.contains("commit: Compose selected changes")
    {
        return Err(format!(
            "Expected the commit and fixture identity in HEAD history: {created}"
        ));
    }
    ui.expect_text_contains("doc.source", "unsaved draft")?;
    ui.expect_file(NOTE, &after)?;
    ui.checkpoint("commit-created")?;
    write_message(ui, "Amended selected changes")?;
    let mark = ui.trace_mark()?;
    ui.click("view.git.changes.input.amend")?;
    ui.expect_trace(mark, &[("ui.activate", "view.git.changes.input.amend")])?;
    ui.expect_text_contains("status.message", "Amended commit")?;
    if !ui
        .read_file(HISTORY)?
        .contains("commit (amend): Amended selected changes")
    {
        return Err("Expected an amended commit in HEAD history".into());
    }
    ui.expect_text_contains("doc.source", "unsaved draft")?;
    ui.expect_file(NOTE, &after)?;
    ui.checkpoint("commit-amended")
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

/// Runs Git against a private fixture with host Git configuration disabled.
pub fn git_fixture(root: &Path, args: &[&str]) -> Outcome<String> {
    let output = io(
        std::process::Command::new("git")
            .current_dir(root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .args(args)
            .output(),
        "run Git for a private fixture",
    )?;
    if output.status.success() {
        String::from_utf8(output.stdout).map_err(|error| error.to_string())
    } else {
        Err(format!(
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

/// Builds a Git fixture in the scenario's private directory.
pub fn seed_git(root: &Path) -> Outcome {
    let git = |args: &[&str]| -> Outcome {
        let identity = [
            "-c",
            "user.name=RetroWork",
            "-c",
            "user.email=test@example.invalid",
        ];
        git_fixture(root, &[&identity, args].concat()).map(drop)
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
        fs::write(
            root.join("src/note.txt"),
            "old\nremove\nkeep\nalpha\nbeta\ngamma\nomega\nold end\n",
        ),
        "write tracked source",
    )?;
    io(
        fs::write(root.join("src/removed.txt"), "deleted source\n"),
        "write source to be deleted",
    )?;
    let scroll = (1..=80)
        .map(|line| format!("base line {line:03}\n"))
        .collect::<String>();
    io(
        fs::write(root.join("src/view-scroll.txt"), &scroll),
        "write scrollable base",
    )?;
    git(&["init", "-b", "git-fixture"])?;
    git(&["add", "."])?;
    git(&["commit", "-m", "Create Git fixture"])?;
    io(
        fs::write(
            root.join("src/view-scroll.txt"),
            format!("{scroll}append\n"),
        ),
        "append to working file",
    )?;
    io(
        std::os::unix::fs::symlink("note.txt", root.join("src/skip-link.txt")),
        "create unavailable change",
    )?;
    io(
        fs::remove_file(root.join("src/removed.txt")),
        "delete tracked source",
    )?;
    io(
        fs::write(root.join("src/note.txt"), WORKING),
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
    git(&["add", "src/staged.txt"])?;
    git(&["config", "user.name", "RetroWork Native"])?;
    git(&["config", "user.email", "native@example.invalid"])?;
    git(&["config", "commit.gpgsign", "false"])?;
    git(&["config", "core.hooksPath", ".git/hooks"])?;
    let hook = root.join(".git/hooks/pre-commit");
    io(
        fs::write(
            &hook,
            "#!/bin/sh\nif test -f .git/reject-commit; then\n  echo 'fixture hook refused the commit' >&2\n  exit 1\nfi\n",
        ),
        "write commit hook",
    )?;
    io(
        fs::set_permissions(hook, fs::Permissions::from_mode(0o700)),
        "enable commit hook",
    )
}
