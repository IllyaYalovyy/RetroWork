//! Native branch and remote workflows against a private bare repository.

use std::{fs, os::unix::fs::PermissionsExt as _, path::Path};

use super::git::git_fixture;
use super::reach_dock_tab;
use crate::driver::{FileChange, Outcome, Ui};

/// Switches branches and exchanges commits with a local bare remote.
pub const GIT_SYNC: &str = "git-branches-and-remotes";
/// Drops the shortcut that opens the branch picker.
pub const DROPPED_BRANCH_PICKER: &str = "dropped-git-branch-picker";

const ROOT: &str = "sync-project";
const NOTE: &str = "sync-project/note.txt";
const IGNORED: &str = "sync-project/ignored.txt";
const HEAD: &str = "sync-project/.git/HEAD";
const PAUSE: &str = "sync-project/.git/pause-push";
const HEADER: &str = "view.git.output.header";
const PICKER: &str = "view.git.switch-branch.input";
const REMOTE_MAIN: &str = "remote.git/refs/heads/main";
const LOCAL_MAIN: &str = "sync-project/.git/refs/heads/main";
const BASE: &str = "base source\n";
const TOPIC: &str = "topic source\n";
const INCOMING: &str = "incoming source\n";

/// Seeds independent local and incoming histories without touching a network remote.
pub fn seed_git_sync(directory: &Path) -> Outcome {
    let root = directory.join(ROOT);
    let remote = directory.join("remote.git");
    let peer = directory.join("peer");
    let git = |args: &[&str]| git_fixture(&root, args).map(drop);
    io(fs::create_dir_all(root.join(".retrowork")))?;
    io(fs::write(
        root.join(".retrowork/project.toml"),
        "version = 1\nname = \"sync-project\"\nprovider = \"projects.files\"\n\
         [[roots]]\ngroup = \"sources\"\npath = \"note.txt\"\n",
    ))?;
    io(fs::write(root.join("note.txt"), BASE))?;
    io(fs::write(root.join(".gitignore"), "ignored.txt\n"))?;
    git(&["init", "-b", "main"])?;
    configure(&root)?;
    git(&["add", "."])?;
    git(&["commit", "-m", "Base"])?;
    git(&["switch", "-c", "topic"])?;
    io(fs::write(root.join("note.txt"), TOPIC))?;
    git(&["commit", "-am", "Local topic"])?;
    git(&["branch", "diverged"])?;
    git(&["switch", "main"])?;
    git_fixture(directory, &["init", "--bare", "-b", "main", "remote.git"])?;
    git(&["remote", "add", "origin", path(&remote)?])?;
    git(&["config", "remote.origin.prune", "false"])?;
    git(&["push", "-u", "origin", "main"])?;
    git(&["branch", "--set-upstream-to=origin/main", "diverged"])?;
    git_fixture(directory, &["clone", path(&remote)?, path(&peer)?])?;
    configure(&peer)?;
    io(fs::write(peer.join("note.txt"), INCOMING))?;
    io(fs::write(
        peer.join("ignored.txt"),
        "incoming tracked file\n",
    ))?;
    git_fixture(&peer, &["add", "-f", "ignored.txt"])?;
    git_fixture(&peer, &["commit", "-am", "Incoming edit"])?;
    git_fixture(
        &peer,
        &["push", "origin", "main", "main:refs/heads/remote-only"],
    )?;
    let hook = root.join(".git/hooks/pre-push");
    io(fs::write(
        &hook,
        "#!/bin/sh\nif test -f .git/pause-push; then\n  echo 'Fixture push paused'\n  exec sleep 60\nfi\n",
    ))?;
    io(fs::set_permissions(hook, fs::Permissions::from_mode(0o700)))
}

fn configure(root: &Path) -> Outcome {
    for (key, value) in [
        ("user.name", "RetroWork Native"),
        ("user.email", "native@example.invalid"),
        ("commit.gpgsign", "false"),
        ("core.hooksPath", ".git/hooks"),
        ("push.default", "current"),
    ] {
        git_fixture(root, &["config", key, value])?;
    }
    Ok(())
}

fn io<T>(result: std::io::Result<T>) -> Outcome<T> {
    result.map_err(|error| error.to_string())
}

fn path(path: &Path) -> Outcome<&str> {
    path.to_str()
        .ok_or_else(|| "The fixture path must be UTF-8".into())
}

fn branch_status(ui: &mut Ui<'_>, text: &str) -> Outcome<String> {
    let snapshot = ui.wait_for(text, |frame| {
        frame
            .with_prefix("status.item.")
            .iter()
            .any(|node| node.label.contains(text))
    })?;
    Ok(snapshot
        .with_prefix("status.item.")
        .into_iter()
        .find(|node| node.label.contains(text))
        .ok_or("Missing branch indicator")?
        .id
        .clone())
}

fn menu(ui: &mut Ui<'_>, item: &str, from: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(from)?;
    let control = format!("menu.git.{item}");
    let row = ui.visible(&control)?.visible.expect("visible menu item");
    ui.scroll_at(row.center(), 0)?;
    ui.click(&control)?;
    let item = ("ui.activate", control.as_str());
    if from == "menu.git" {
        ui.expect_trace(mark, &[item])
    } else {
        ui.expect_trace(mark, &[("ui.activate", "status.menu.git"), item])
    }
}

fn output(ui: &mut Ui<'_>, text: &str) -> Outcome {
    ui.wait_for(text, |frame| {
        frame
            .with_prefix("view.git.output.line.")
            .iter()
            .any(|line| line.label.contains(text))
    })
    .map(drop)
}

fn select_branch(ui: &mut Ui<'_>, filter: &str) -> Outcome {
    ui.click(PICKER)?;
    ui.type_text(filter)?;
    ui.press("enter")
}

/// Opens the branch picker through its binding and checks where the key went.
pub fn open_branch_shortcut(ui: &mut Ui<'_>) -> Outcome {
    branch_status(ui, "Git: main")?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-alt-b")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-alt-b"),
            ("command.executed", "git.switch-branch"),
        ],
    )?;
    ui.visible(PICKER).map(drop)
}

pub(super) fn git_sync(ui: &mut Ui<'_>) -> Outcome {
    let indicator = branch_status(ui, "Git: main")?;
    ui.click(&indicator)?;
    ui.visible("menu.git.switch-branch")?;
    ui.checkpoint("branch-menu")?;
    ui.press("escape")?;
    ui.expect_absent("menu.git.switch-branch")?;
    ui.double_click("view.projects.tree.node.p1/file:note.txt")?;
    ui.expect_text_contains("doc.source", "base source")?;
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.type_text("draft ")?;
    open_branch_shortcut(ui)?;
    select_branch(ui, "topic")?;
    ui.expect_text_contains("view.git.switch-branch.input.caption", "Save open edits")?;
    ui.expect_file(HEAD, "ref: refs/heads/main\n")?;
    ui.checkpoint("unsaved-switch-refused")?;
    ui.click("dialog.git.switch-branch.close")?;
    ui.expect_absent("dialog.git.switch-branch.close")?;
    menu(ui, "pull", "menu.git")?;
    ui.expect_text_contains("status.message", "Save open edits")?;
    ui.click("doc.source")?;
    ui.press("ctrl-z")?;
    ui.expect_text_contains("doc.source", "base source")?;

    ui.change_file(NOTE, FileChange::Write("working change\n"))?;
    ui.expect_text_contains("doc.source", "working change")?;
    menu(ui, "switch-branch", "menu.git")?;
    select_branch(ui, "topic")?;
    ui.expect_text_contains(HEADER, "Git switch topic failed")?;
    output(ui, "would be overwritten")?;
    ui.expect_file(NOTE, "working change\n")?;

    menu(ui, "push", &indicator)?;
    ui.expect_text_contains(HEADER, "Git push failed")?;
    output(ui, "[rejected]")?;
    ui.checkpoint("rejected-push")?;

    menu(ui, "stash", "menu.git")?;
    ui.expect_text_contains(HEADER, "Git stash push completed")?;
    ui.expect_text_contains("doc.source", "base source")?;
    menu(ui, "pop", "menu.git")?;
    ui.expect_text_contains(HEADER, "Git stash pop completed")?;
    ui.expect_text_contains("doc.source", "working change")?;
    menu(ui, "pull", "menu.git")?;
    ui.expect_text_contains(HEADER, "Git pull failed")?;
    output(ui, "would be overwritten")?;
    ui.expect_file(NOTE, "working change\n")?;
    ui.change_file(NOTE, FileChange::Write(BASE))?;
    ui.expect_text_contains("doc.source", "base source")?;

    menu(ui, "fetch", &indicator)?;
    ui.expect_text_contains(HEADER, "Git fetch completed")?;
    let upstream = ui.read_file(REMOTE_MAIN)?;
    let local = ui.read_file(LOCAL_MAIN)?;
    let cached = "sync-project/.git/refs/remotes/origin/main";
    ui.expect_file(cached, &upstream)?;
    if upstream == local {
        return Err("Expected the cached upstream to be ahead of the local branch".into());
    }
    ui.change_file(REMOTE_MAIN, FileChange::Remove)?;
    menu(ui, "pull", &indicator)?;
    ui.expect_text_contains(HEADER, "Git pull failed")?;
    output(ui, "couldn't find remote ref refs/heads/main")?;
    ui.expect_file(cached, &upstream)?;
    ui.expect_file(LOCAL_MAIN, &local)?;
    ui.expect_file(NOTE, BASE)?;
    ui.checkpoint("missing-upstream")?;
    ui.change_file(REMOTE_MAIN, FileChange::Write(&upstream))?;
    ui.change_file(IGNORED, FileChange::Write("local ignored file\n"))?;
    menu(ui, "pull", &indicator)?;
    ui.expect_text_contains(HEADER, "Git pull failed")?;
    output(ui, "ignored.txt")?;
    ui.expect_file(IGNORED, "local ignored file\n")?;
    ui.expect_file(HEAD, "ref: refs/heads/main\n")?;
    ui.checkpoint("ignored-pull-refused")?;
    ui.change_file(IGNORED, FileChange::Remove)?;
    menu(ui, "pull", &indicator)?;
    ui.expect_text_contains(HEADER, "Git pull completed")?;
    ui.expect_text_contains("doc.source", "incoming source")?;
    ui.checkpoint("pulled-source")?;

    menu(ui, "switch-branch", &indicator)?;
    ui.click(PICKER)?;
    ui.type_text("remote-only")?;
    let row = "view.git.switch-branch.node.refs/remotes/origin/remote-only";
    if !ui.visible(row)?.label.contains("Remote") {
        return Err("The filtered branch must be shown as remote".into());
    }
    ui.expect_absent("view.git.switch-branch.node.refs/heads/topic")?;
    ui.checkpoint("filtered-remote")?;
    ui.click(row)?;
    ui.click("view.git.switch-branch.input.switch")?;
    branch_status(ui, "Git: remote-only")?;
    ui.expect_file(HEAD, "ref: refs/heads/remote-only\n")?;
    let config = ui.read_file("sync-project/.git/config")?;
    if !config.contains("merge = refs/heads/remote-only") {
        return Err("Remote branch has no tracking configuration".into());
    }
    menu(ui, "new-branch", &indicator)?;
    ui.click("view.git.new-branch.input")?;
    ui.type_text("dismissed-branch")?;
    let close = "dialog.git.new-branch.close";
    let mark = ui.trace_mark()?;
    ui.click(close)?;
    ui.expect_absent(close)?;
    ui.expect_trace(mark, &[("view.closed", "git.new-branch")])?;
    ui.expect_no_trace(mark, "git.task-started")?;
    ui.expect_file(HEAD, "ref: refs/heads/remote-only\n")?;
    if ui
        .read_file("sync-project/.git/refs/heads/dismissed-branch")
        .is_ok()
    {
        return Err("Closing New Branch created the draft branch".into());
    }
    ui.checkpoint("new-branch-dismissed")?;
    menu(ui, "new-branch", &indicator)?;
    ui.click("view.git.new-branch.input")?;
    ui.type_text("created")?;
    ui.click("view.git.new-branch.input.create")?;
    branch_status(ui, "Git: created")?;
    ui.expect_file(HEAD, "ref: refs/heads/created\n")?;

    ui.change_file(PAUSE, FileChange::Write(""))?;
    menu(ui, "push", "menu.git")?;
    output(ui, "Fixture push paused")?;
    menu(ui, "cancel", "menu.git")?;
    ui.expect_text_contains(HEADER, "Git push cancelled")?;
    ui.checkpoint("cancelled-push")?;
    ui.change_file(PAUSE, FileChange::Remove)?;
    menu(ui, "push", "menu.git")?;
    ui.expect_text_contains(HEADER, "Git push completed")?;
    output(ui, "[new branch]")?;
    let expected = ui.read_file("sync-project/.git/refs/heads/created")?;
    ui.expect_file("remote.git/refs/heads/created", &expected)?;
    reach_dock_tab(ui, "bottom", "dock.bottom.tab.output")?;
    reach_dock_tab(ui, "bottom", "dock.bottom.tab.git.output")?;
    reach_dock_tab(ui, "bottom", "dock.bottom.tab.output")?;
    menu(ui, "output", "menu.git")?;
    ui.expect_selected("dock.bottom.tab.git.output", true)?;

    menu(ui, "switch-branch", "menu.git")?;
    ui.click(PICKER)?;
    ui.type_text("diverged")?;
    ui.double_click("view.git.switch-branch.node.refs/heads/diverged")?;
    branch_status(ui, "Git: diverged")?;
    ui.expect_text_contains("doc.source", "topic source")?;
    menu(ui, "pull", "menu.git")?;
    ui.expect_text_contains(HEADER, "Git pull failed")?;
    output(ui, "fast-forward")?;
    ui.expect_file(NOTE, TOPIC)?;
    ui.checkpoint("diverged-pull")
}

/// Creates real conflict states with Git outside the IDE, then operates their recovery controls.
pub fn recover_git_sync(ui: &mut Ui<'_>, directory: &Path) -> Outcome {
    let root = directory.join(ROOT);
    for (operation, state, command) in [
        ("merge", "Merge", &["merge", "--no-edit", "origin/main"][..]),
        ("rebase", "Rebase", &["rebase", "origin/main"][..]),
    ] {
        for action in ["abort", "continue"] {
            let result = git_fixture(&root, command);
            if result.is_ok() || git_fixture(&root, &["ls-files", "-u"])?.is_empty() {
                return Err(format!("Expected a real {operation} conflict: {result:?}"));
            }
            let indicator = branch_status(ui, &format!("{state} in progress"))?;
            if operation == "merge" && action == "abort" {
                ui.checkpoint("merge-in-progress")?;
            }
            if action == "continue" {
                io(fs::write(root.join("note.txt"), "resolved source\n"))?;
                git_fixture(&root, &["add", "note.txt"])?;
            }
            if operation == "rebase" && action == "continue" {
                ui.checkpoint("rebase-in-progress")?;
            }
            menu(ui, action, &indicator)?;
            ui.expect_text_contains(HEADER, &format!("Git {operation} --{action} completed"))?;
            ui.expect_text(&indicator, "Git: diverged")?;
            if action == "abort" {
                ui.expect_file(NOTE, TOPIC)?;
            } else {
                ui.expect_text_contains("doc.source", "resolved source")?;
                ui.expect_file(NOTE, "resolved source\n")?;
            }
        }
        if operation == "merge" {
            // Set up a separate rebase of the original local commit.
            git_fixture(&root, &["reset", "--hard", "topic"])?;
        }
    }
    ui.checkpoint("rebase-continued")
}
