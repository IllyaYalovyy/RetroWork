//! A window whose projects are on another computer.

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

use super::*;
use crate::e2e::{Setup, copy_dir, io};

pub(super) const SCENARIO: NativeScenario = NativeScenario {
    name: "projects-on-another-computer",
    proves: "a window started with --on brings its helper to another computer; a folder is chosen there from a list and opens as a project; a source is edited and saved there, a terminal runs there and a file is deleted for good, as there is no trash; without a connection the window says so and the user goes on, and what they saved meanwhile is written when the computer is back",
    crates: &[
        "retrowork-editor",
        "retrowork-helper",
        "retrowork-projects",
        "retrowork-remote",
        "retrowork-terminal",
        "retrowork-terminal-view",
    ],
    run: NativeRun::OtherComputer(work_there),
    checkpoints: &[
        "folder-there",
        "edited-there",
        "deleted-there",
        "no-connection",
        "back-again",
    ],
};

/// What the user calls the other computer.
const NAME: &str = "builder";
/// The item in the status bar that names it.
const COMPUTER: &str = "status.computer";
const PATH: &str = "view.workbench.paths.query";
/// A source on the other computer, from the folder of the scenario.
const MAIN: &str = "computer/home/workspace/app/src/main.rs";

/// Leads to another computer, which is this one with another home folder. It cannot
/// while there is a file `away`.
const SSH: &str = r#"#!/bin/sh
computer=$(cd "${0%/*}/.." && pwd)
if [ -e "$computer/away" ]; then
    echo "ssh: connect to host builder port 22: No route to host" >&2
    exit 255
fi
echo $$ > "$computer/connected"
cd "$computer/home" || exit
for command; do :; done
exec env RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" \
    HOME="$computer/home" TMPDIR="$COMPUTER_TMPDIR" SHELL=/bin/sh sh -c "$command"
"#;

/// The tool for the trash on that computer, where a disk has none.
const TRASH: &str = r#"#!/bin/sh
echo "gio: $3: Trashing on system internal mounts is not supported" >&2
exit 1
"#;

/// Creates another computer in `directory`, with the fixture `workspace` in its home
/// folder. Returns the application that finds a helper for it beside itself, and what
/// has to be added to the command that starts it.
pub fn seed_computer(
    directory: &Path,
    setup: &Setup,
) -> Outcome<(PathBuf, impl FnOnce(&mut Command))> {
    let computer = directory.join("computer");
    let app = computer.join("app");
    for folder in ["app/helpers", "bin"] {
        io(
            fs::create_dir_all(computer.join(folder)),
            "create a computer",
        )?;
    }
    copy_dir(
        &setup.fixtures.join("workspace"),
        &computer.join("home/workspace"),
    )?;
    for (tool, script) in [("ssh", SSH), ("gio", TRASH)] {
        let tool = computer.join("bin").join(tool);
        io(fs::write(&tool, script), "write a tool of the computer")?;
        io(
            fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)),
            "make a tool of the computer executable",
        )?;
    }
    let program = app.join("retrowork");
    io(
        fs::hard_link(&setup.demo, &program),
        "take the application there",
    )?;
    let helper = format!("helpers/retrowork-helper-{}", std::env::consts::ARCH);
    let sample = "retrowork-plugin-sample";
    for (built, link) in [("retrowork-helper", &*helper), (sample, sample)] {
        io(
            symlink(setup.demo.with_file_name(built), app.join(link)),
            "take the other programs there",
        )?;
    }
    // The path of a socket is not longer than about a hundred bytes.
    let temporary = setup.sockets.join("there");
    io(fs::create_dir(&temporary), "create a folder for sockets")?;
    let mut path = vec![computer.join("bin")];
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let path = std::env::join_paths(path).map_err(|error| error.to_string())?;
    let configure = move |command: &mut Command| {
        command.args(["--on", NAME]);
        command.env("PATH", path).env("COMPUTER_TMPDIR", temporary);
    };
    Ok((program, configure))
}

/// Ends the helper on the computer in `directory`. When its window is killed, it waits
/// for another one for days.
pub fn end_computer(directory: &Path) {
    let home = directory.join("computer/home");
    for process in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let program = fs::read_link(process.path().join("exe"));
        if program.is_ok_and(|program| program.starts_with(&home)) {
            let _ = Command::new("kill").arg(process.file_name()).status();
        }
    }
}

fn work_there(ui: &mut Ui<'_>) -> Outcome {
    ui.allowing(CARGO_PATIENCE, |ui| ui.expect_text(COMPUTER, NAME))?;
    ui.press("ctrl-o")?;
    ui.expect_focused(PATH)?;
    ui.type_text("work")?;
    expect_path(ui, "workspace", "")?;
    ui.press("enter")?;
    expect_path(ui, "workspace", "this folder")?;
    ui.checkpoint("folder-there")?;
    ui.press("enter")?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_text_contains("status.message", "Opened workspace (")
    })?;

    ui.click(PROJECTS_TAB)?;
    ui.double_click(&project_node("target:app:bin:app"))?;
    ui.expect_text_contains("doc.source", "fn main() {")?;
    save_line(ui, "// Written from elsewhere.")?;
    ui.expect_file_with(MAIN, "with a new line", |text| {
        text.starts_with("// Written from elsewhere.\n")
    })?;
    ui.click("dock.bottom.tab.terminal")?;
    ui.expect_focused("view.terminal.screen")?;
    ui.type_text("pwd > ~/told")?;
    ui.press("enter")?;
    ui.expect_file_with("computer/home/told", "with the project there", |text| {
        text.ends_with("/computer/home/workspace\n")
    })?;
    ui.checkpoint("edited-there")?;

    browse_files(ui, "app")?;
    ui.click(&file_node("app/build.rs"))?;
    ui.press("delete")?;
    ui.expect_text_contains("dialog.delete-file.message", "to the trash")?;
    ui.press("enter")?;
    let question = "dialog.delete-for-good.message";
    ui.expect_text_contains(question, "This deletes the file for good.")?;
    ui.checkpoint("deleted-there")?;
    // Enter does nothing that cannot be undone.
    ui.press("enter")?;
    ui.expect_absent(question)?;
    ui.visible(&file_node("app/build.rs"))?;
    ui.press("delete")?;
    ui.expect_present("dialog.delete-file.message")?;
    ui.press("enter")?;
    ui.expect_present(question)?;
    ui.click("dialog.delete-for-good.confirm")?;
    ui.expect_absent(&file_node("app/build.rs"))?;
    if ui.read_file("computer/home/workspace/app/build.rs").is_ok() {
        return Err("the file is still there".into());
    }

    ui.change_file("computer/away", FileChange::Write(""))?;
    let connected = ui.read_file("computer/connected")?;
    let killed = Command::new("kill").arg(connected.trim()).status();
    if !io(killed, "break the connection")?.success() {
        return Err("the connection was not there".into());
    }
    ui.expect_text(COMPUTER, "builder no connection")?;
    save_line(ui, "// Written without a connection.")?;
    ui.checkpoint("no-connection")?;
    if ui.read_file(MAIN)?.contains("without a connection") {
        return Err("a file was written without a connection".into());
    }

    ui.change_file("computer/away", FileChange::Remove)?;
    ui.click(COMPUTER)?;
    ui.click("menu.remote.try")?;
    ui.expect_text(COMPUTER, NAME)?;
    ui.expect_file_with(MAIN, "with both lines", |text| {
        text.starts_with("// Written without a connection.\n// Written from elsewhere.\n")
    })?;
    ui.checkpoint("back-again")
}

/// Waits until the list of files and folders starts with `name` and what `note` says of it.
fn expect_path(ui: &mut Ui<'_>, name: &str, note: &str) -> Outcome {
    ui.wait_for(
        &format!("the path {name:?} with the note {note:?}"),
        |snapshot| {
            (snapshot.find("view.workbench.paths.row.0"))
                .is_some_and(|row| row.label == name && row.value.as_deref() == Some(note))
        },
    )
    .map(drop)
}

/// Writes a line at the start of the source and saves it.
fn save_line(ui: &mut Ui<'_>, line: &str) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.type_text(line)?;
    ui.press("enter")?;
    ui.press("ctrl-s")
}
