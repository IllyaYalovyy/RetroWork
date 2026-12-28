//! What a program does when another process of it has started it for that.
//!
//! Some things need a process of their own, such as asking a question for `ssh`. The
//! program that is there already does them, so nothing else has to be installed.

use std::{
    path::PathBuf,
    process::{self, ExitCode},
};

use crate::ask;
#[cfg(target_os = "linux")]
use crate::supervisor;

/// The program that does them: its [`main`] is called first of all. It is
/// [shared](crate::work::Works::share) with the works that need it.
#[derive(Clone, Debug)]
pub struct Errands(pub PathBuf);

impl Errands {
    /// The program that runs now, also when its file was replaced in the meantime.
    pub fn of_this_program() -> Self {
        Self(format!("/proc/{}/exe", process::id()).into())
    }
}

/// Does an errand if this process was started for one.
pub fn main() -> Option<ExitCode> {
    let done = ask::main();
    #[cfg(target_os = "linux")]
    let done = done.or_else(supervisor::main);
    done
}
