//! Ends all that a debugger has started.
//!
//! A program that is debugged can leave the process group of the debug adapter, and what
//! it has started can outlive it. So a process of its own adopts whatever is left behind.

use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    os::unix::process::CommandExt as _,
    path::Path,
    process::{self, Command, ExitCode},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use rustix::process::{
    Pid, Signal, WaitOptions, WaitStatus, getpid, getppid, kill_process, set_child_subreaper,
    setsid, wait,
};
use signal_hook::{
    consts::{SIGCHLD, SIGTERM},
    flag,
};

use crate::errands::Errands;

/// Makes this program supervise. What follows are the process that wants it, the file for
/// how the adapter ended, and the adapter with its arguments.
const SUPERVISE: &str = "supervise-debugger";
/// Makes this program become the one that follows, in a session of its own. So nothing
/// that is debugged reads what somebody types in the terminal of RetroWork.
const ALONE: &str = "run-alone";

/// How often it looks whether something has ended.
const REST: Duration = Duration::from_millis(50);

/// The children of the only thread, also those that were adopted.
const CHILDREN: &str = "/proc/thread-self/children";

/// What starts a debug adapter for the process that calls this. The adapter follows it.
pub(crate) fn words(errands: &Errands, status: &Path) -> Vec<OsString> {
    let this = process::id().to_string();
    vec![
        (&errands.0).into(),
        SUPERVISE.into(),
        this.into(),
        status.into(),
    ]
}

/// Supervises a debug adapter, or becomes one, if this process was started for that.
pub(crate) fn main() -> Option<ExitCode> {
    let words: Vec<_> = env::args_os().skip(1).collect();
    let done = match &words[..] {
        [word, parent, status, adapter @ ..] if word == SUPERVISE => {
            supervise(parent, Path::new(status), adapter)
        }
        [word, program, args @ ..] if word == ALONE => Err(become_alone(program, args)),
        _ => return None,
    };
    Some(match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cannot run debug adapter: {error}");
            ExitCode::FAILURE
        }
    })
}

/// Comes back only when that is not possible.
fn become_alone(program: &OsStr, args: &[OsString]) -> io::Error {
    match setsid() {
        Ok(_) => Command::new(program).args(args).exec(),
        Err(error) => error.into(),
    }
}

fn supervise(parent: &OsStr, status: &Path, adapter: &[OsString]) -> io::Result<()> {
    let is_stopped = Arc::<AtomicBool>::default();
    flag::register(SIGTERM, Arc::clone(&is_stopped))?;
    // If the signal were ignored, nobody would hear how a child ended.
    flag::register(SIGCHLD, Arc::default())?;
    set_child_subreaper(Some(getpid()))?;
    // The numbers in this folder can be those of another namespace.
    if fs::read_link("/proc/self")? != Path::new(&process::id().to_string()) {
        return Err(io::Error::other("/proc does not show this process"));
    }
    fs::read_to_string(CHILDREN)?;

    let parent = parent.to_str().and_then(|parent| parent.parse().ok());
    let parent = parent.and_then(Pid::from_raw);
    let is_over = || is_stopped.load(Ordering::SeqCst) || getppid() != parent;
    if is_over() {
        return Ok(());
    }
    let adapter = Command::new("/proc/self/exe")
        .arg(ALONE)
        .args(adapter)
        .spawn()?;
    let ended = watch(adapter.id(), status, is_over);
    end_children();
    ended
}

/// Reaps what ends until the adapter does, or until it is of no use any more.
fn watch(adapter: u32, status: &Path, is_over: impl Fn() -> bool) -> io::Result<()> {
    // Only the adapter holds the streams of its protocol from now on.
    let nothing = File::options().read(true).write(true).open("/dev/null")?;
    rustix::stdio::dup2_stdin(&nothing)?;
    rustix::stdio::dup2_stdout(&nothing)?;
    while !is_over() {
        while let Ok(Some((process, how))) = wait(WaitOptions::NOHANG) {
            if process.as_raw_nonzero().get().unsigned_abs() == adapter {
                return fs::write(status, code(how).to_string());
            }
        }
        thread::sleep(REST);
    }
    Ok(())
}

/// The code of an exit, or the number of a signal below zero.
fn code(how: WaitStatus) -> i32 {
    let signal = || how.terminating_signal().map(|signal| -signal);
    how.exit_status().or_else(signal).unwrap_or_default()
}

/// Kills the children, and what is adopted when they end, until there is nothing left.
fn end_children() {
    loop {
        let children = fs::read_to_string(CHILDREN).unwrap_or_default();
        for child in children.split_whitespace() {
            // Nobody else reaps them, so the number still stands for the same process.
            if let Some(child) = child.parse().ok().and_then(Pid::from_raw) {
                let _ = kill_process(child, Signal::KILL);
            }
        }
        loop {
            match wait(WaitOptions::NOHANG) {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => return,
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
}
