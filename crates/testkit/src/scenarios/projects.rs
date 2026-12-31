//! Steps in the Projects and Files trees, Build in Output, Recent Projects and
//! the recovery of unsaved drafts.

use super::*;
use crate::e2e::io;

/// Element id of the Projects tab in the left dock.
pub const PROJECTS_TAB: &str = "dock.left.tab.projects.tree";

/// Element id of the Files tab in the left dock.
pub const FILES_TAB: &str = "dock.left.tab.projects.files";

/// Element id of a path in the first project's Files tree.
pub fn file_node(path: &str) -> String {
    format!("view.projects.files.node.p1/files/file:{path}")
}

/// Opens Files and discloses the path's directory ancestors as needed.
pub(super) fn browse_files(ui: &mut Ui<'_>, directory: &str) -> Outcome {
    ui.click(FILES_TAB)?;
    // Files opens the folders of the active source by itself. A click on one
    // of them before that would close it.
    ui.wait_for("Files to show the active source", |snapshot| {
        let selected = |prefix| {
            snapshot
                .with_prefix(prefix)
                .iter()
                .any(|node| node.selected)
        };
        !selected("doc.tab.projects.source:") || selected("view.projects.files.node.")
    })?;
    let ancestors: Vec<_> = Path::new(directory)
        .ancestors()
        .filter(|path| !path.as_os_str().is_empty() && *path != Path::new("."))
        .collect();
    for path in std::iter::once(Path::new(".")).chain(ancestors.into_iter().rev()) {
        let row = file_node(&path.to_string_lossy());
        reveal_project_item(ui, &row)?;
        let snapshot = ui.wait_for("the directory disclosure", |snapshot| {
            snapshot.text(&row).is_some()
        })?;
        if snapshot.text(&row) == Some("collapsed") {
            ui.click(&row)?;
            ui.expect_text(&row, "expanded")?;
        }
    }
    Ok(())
}

/// Element id of the line that shows the state of the current task.
pub const TASK_HEADER: &str = "view.projects.output.header";

/// Element id of the Problems tab in the bottom dock.
pub const PROBLEMS_TAB: &str = "dock.bottom.tab.projects.problems";

/// How long a step that waits for Cargo may take. Fixtures build from
/// scratch in every scenario.
pub(super) const CARGO_PATIENCE: Duration = Duration::from_secs(600);

/// Element id of `node` in the first project of the Projects tree.
pub fn project_node(node: &str) -> String {
    format!("view.projects.tree.node.p1/{node}")
}

/// Scrolls the tree in the left dock until its row `id` can receive pointer
/// input.
pub fn reveal_project_item(ui: &mut Ui<'_>, id: &str) -> Outcome {
    ui.scroll_to("dock.left", id)
}

/// Chooses `fixtures/<name>` in the system picker and waits for the project tree.
pub(super) fn type_project(ui: &mut Ui<'_>, name: &str, first_unit: &str) -> Outcome {
    ui.choose_folder(Some(&format!("fixtures/{name}")))?;
    let unit = project_node(&format!("unit:{first_unit}"));
    let snapshot = ui.allowing(CARGO_PATIENCE, |ui| {
        ui.wait_for(&format!("`{unit}` or an open failure"), |snapshot| {
            snapshot.find(&unit).is_some()
                || snapshot
                    .text("view.projects.tree.empty")
                    .is_some_and(|hint| hint.starts_with("Cannot open"))
        })
    })?;
    match snapshot.find(&unit) {
        Some(_) => Ok(()),
        None => Err(snapshot
            .text("view.projects.tree.empty")
            .unwrap_or_default()
            .to_owned()),
    }
}

/// Waits until some visible Build in Output line contains `part`.
pub(super) fn expect_build_line(ui: &mut Ui<'_>, part: &str) -> Outcome {
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.wait_for(
            &format!("a Build in Output line containing {part:?}"),
            |snapshot| {
                snapshot
                    .with_prefix(OUTPUT_LINE)
                    .iter()
                    .any(|line| line.label.contains(part))
            },
        )
        .map(drop)
    })
}

/// Prefix of the lines of Build in Output.
const OUTPUT_LINE: &str = "view.projects.output.line.";

/// Most wheel turns for a traversal of Build in Output.
const MAX_OUTPUT_SCROLLS: usize = 400;

/// With the task stopped, so that Build in Output no longer follows new lines,
/// scrolls it back to its first line and then down until a line containing
/// each of `parts` has been seen. A running program's early lines can scroll
/// out of view before a busy host draws the next frame, so they are read
/// once it has stopped.
pub(super) fn expect_stopped_output(ui: &mut Ui<'_>, parts: &[&str]) -> Outcome {
    let shown = |snapshot: &UiSnapshot| -> Vec<(usize, String)> {
        (snapshot.with_prefix(OUTPUT_LINE).into_iter())
            .filter(|line| line.visible.is_some())
            .filter_map(|line| {
                let index = line.id[OUTPUT_LINE.len()..].parse().ok()?;
                Some((index, line.label.clone()))
            })
            .collect()
    };
    let area = ui.visible("dock.bottom")?;
    let area = area.visible.expect("visible returned it").center();
    let mut snapshot = ui.wait_for("Build in Output lines", |snapshot| {
        !shown(snapshot).is_empty()
    })?;
    for _ in 0..MAX_OUTPUT_SCROLLS {
        let first = shown(&snapshot)
            .iter()
            .map(|(index, _)| *index)
            .min()
            .expect("visible output");
        if first == 0 {
            break;
        }
        ui.scroll_at(area, -10)?;
        snapshot = ui.wait_for_up_to(
            Duration::from_secs(5),
            "Build in Output to scroll up",
            |snapshot| shown(snapshot).iter().any(|(index, _)| *index < first),
        )?;
    }
    if !shown(&snapshot).iter().any(|(index, _)| *index == 0) {
        return Err("Build in Output did not scroll back to its first line".into());
    }

    let mut missing = parts.to_vec();
    for _ in 0..MAX_OUTPUT_SCROLLS {
        let lines = shown(&snapshot);
        missing.retain(|part| !lines.iter().any(|(_, label)| label.contains(part)));
        if missing.is_empty() {
            return Ok(());
        }
        let bottom = lines
            .iter()
            .map(|(index, _)| *index)
            .max()
            .expect("visible output");
        ui.scroll_at(area, 1)?;
        snapshot = ui.wait_for_up_to(
            Duration::from_secs(5),
            &format!("more Build in Output while looking for {missing:?}"),
            |snapshot| shown(snapshot).iter().any(|(index, _)| *index > bottom),
        )?;
    }
    Err(format!(
        "Build in Output has no line containing {missing:?}"
    ))
}

pub(super) fn expect_task(ui: &mut Ui<'_>, part: &str) -> Outcome {
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_text_contains(TASK_HEADER, part)
    })
}

/// Element id of the File > Recent Projects item; the entries of its submenu
/// add `.<n>`.
pub const RECENT_PROJECTS: &str = "menu.file.recent-projects";

/// Opens `fixtures/<directory>` with Ctrl+O and the system picker and waits
/// until the status says the project named `name` opened.
pub fn open_project(ui: &mut Ui<'_>, directory: &str, name: &str) -> Outcome {
    ui.click(PROJECTS_TAB)?;
    ui.press("ctrl-o")?;
    ui.choose_folder(Some(&format!("fixtures/{directory}")))?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_text_contains("status.message", &format!("Opened {name} ("))
    })
}

/// Chooses the File > Recent Projects entry of `fixtures/<directory>` by
/// pointer, checks that the click reached the command, and waits until the
/// status contains `status`.
pub fn reopen_recent(ui: &mut Ui<'_>, directory: &str, status: &str) -> Outcome {
    ui.click("menu.file")?;
    ui.click(RECENT_PROJECTS)?;
    let suffix = format!("/fixtures/{directory}");
    let entries = format!("{RECENT_PROJECTS}.");
    let snapshot = ui.wait_for(
        &format!("a Recent Projects entry for {directory}"),
        |snapshot| {
            (snapshot.with_prefix(&entries).iter()).any(|entry| entry.label.ends_with(&suffix))
        },
    )?;
    let entry = (snapshot.with_prefix(&entries).into_iter())
        .find(|entry| entry.label.ends_with(&suffix))
        .map(|entry| entry.id.clone())
        .expect("the condition found it");
    let mark = ui.trace_mark()?;
    ui.click(&entry)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", RECENT_PROJECTS),
            ("command.executed", "projects.open-recent"),
        ],
    )?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_text_contains("status.message", status)
    })
}

/// The ids of the source document tabs from left to right.
pub fn source_tabs(ui: &mut Ui<'_>) -> Outcome<Vec<String>> {
    const PREFIX: &str = "doc.tab.projects.source:";
    let snapshot = ui.wait_for("a drawn window", |_| true)?;
    let mut tabs: Vec<_> = (snapshot.with_prefix(PREFIX).into_iter())
        .filter(|tab| !tab.id.ends_with(".close"))
        .collect();
    tabs.sort_by(|a, b| a.bounds.x.total_cmp(&b.bounds.x));
    Ok(tabs.into_iter().map(|tab| tab.id.clone()).collect())
}

/// Replaces the text of the active source document by typing `text`.
pub fn replace_source_text(ui: &mut Ui<'_>, text: &str) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text(text)?;
    ui.expect_text("doc.source", text)?;
    ui.expect_text("doc.save-state", "Modified")
}

/// Element id of the recovery dialog's Restore button.
pub const RECOVERY_RESTORE: &str = "dialog.recovery.restore";

/// Element id of the recovery dialog's Discard button.
pub const RECOVERY_DISCARD: &str = "dialog.recovery.discard";

/// Answers the recovery dialog after checking that it lists only `resource`.
/// A `dialog.` id is clicked; anything else is pressed as a key chord. The
/// trace must show that input reaching the dialog and the platform's answer.
fn answer_recovery(ui: &mut Ui<'_>, resource: &str, control: &str, restore: bool) -> Outcome {
    ui.expect_count("dialog.recovery.document.", 1)?;
    ui.expect_text("dialog.recovery.document.0", resource)?;
    ui.checkpoint("recovery-offered")?;
    let mark = ui.trace_mark()?;
    let input = if control.starts_with("dialog.") {
        ui.click(control)?;
        ("ui.mouse_down", "")
    } else {
        ui.press(control)?;
        ("ui.key_down", control)
    };
    ui.expect_absent(RECOVERY_RESTORE)?;
    let (closed, answered) = if restore {
        ("recovery.restore", "recovery.restored")
    } else {
        ("recovery.discard", "recovery.discarded")
    };
    ui.expect_trace(
        mark,
        &[input, ("dialog.closed", closed), (answered, "1 document")],
    )
}

/// Restores the changes an interrupted session left for the source file
/// `resource` through `control`, then checks that the file's own tab shows
/// `text` with the save state `state`.
pub fn restore_recovered_source(
    ui: &mut Ui<'_>,
    resource: &str,
    control: &str,
    text: &str,
    state: &str,
) -> Outcome {
    answer_recovery(ui, resource, control, true)?;
    ui.expect_selected(&format!("doc.tab.projects.source:{resource}"), true)?;
    if text.contains('\n') {
        ui.click("doc.source")?;
        expect_document(ui, text)?;
    } else {
        ui.expect_text("doc.source", text)?;
    }
    ui.expect_text("doc.save-state", state)?;
    ui.checkpoint("recovery-restored")
}

/// Discards the changes an interrupted session left for `resource` with the
/// dialog's Discard button.
pub fn discard_recovered_source(ui: &mut Ui<'_>, resource: &str) -> Outcome {
    answer_recovery(ui, resource, RECOVERY_DISCARD, false)?;
    ui.expect_text("status.message", "Discarded unsaved changes to 1 document")?;
    ui.checkpoint("recovery-discarded")
}

/// Requests the real Open Folder picker and waits for the shortcut to arrive.
pub fn request_open_folder(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-o")?;
    ui.expect_trace(mark, &[("dialog.opened", "folder")])
}

/// Element id of the Build Configuration selector on the toolbar.
pub const BUILD_SELECTOR: &str = "toolbar.projects.build-configuration";

/// Element id of the Run Configuration selector on the toolbar.
pub const RUN_SELECTOR: &str = "toolbar.projects.run-configuration";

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
