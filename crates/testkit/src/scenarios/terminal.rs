//! Exercises terminal controls and reads the receipts written by the shell.

use std::{fs, os::unix::fs::PermissionsExt, path::Path};

use super::*;

/// Scenario name shared by the headless and native drivers.
pub const EXTERNAL_TERMINAL: &str = "external-terminal";
/// Drops the click in the open directory context menu.
pub const DROPPED_TERMINAL: &str = "dropped-terminal-context-click";
/// Drops the terminal keyboard shortcut.
pub const DROPPED_TERMINAL_SHORTCUT: &str = "dropped-terminal-shortcut";

const PROJECT: &str = "terminal-project";
const DIRECTORY: &str = "space λ $;[]";
const CONTEXT: &str = "context.tree.projects.tree.open-in-terminal";
const FILE_CONTEXT: &str = "context.tree.projects.files.open-in-terminal";
const RECEIPT: &str = "terminal-receipts";

/// Creates a small project and a launcher that starts the requested shell.
/// Native runs use an OS pseudoterminal and retain its output.
pub fn seed_terminal(directory: &Path, native: bool) -> Outcome {
    use retrowork_projects::config::{Group, LogicalRoot, ProjectConfig};

    let seed = || -> std::io::Result<()> {
        let project = directory.join(PROJECT);
        fs::create_dir_all(project.join(DIRECTORY))?;
        fs::create_dir_all(directory.join("config"))?;
        fs::write(
            project.join(DIRECTORY).join("note.txt"),
            "terminal fixture\n",
        )?;
        if native {
            fs::create_dir_all(project.join("src"))?;
            fs::write(project.join("src/main.rs"), "fn main() {}\n")?;
            fs::write(
                project.join("Cargo.toml"),
                "[package]\nname = 'terminal-fixture'\nversion = '0.1.0'\nedition = '2024'\n\n[workspace]\n",
            )?;
        }
        let launcher = directory.join("launch-terminal");
        let shell = directory.join("terminal-shell");
        for (file, contents) in [(&launcher, LAUNCHER), (&shell, SHELL)] {
            fs::write(file, contents)?;
            fs::set_permissions(file, fs::Permissions::from_mode(0o700))?;
        }
        fs::write(directory.join("terminal-rc"), RC)?;
        fs::write(directory.join(RECEIPT), "")?;
        fs::write(
            directory.join("terminal-project-root"),
            project.as_os_str().as_encoded_bytes(),
        )?;
        if native {
            fs::write(directory.join("use-pty"), "")?;
        }
        fs::write(
            directory.join("config/settings.toml"),
            format!(
                "[terminal]\nexecutable = {}\narguments = [\"{{directory}}\"]\n",
                serde_json::json!(launcher)
            ),
        )?;
        Ok(())
    };
    seed().map_err(|error| format!("seed terminal fixture: {error}"))?;

    let mut config = ProjectConfig::new(
        PROJECT.into(),
        if native { "cargo" } else { "projects.files" }.into(),
        vec![LogicalRoot {
            group: Group::Sources,
            path: DIRECTORY.into(),
        }],
    );
    if native {
        config.run.push(toml::from_str(
            "name = 'Terminal test'\nunit = 'terminal-fixture'\ntarget = 'bin:terminal-fixture'\n[environment]\nACTIVE_RUN_SECRET = 'secret-from-run-config'",
        ).map_err(|error| format!("write run configuration fixture: {error}"))?);
    }
    config.create(&directory.join(PROJECT))
}

const LAUNCHER: &str = r#"#!/usr/bin/env python3
import os
from pathlib import Path
import pty
import sys

fixture = Path(__file__).parent
assert sys.argv[1] == os.getcwd()
if not (fixture / 'use-pty').exists():
    args = sys.argv[2:-2] + ['/bin/sh', '-c', 'pwd -P >> "$1"', 'sh', str(fixture / 'terminal-receipts')]
    os.execv(args[0], args)

# Reproduce a terminal server with a different PATH and rustup selection.
os.environ.update(PATH='/usr/bin:/bin', SHELL='/bin/sh',
                  RUSTUP_TOOLCHAIN='stale', RUSTUP_TOOLCHAIN_SOURCE='server')
output = 'terminal-screen.txt' if (fixture / 'hold-shell').exists() else os.devnull
with (fixture / output).open('ab', buffering=0) as screen:
    def record(fd):
        data = os.read(fd, 1024)
        screen.write(data)
        return data
    sys.exit(os.waitstatus_to_exitcode(pty.spawn(sys.argv[2:], record)))
"#;

const SHELL: &str = r#"#!/bin/sh
export ENV="${0%/*}/terminal-rc"
exec /bin/sh "$@" </dev/tty
"#;

const RC: &str = r#"
fixture="${ENV%/*}"
{
    printf 'cwd=%s\n' "$PWD"
    printf 'toolchain=%s\n' "$RUSTUP_TOOLCHAIN"
    printf 'toolchain-source=%s\n' "${RUSTUP_TOOLCHAIN_SOURCE-unset}"
    printf 'run-secret=%s\n' "${ACTIVE_RUN_SECRET-unset}"
    printf 'rustc=%s\n' "$(command -v rustc)"
    printf 'version=%s\n' "$(rustc --version)"
    if test -t 0; then echo 'terminal=pty'; fi
} > "$fixture/shell-$$.txt"
cat "$fixture/shell-$$.txt"
printf '%s\n' "$PWD" >> "$fixture/terminal-receipts"
if test -e "$fixture/hold-shell"; then
    for attempt in $(seq 1 200); do
        if test -e "$fixture/release-shell"; then
            echo 'shell responded after IDE exit'
            echo 'shell responded after IDE exit' >> "$fixture/shell-survived.txt"
            exit
        fi
        sleep 0.1
    done
fi
exit
"#;

/// Opens the directory context menu through pointer input.
pub fn open_terminal_context(ui: &mut Ui<'_>) -> Outcome {
    browse_files(ui, ".")?;
    let directory = file_node(DIRECTORY);
    reveal_project_item(ui, &directory)?;
    ui.right_click(&directory)?;
    ui.expect_text(FILE_CONTEXT, "Open in Terminal")
}

/// Requests a terminal and requires the directory from that invocation.
pub fn launch_from_terminal_context(ui: &mut Ui<'_>) -> Outcome {
    launch(ui, DIRECTORY, |ui| ui.click(FILE_CONTEXT))
}

fn launch(ui: &mut Ui<'_>, ending: &str, input: impl FnOnce(&mut Ui<'_>) -> Outcome) -> Outcome {
    let mark = ui.trace_mark()?;
    let before = ui.read_file(RECEIPT)?;
    let root = ui.read_file("terminal-project-root")?;
    let path = if ending == PROJECT {
        root
    } else {
        format!("{root}/{ending}")
    };
    input(ui)?;
    ui.expect_trace(mark, &[("terminal.started", ending)])?;
    ui.expect_file(RECEIPT, &format!("{before}{path}\n"))
}

/// Operates the Project menu, palette, key binding and both tree contexts.
pub fn external_terminal(ui: &mut Ui<'_>) -> Outcome {
    let root = project_node("project");
    ui.visible(&root)?;
    ui.click("menu.project")?;
    ui.visible("menu.project.open-in-terminal")?;
    ui.checkpoint("terminal-project-menu")?;
    launch(ui, PROJECT, |ui| ui.click("menu.project.open-in-terminal"))?;

    open_terminal_context(ui)?;
    ui.checkpoint("terminal-directory-context")?;
    launch_from_terminal_context(ui)?;

    ui.press("ctrl-shift-p")?;
    ui.type_text("Open in Terminal")?;
    let palette = "palette.item.projects.open-in-terminal";
    ui.visible(palette)?;
    ui.checkpoint("terminal-palette")?;
    launch(ui, DIRECTORY, |ui| ui.click(palette))?;

    launch(ui, DIRECTORY, |ui| ui.press("alt-shift-t"))?;
    ui.click(PROJECTS_TAB)?;
    ui.right_click(&root)?;
    ui.expect_text(CONTEXT, "Open in Terminal")?;
    ui.checkpoint("terminal-root-context")?;
    launch(ui, PROJECT, |ui| ui.click(CONTEXT))?;
    Ok(())
}

/// Launches a shell while its predecessor and the IDE are still running.
pub fn launch_terminal_shortcut(ui: &mut Ui<'_>) -> Outcome {
    launch(ui, PROJECT, |ui| ui.press("alt-shift-t"))
}
