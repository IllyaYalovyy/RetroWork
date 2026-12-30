//! Restarting the application: the session it restores, Recent Projects,
//! and a start without restoring.

use std::{fs, process::Command};

use super::*;
use crate::e2e::{App, io, save_state};

pub(super) const SCENARIO: NativeScenario = NativeScenario {
    name: "session-restore-across-restart",
    proves: "after File > Exit the next start reopens the plain Cargo workspace and the configured project, the source tabs in their order, the active tab, each cursor, the active project and its selected target, and a comment is still at its line; a deleted project and a deleted file are skipped and named in Output; File > Recent Projects reopens a closed project and removes a deleted one; --no-restore starts with an empty window and keeps the recent projects; a later start opens its file in the window that is open; no project configuration is written",
    crates: &[
        "retrowork-cargo",
        "retrowork-comments",
        "retrowork-comments-view",
        "retrowork-editor",
        "retrowork-projects",
    ],
    run: NativeRun::Restarts(restart_three_times),
    checkpoints: &[
        "before-exit",
        "restored",
        "restored-comment",
        "recent-projects",
        "empty-start",
        "recent-project-in-empty-start",
    ],
};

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

/// The text of the comment in the Comments pane.
const COMMENT: &str = "view.comments.list.row.0.said.0";

/// Writes a comment on the line of the cursor with the keyboard.
fn write_comment(ui: &mut Ui<'_>, text: &str) -> Outcome {
    ui.press("ctrl-alt-c")?;
    ui.expect_focused("view.comments.list.row.0.text")?;
    ui.type_text(text)?;
    ui.press("ctrl-enter")?;
    ui.expect_text(COMMENT, text)?;
    ui.expect_focused("doc.source")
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

/// Starts the application three times over one state directory, exiting
/// each instance by menu or shortcut, and checks what each start restores.
fn restart_three_times(run: &mut Restarts<'_>) -> Outcome {
    let (server, setup) = (run.server, run.setup);
    let directory = run.directory.clone();
    let evidence = &mut run.evidence;
    let state = directory.join("state");
    let fixtures = directory.join("fixtures");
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
    let cursors = instance(&mut app, &directory, "first", evidence, |ui| {
        open_project(ui, "workspace", "workspace")?;
        ui.double_click(&project_node("target:app:bin:app"))?;
        ui.expect_text_contains("doc.source", "fn main() {")?;
        ui.double_click(&project_node("target:greeter:lib:greeter"))?;
        ui.expect_text_contains("doc.source", "pub fn greeting")?;
        move_cursor(ui, 2, 5)?;
        let tabs = source_tabs(ui)?;
        let [main, greeter] = <[String; 2]>::try_from(tabs)
            .map_err(|tabs| format!("expected two source tabs, found {tabs:?}"))?;
        ui.click(&main)?;
        move_cursor(ui, 2, 9)?;
        write_comment(ui, "Greet the user by name")?;
        ui.click(FILES_TAB)?;
        ui.expect_selected(&file_node("app/src/main.rs"), true)?;
        open_project(ui, "finder-alpha", "alpha")?;
        let folder = "view.projects.tree.node.p2/file:src";
        let reader = "view.projects.tree.node.p2/file:src/reader.rs";
        reveal_project_item(ui, folder)?;
        ui.click(folder)?;
        reveal_project_item(ui, reader)?;
        ui.double_click(reader)?;
        ui.expect_text("doc.source", "alpha source")?;
        open_project(ui, "finder-beta", "beta")?;
        ui.click(&main)?;
        ui.click(&project_node("target:app:bin:app"))?;
        ui.expect_selected(&project_node("target:app:bin:app"), true)?;
        ui.checkpoint("before-exit")?;
        ui.click("menu.file")?;
        ui.click("menu.file.exit")?;
        Ok(vec![(main, 2, 9), (greeter, 2, 5)])
    })?;
    confirm_exit(&mut app, &MENU_EXIT)?;
    keep_state(&state, &directory, "first", evidence)?;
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
    instance(&mut app, &directory, "second", evidence, |ui| {
        ui.expect_trace(
            0,
            &[(
                "project.restored",
                "Restored 2 projects; 1 could not be reopened (see Output)",
            )],
        )?;
        // The tab of the deleted file goes when nothing was found there.
        ui.expect_absent(&format!("doc.tab.projects.source:{}", reader.display()))?;
        let tabs = source_tabs(ui)?;
        let expected: Vec<_> = cursors.iter().map(|(tab, ..)| tab.clone()).collect();
        if tabs != expected {
            return Err(format!("the source tabs are {tabs:?}, not {expected:?}"));
        }
        ui.expect_selected(&expected[0], true)?;
        ui.expect_selected(&project_node("target:app:bin:app"), true)?;
        reveal_project_item(ui, "view.projects.tree.node.p2/project")?;
        ui.expect_absent("view.projects.tree.node.p3/project")?;
        ui.click(BOTTOM_OUTPUT)?;
        ui.expect_output_contains(&format!(
            "Could not reopen project {} from the last session",
            beta.display()
        ))?;
        ui.expect_output_contains(&format!("`{}`: Cannot open ", reader.display()))?;
        expect_cursors(ui, &cursors)?;
        ui.checkpoint("restored")?;
        let pane = panes::dock_tab(ViewLocation::Right, "comments.list");
        ui.expect_selected(&pane, true)?;
        ui.expect_text(COMMENT, "Greet the user by name")?;
        ui.expect_text("doc.tints", "2 strong")?;
        ui.checkpoint("restored-comment")?;

        let alpha = "view.projects.tree.node.p2/project";
        reveal_project_item(ui, alpha)?;
        ui.click(alpha)?;
        ui.click("menu.file")?;
        ui.click("menu.file.close-project")?;
        ui.expect_absent("view.projects.tree.node.p2/project")?;
        reopen_recent(ui, "finder-alpha", "Opened alpha (")?;
        reveal_project_item(ui, "view.projects.tree.node.p3/project")?;
        reopen_recent(
            ui,
            "finder-beta",
            "no longer exists; it was removed from Recent Projects",
        )?;
        ui.click("menu.file")?;
        ui.click(RECENT_PROJECTS)?;
        let entries = ui.expect_count(&format!("{}.", RECENT_PROJECTS), 2)?;
        if (entries.with_prefix(RECENT_PROJECTS).iter())
            .any(|entry| entry.label.ends_with("/finder-beta"))
        {
            return Err("the deleted project is still a recent project".into());
        }
        ui.checkpoint("recent-projects")?;
        ui.press("escape")?;
        ui.expect_absent(RECENT_PROJECTS)?;
        ui.press("ctrl-q")
    })?;
    confirm_exit(&mut app, &KEY_EXIT)?;
    keep_state(&state, &directory, "second", evidence)?;

    let mut app = App::launch_with(
        server,
        setup,
        &state,
        &directory,
        "third",
        &["--no-restore"],
    )?;
    instance(&mut app, &directory, "third", evidence, |ui| {
        ui.click(PROJECTS_TAB)?;
        ui.expect_text(
            "view.projects.tree.empty",
            "Use File > Open Folder to start.",
        )?;
        ui.expect_count("doc.tab.", 0)?;
        ui.checkpoint("empty-start")?;
        reopen_recent(ui, "workspace", "Opened workspace (")?;
        ui.expect_present(&project_node("unit:app"))?;
        ui.checkpoint("recent-project-in-empty-start")?;
        // A later start with the same state opens its file in this window.
        let later = Command::new(&setup.demo)
            .arg("--state-dir")
            .arg(&state)
            .arg(fixtures.join("workspace/app/src/main.rs:2:5"))
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .output();
        let later = io(later, "cannot start the application again")?;
        if !later.status.success() {
            return Err(String::from_utf8_lossy(&later.stderr).into_owned());
        }
        ui.expect_text_contains("doc.position", "Ln 2, Col 5")?;
        ui.press("ctrl-q")
    })?;
    confirm_exit(&mut app, &KEY_EXIT)?;
    keep_state(&state, &directory, "third", evidence)?;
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
