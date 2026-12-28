//! The program that RetroWork starts on another computer or in a container, where it does
//! the works of a window beside the files of the project.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

use std::{env, path::PathBuf, process::ExitCode};

fn main() -> ExitCode {
    let works = || retrowork_helper::works(&state());
    retrowork_host::session::main(env!("RETROWORK_SOURCES"), works)
}

/// The folder for what has to outlast this process.
fn state() -> PathBuf {
    let folder = env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    let folder = folder.filter(|folder| folder.is_absolute());
    let home = || env::home_dir().unwrap_or_else(env::temp_dir);
    (folder.unwrap_or_else(|| home().join(".local/state"))).join("retrowork-helper")
}
