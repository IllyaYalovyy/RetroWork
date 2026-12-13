//! Native interactions with the Git Changes view and the editor.

use std::{fs, os::unix::fs::PermissionsExt as _, path::Path};

use crate::driver::{FileChange, Outcome, Ui};

/// Opens grouped Git status and changes a tracked source.
pub const GIT_REVIEW: &str = "editable-git-change-review";
/// Drops navigation after a working comparison is open.
pub const DROPPED_GIT_REVIEW: &str = "dropped-git-next-change";
/// Drops the shortcut that opens the Changes view.
pub const DROPPED_GIT_CHANGES: &str = "dropped-git-changes-shortcut";
/// Drops the commit button after a valid draft has been entered.
pub const DROPPED_GIT_COMMIT: &str = "dropped-git-commit-button";

const CHANGES: &str = "view.git.changes.node.";
const PROJECT: &str = "view.projects.tree.node.p1/";
const TAB: &str = "dock.bottom.tab.git.changes";
const BASE: &str = "doc.comparison.base";
const DIFF: &str = "doc.comparison";
const BASE_SOURCE: &str = "doc.comparison.base.source";
const MESSAGE: &str = "view.git.changes.input";
const COMMIT: &str = "view.git.changes.input.commit";
const HISTORY: &str = "git-project/.git/logs/HEAD";
const NOTE: &str = "git-project/src/note.txt";
const SCROLL: &str = "git-project/src/view-scroll.txt";
const REJECT: &str = "git-project/.git/reject-commit";
const WORKING: &str = "changed\nkeep\nalpha\nbeta\ngamma\nomega\nnew end\n";
pub(super) const LONG_GENERATED_FILE: &str = concat!(
    "generated/emitted_workspace_metadata_for_the_native_project_tree_fixture_",
    "with_a_filename_long_enough_to_require_truncation_in_both_the_projects_dock_",
    "and_the_git_changes_view_at_the_default_test_window_size.rs",
);
pub(super) const REMOVED_GENERATED_FILE: &str = "generated/removed.rs";

/// Opens a review with successive hunks for the dropped-input control.
pub fn prepare_git_review(ui: &mut Ui<'_>) -> Outcome {
    open_git_changes(ui)?;
    let note = git_row(ui, ":file:src/note.txt")?;
    ui.double_click(&note)?;
    ui.expect_text_contains(DIFF, "2 hunks")?;
    ui.expect_text_contains("doc.position", "Ln 1,")
}

/// Advances to the second hunk and checks that the shortcut reached it.
pub fn next_git_change(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-alt-j")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-alt-j"),
            ("command.executed", "git.next-change"),
        ],
    )?;
    ui.expect_text_contains("doc.position", "Ln 7,")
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
    review_git_changes(ui)?;
    exercise_git_writes(ui)
}

/// Exercises the editable comparison and project status controls.
pub fn review_git_changes(ui: &mut Ui<'_>) -> Outcome {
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
    ui.double_click(&deleted)?;
    ui.expect_text_contains(BASE, "index · src/removed.txt")?;
    ui.expect_text_contains(DIFF, "1 hunk")?;
    ui.expect_text_contains("doc.empty", "No working file on disk")?;
    ui.expect_absent("doc.source")?;
    ui.checkpoint("changes-deleted")?;

    ui.double_click(&staged_file)?;
    ui.expect_text_contains("doc.source", "staged")?;
    ui.expect_text_contains(BASE, "HEAD · src/staged.txt")?;
    ui.expect_text_contains(DIFF, "No file in base")?;
    ui.checkpoint("head-addition")?;
    ui.double_click(&unstaged)?;
    ui.expect_text_contains("doc.source", "changed")?;
    ui.expect_text_contains(BASE, "index · src/note.txt")?;
    ui.expect_text_contains(DIFF, "2 hunks")?;
    gutter(ui, 1, "Git: Modified")?;
    gutter(ui, 2, "Git: Deleted")?;
    next_git_change(ui)?;
    git_menu(ui, "revert-hunk")?;
    ui.expect_text_contains("doc.source", "old end")?;
    ui.expect_text_contains(DIFF, "1 hunk")?;
    ui.checkpoint("reverted-hunk")?;
    ui.press("ctrl-z")?;
    ui.expect_text_contains("doc.source", "new end")?;
    ui.expect_text_contains(DIFF, "2 hunks")?;
    ui.press("ctrl-alt-r")?;
    ui.expect_text_contains("doc.source", "old end")?;
    ui.press("ctrl-z")?;
    ui.expect_text_contains(DIFF, "2 hunks")?;
    git_menu(ui, "previous-change")?;
    ui.expect_text_contains("doc.position", "Ln 1,")?;
    git_menu(ui, "next-change")?;
    ui.expect_text_contains("doc.position", "Ln 7,")?;
    ui.press("ctrl-alt-j")?;
    ui.expect_text_contains(BASE, "index · src/removed.txt")?;
    ui.expect_text_contains(DIFF, "1 hunk")?;
    ui.press("ctrl-alt-j")?;
    ui.expect_text_contains(BASE, "index · src/view-scroll.txt")?;
    ui.expect_text_contains("doc.position", "Ln 81,")?;
    exercise_base_pane(ui)?;
    ui.press("ctrl-alt-k")?;
    ui.expect_text_contains(BASE, "index · src/removed.txt")?;
    ui.expect_text_contains(DIFF, "1 hunk")?;
    ui.press("ctrl-alt-k")?;
    ui.expect_text_contains(BASE, "index · src/note.txt")?;
    // The cursor was already on line 7; the hunk count shows the refresh.
    ui.expect_text_contains(DIFF, "2 hunks")?;
    ui.expect_text_contains("doc.position", "Ln 7,")?;
    ui.press("ctrl-alt-k")?;
    ui.expect_text_contains("doc.position", "Ln 1,")?;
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
    ui.press("shift-home")?;
    gutter(ui, 8, "Git: Added")?;
    ui.expect_text_contains("doc.selection", "extra")?;
    ui.press("end")?;
    ui.press("enter")?;
    gutter(ui, 8, "Git: Added")?;
    ui.press("ctrl-s")?;
    ui.expect_file("git-project/src/note.txt", &format!("{WORKING}extra\n"))?;
    gutter(ui, 8, "Git: Added")?;
    ui.checkpoint("saved-edit")?;
    git_menu(ui, "close-comparison")?;
    ui.expect_absent(DIFF)?;
    ui.expect_focused("doc.source")?;
    ui.press("up")?;
    ui.expect_text_contains("doc.source", "extra")?;
    gutter(ui, 1, "Git: Modified relative to index")?;
    gutter(ui, 8, "Git: Added relative to index")?;
    ui.press("ctrl-end")?;
    ui.type_text("ordinary")?;
    ui.press("enter")?;
    gutter(ui, 9, "Git: Added relative to index")?;
    ui.press("ctrl-s")?;
    ui.expect_file(
        "git-project/src/note.txt",
        &format!("{WORKING}extra\nordinary\n"),
    )?;
    gutter(ui, 9, "Git: Added relative to index")?;
    ui.checkpoint("ordinary-gutter")?;

    super::reach_dock_tab(ui, "bottom", super::BOTTOM_OUTPUT)?;
    ui.click("menu.view")?;
    let mark = ui.trace_mark()?;
    ui.click("menu.view.git-changes")?;
    ui.expect_trace(mark, &[("ui.activate", "menu.view.git-changes")])?;
    ui.expect_selected(TAB, true)?;
    super::reach_dock_tab(ui, "bottom", super::BOTTOM_OUTPUT)?;
    super::reach_dock_tab(ui, "bottom", TAB)?;
    ui.checkpoint("dock-tab-navigation")
}

/// Enters a valid commit draft before testing delivery of the button click.
pub fn prepare_git_commit(ui: &mut Ui<'_>) -> Outcome {
    open_git_changes(ui)?;
    git_row(ui, ":file:src/staged.txt")?;
    write_message(ui, "Commit staged fixture")
}

/// Clicks Commit and proves that the pointer reached the submission control.
pub fn click_git_commit(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(COMMIT)?;
    ui.expect_trace(mark, &[("ui.activate", COMMIT)])
}

/// Checks that withholding the pointer event left the fixture without a new commit.
pub fn expect_git_commit_undelivered(ui: &mut Ui<'_>) -> Outcome {
    let history = ui.read_file(HISTORY)?;
    if history.lines().count() != 1 || !history.contains("commit (initial): Create Git fixture") {
        return Err(format!("HEAD changed without the Commit click: {history}"));
    }
    ui.expect_text(MESSAGE, "Commit staged fixture")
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
    let bounds = ui.visible("dock.bottom")?.visible.expect("bottom dock");
    let (x, y) = super::bottom_divider(&bounds);
    ui.drag((x, y), (x, y - 100.))?;
    ui.expect_extent("dock.bottom", true, bounds.height + 100.)?;
    let staged = group_row(ui, "Staged", ":file:src/staged.txt")?;
    file_action(ui, &staged, "unstage-file")?;
    let unstaged = group_row(ui, "Unstaged", ":file:src/staged.txt")?;
    ui.expect_absent(&staged)?;
    file_action(ui, &unstaged, "stage-file")?;
    group_row(ui, "Staged", ":file:src/staged.txt")?;
    ui.expect_absent(&unstaged)?;

    let note = group_row(ui, "Unstaged", ":file:src/note.txt")?;
    ui.double_click(&note)?;
    ui.expect_text_contains(DIFF, "2 hunks")?;
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    git_menu(ui, "stage-hunk")?;
    ui.expect_text_contains("status.message", "Staged hunk")?;
    let staged_note = group_row(ui, "Staged", ":file:src/note.txt")?;
    ui.visible(&note)?;
    ui.double_click(&staged_note)?;
    ui.expect_text_contains(BASE, "HEAD · src/note.txt")?;
    git_menu(ui, "staged-patch")?;
    ui.expect_text_contains(DIFF, "Staged hunk 1 of 1")?;
    ui.checkpoint("staged-hunk")?;
    git_menu(ui, "unstage-hunk")?;
    ui.expect_text_contains("status.message", "Unstaged hunk")?;
    ui.expect_absent(&staged_note)?;
    ui.double_click(&note)?;
    ui.expect_text_contains(BASE, "index · src/note.txt")?;
    ui.expect_text_contains(DIFF, "2 hunks")?;
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    git_menu(ui, "discard-hunk")?;
    ui.expect_text_contains("dialog.git-discard.message", "working hunk")?;
    ui.expect_text_contains("dialog.git-discard.message", "src/note.txt")?;
    ui.checkpoint("confirm-discard-hunk")?;
    ui.click("dialog.git-discard.cancel")?;
    ui.expect_absent("dialog.git-discard.message")?;
    ui.expect_file(NOTE, &format!("{WORKING}extra\nordinary\n"))?;
    git_menu(ui, "discard-hunk")?;
    ui.click("dialog.git-discard.confirm")?;
    ui.expect_text_contains("status.message", "Discarded hunk")?;
    ui.expect_absent("dialog.git-discard.message")?;
    let after = format!(
        "old\nremove\n{}extra\nordinary\n",
        WORKING.strip_prefix("changed\n").unwrap()
    );
    ui.expect_file(NOTE, &after)?;

    // Discard writes to disk before the editor's file watcher adopts the new text.
    ui.expect_text_contains("doc.source", "old")?;
    ui.expect_text_contains(DIFF, "1 hunk")?;
    ui.click("doc.source")?;
    ui.expect_focused("doc.source")?;
    ui.press("ctrl-end")?;
    ui.type_text("unsaved draft")?;
    ui.expect_text_contains("doc.source", "unsaved draft")?;
    ui.expect_text("doc.save-state", "Modified")?;
    file_action(ui, &note, "discard-file")?;
    ui.expect_text_contains("status.message", "has unsaved edits")?;
    ui.expect_absent("dialog.git-discard.message")?;
    file_action(ui, &note, "stage-file")?;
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
    ui.expect_text_contains("status.message", "no longer matches")?;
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

fn exercise_base_pane(ui: &mut Ui<'_>) -> Outcome {
    let bounds = ui.visible(BASE_SOURCE)?.visible.expect("visible base pane");
    let gutter_x = bounds.x + 22.;
    let mark = ui.trace_mark()?;
    ui.click_at(gutter_x, bounds.y + bounds.height - 10.)?;
    ui.expect_focused(BASE_SOURCE)?;
    ui.expect_text(BASE_SOURCE, "80..=80")?;
    ui.expect_trace(mark, &[("ui.mouse_down", "")])?;
    ui.checkpoint("append-revealed")?;

    ui.click_at(gutter_x, bounds.y + 26.)?;
    let before_scroll = ui.wait_for("a selected line at the top of the base pane", |frame| {
        base_selection_start(frame.text(BASE_SOURCE)).is_some_and(|line| line < 80)
    })?;
    let before_scroll =
        base_selection_start(before_scroll.text(BASE_SOURCE)).expect("selected base line");
    let mark = ui.trace_mark()?;
    ui.press("pageup")?;
    ui.click_at(gutter_x, bounds.y + 26.)?;
    ui.wait_for("base selection moved above the append", |frame| {
        base_selection_start(frame.text(BASE_SOURCE)).is_some_and(|line| line < before_scroll)
    })?;
    ui.expect_trace(mark, &[("ui.key_down", "pageup"), ("ui.mouse_down", "")])?;
    let mark = ui.trace_mark()?;
    ui.press("home")?;
    ui.click_at(gutter_x, bounds.y + 16.)?;
    ui.expect_text(BASE_SOURCE, "1..=1")?;
    ui.expect_trace(mark, &[("ui.key_down", "home"), ("ui.mouse_down", "")])?;
    let mark = ui.trace_mark()?;
    ui.press("shift-down")?;
    ui.expect_text(BASE_SOURCE, "1..=2")?;
    ui.expect_trace(mark, &[("ui.key_down", "shift-down")])?;
    ui.checkpoint("base-selection")
}

fn base_selection_start(value: Option<&str>) -> Option<usize> {
    value?.split_once("..=")?.0.parse().ok()
}

fn git_menu(ui: &mut Ui<'_>, item: &str) -> Outcome {
    ui.click("menu.view")?;
    let mark = ui.trace_mark()?;
    let control = format!("menu.view.{item}");
    let command = format!("git.{item}");
    ui.click(&control)?;
    ui.expect_trace(
        mark,
        &[("ui.activate", &control), ("command.executed", &command)],
    )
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

/// Reviews and stages the saved Rust change before committing it through Changes.
pub fn commit_everyday(ui: &mut Ui<'_>, message: &str) -> Outcome {
    open_git_changes(ui)?;
    let path = ":file:greeter/src/expectation.rs";
    let row = group_row(ui, "Unstaged", path)?;
    ui.double_click(&row)?;
    ui.expect_text_contains(BASE, "index · greeter/src/expectation.rs")?;
    ui.expect_present(BASE_SOURCE)?;
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.press("down")?;
    ui.expect_text_contains("doc.source", "pub struct ExpectedGreeting")?;
    ui.expect_text_contains(DIFF, "hunk")?;
    ui.checkpoint("workspace-diff-reviewed")?;
    for path in [path, ":file:app/src/main.rs", ":file:app/src/workflow.rs"] {
        let row = group_row(ui, "Unstaged", path)?;
        file_action(ui, &row, "stage-file")?;
        group_row(ui, "Staged", path)?;
        ui.expect_absent(&row)?;
    }
    write_message(ui, message)?;
    click_git_commit(ui)?;
    ui.expect_text_contains("status.message", "Created commit")?;
    ui.checkpoint("workspace-committed")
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

/// Adds tracked generated paths that exercise status and truncation in tree rows.
pub fn seed_row_icons_git(root: &Path) -> Outcome {
    seed_git(root)?;
    let config = ".retrowork/project.toml";
    io(
        fs::create_dir(root.join("generated")),
        "create generated source root",
    )?;
    io(
        fs::write(
            root.join(config),
            "version = 1\nname = \"git-project\"\nprovider = \"projects.files\"\n\n\
             [[roots]]\ngroup = \"sources\"\npath = \"src\"\n\n\
             [[roots]]\ngroup = \"generated\"\npath = \"generated\"\n",
        ),
        "configure generated source root",
    )?;
    for path in [LONG_GENERATED_FILE, REMOVED_GENERATED_FILE] {
        io(
            fs::write(root.join(path), "baseline\n"),
            "write tracked generated source",
        )?;
    }
    git_fixture(root, &["add", config, "generated"])?;
    git_fixture(
        root,
        &[
            "commit",
            "-m",
            "Track generated source fixture",
            "--",
            config,
            "generated",
        ],
    )?;
    io(
        fs::write(root.join(LONG_GENERATED_FILE), "changed\n"),
        "modify generated source",
    )?;
    io(
        fs::remove_file(root.join(REMOVED_GENERATED_FILE)),
        "delete generated source",
    )
}
