//! A program on a terminal device of its own. It runs beside the files of the project; the
//! screen that it writes to is in the window.

use std::{
    collections::{BTreeMap, VecDeque},
    env,
    ffi::OsString,
    io::{self, ErrorKind, PipeReader, Read as _, Write as _},
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

use alacritty_terminal::{
    event::WindowSize,
    tty::{self, Pty},
};
use crossbeam_channel::{Receiver, RecvTimeoutError, after, never, select};
use retrowork_host::{
    RawPath,
    files::Files,
    place::{Place, Program},
    task::TaskOutcome,
    work::{Link, Lost, Never, Work},
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
    process::{Pid, Signal, WaitId, WaitIdOptions, kill_process, kill_process_group, waitid},
    termios::{Winsize, tcgetpgrp, tcsetwinsize},
};
use serde::{Deserialize, Serialize};

/// The most that is read at once. A device holds no more than this for its reader.
const BLOCK: usize = 64 * 1024;
/// How long a program may go on after its terminal was closed.
const GRACE: Duration = Duration::from_secs(2);
/// How often is looked who is at work in the terminal, while something is written there.
const LOOK: Duration = Duration::from_millis(250);
/// When to try again after the device took no more input, or has nobody who writes to it.
const RETRY: Duration = Duration::from_millis(10);
/// The most bytes in the name of a program.
const MAX_NAME: u64 = 4096;

/// Runs a program in a new terminal until it ends. When the window lets go of it, it ends
/// as the program of a closed terminal does.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct RunInTerminal {
    pub(crate) program: String,
    pub(crate) args: Vec<String>,
    pub(crate) folder: RawPath,
    /// Variables on top of those of the user.
    pub(crate) environment: BTreeMap<String, String>,
    pub(crate) size: Size,
}

/// The size of a screen in cells, and that of a cell in points.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Size {
    pub(crate) lines: u16,
    pub(crate) columns: u16,
    pub(crate) cell_width: u16,
    pub(crate) cell_height: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Order {
    /// What the user types, or what the terminal answers to the program.
    Input(#[serde(with = "serde_bytes")] Vec<u8>),
    Resize(Size),
    /// Asks who is at work there now. The answer comes also when nothing has changed.
    Look,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Said {
    /// The program runs. This comes first.
    Started,
    /// What the program writes.
    Output(#[serde(with = "serde_bytes")] Vec<u8>),
    /// Who is at work, when that is another one than before or was asked for.
    AtWork { now: AtWork, is_asked: bool },
}

/// Who gets what the user types, and where.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AtWork {
    /// The name of the program.
    pub(crate) name: Option<String>,
    /// Whether it is the one that the terminal began with.
    pub(crate) is_first: bool,
    /// The folder that the first one is in.
    pub(crate) folder: Option<RawPath>,
}

impl Work for RunInTerminal {
    const NAME: &'static str = "run in a terminal";
    type Request = Order;
    type Event = Said;
    /// How the program ended, or why it could not start.
    type Answer = Result<TaskOutcome, String>;

    fn run(self, place: &Place, link: &Link<Order, Said>) -> Self::Answer {
        let starting = place.start_program()?;
        let device = Device::start(self).map_err(|error| error.to_string())?;
        let process: Arc<dyn Program> = Arc::clone(&device.process) as _;
        starting.has_started(&process);
        link.tell(Said::Started);
        let orders = Orders {
            device: &device,
            files: place.files(),
            link,
            waiting: VecDeque::new(),
        };
        let (over, ended) = crossbeam_channel::bounded::<Never>(0);
        thread::scope(|scope| {
            // Dropped before the threads are waited for, also when this one crashes.
            let _over = over;
            let (end, told) = io::pipe().map_err(|error| error.to_string())?;
            let start = |name: &str| thread::Builder::new().name(name.into());
            let wait = {
                let id = device.id;
                move || {
                    let _told = told;
                    wait_for(id)
                }
            };
            let waiting = (start("terminal-end").spawn_scoped(scope, wait))
                .map_err(|error| error.to_string())?;
            (start("terminal-orders").spawn_scoped(scope, move || orders.follow(&ended)))
                .map_err(|error| error.to_string())?;
            device.tell_output(&end, place.files(), link)?;
            waiting.join().map_err(|_| "nobody waited for it".into())
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// A program and the device that it runs on.
struct Device {
    /// Waits for the program when it is dropped.
    pty: Pty,
    id: Pid,
    process: Arc<Process>,
}

/// The process that was started, as long as its id is its own.
struct Process(Mutex<Option<Pid>>);

impl Process {
    fn signal(&self, signal: impl FnOnce(Pid) -> rustix::io::Result<()>) {
        let id = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(id) = *id {
            // Fails only when there is nobody left to hear it.
            let _ = signal(id);
        }
    }
}

impl Program for Process {
    fn kill(&self) {
        self.signal(|id| kill_process_group(id, Signal::KILL));
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // Its program ends now, if it has not done so before, and then others get its id.
        self.process.kill();
        let mut id = (self.process.0.lock()).unwrap_or_else(PoisonError::into_inner);
        id.take();
    }
}

impl Device {
    fn start(mut run: RunInTerminal) -> io::Result<Self> {
        let characters = characters(|name| match run.environment.get(name) {
            Some(value) => Some(value.into()),
            None => env::var_os(name),
        });
        run.environment.extend(characters);
        let options = tty::Options {
            shell: Some(tty::Shell::new(run.program, run.args)),
            working_directory: Some(run.folder.into()),
            drain_on_exit: true,
            env: run.environment.into_iter().collect(),
        };
        let size = WindowSize {
            num_lines: run.size.lines,
            num_cols: run.size.columns,
            cell_width: run.size.cell_width,
            cell_height: run.size.cell_height,
        };
        let pty = tty::new(&options, size, 0)?;
        let id = i32::try_from(pty.child().id()).ok().and_then(Pid::from_raw);
        let id = id.ok_or_else(|| io::Error::other("unusable process id"))?;
        let process = Arc::new(Process(Mutex::new(Some(id))));
        Ok(Self { pty, id, process })
    }

    /// Tells what is written to the terminal and who is at work there, until `end` says
    /// that the first program has ended.
    fn tell_output(
        &self,
        end: &PipeReader,
        files: &Files,
        link: &Link<Order, Said>,
    ) -> Result<(), String> {
        let mut block = vec![0; BLOCK];
        let mut known = AtWork::default();
        let mut look = Some(Instant::now());
        // Whether somebody has the device open.
        let mut is_open = true;
        loop {
            let pause = [
                look.map(|look| look.saturating_duration_since(Instant::now())),
                (!is_open).then_some(RETRY),
            ];
            let pause = pause.into_iter().flatten().min().map(|pause| Timespec {
                tv_sec: pause.as_secs() as i64,
                tv_nsec: pause.subsec_nanos().into(),
            });
            let output = if is_open {
                PollFlags::IN
            } else {
                PollFlags::empty()
            };
            let mut ready = [
                PollFd::new(end, PollFlags::IN),
                PollFd::new(self.pty.file(), output),
            ];
            let ready = if is_open {
                &mut ready[..]
            } else {
                &mut ready[..1]
            };
            match poll(ready, pause.as_ref()) {
                Ok(_) | Err(Errno::INTR) => {}
                Err(error) => return Err(format!("cannot wait for the terminal: {error}")),
            }
            let has_ended = !ready[0].revents().is_empty();
            let mut count = self.read(&mut block);
            is_open = count.is_some();
            if has_ended {
                // All that it wrote is here, and others may go on writing for ever.
                while let Some(read) = count.filter(|read| *read > 0) {
                    link.tell(Said::Output(block[..read].to_vec()));
                    count = (read == BLOCK).then(|| self.read(&mut block)).flatten();
                }
                return Ok(());
            }
            if let Some(read) = count.filter(|read| *read > 0) {
                link.tell(Said::Output(block[..read].to_vec()));
                look = look.or_else(|| Some(Instant::now() + LOOK));
            }
            if look.is_some_and(|look| look <= Instant::now()) {
                look = None;
                let now = self.at_work(files);
                if now != known {
                    known.clone_from(&now);
                    let is_asked = false;
                    link.tell(Said::AtWork { now, is_asked });
                }
            }
        }
    }

    /// Reads what waits there, up to one block. `None` when nobody has the device open.
    fn read(&self, block: &mut [u8]) -> Option<usize> {
        let mut count = 0;
        while count < block.len() {
            match self.pty.file().read(&mut block[count..]) {
                Ok(0) => break,
                Ok(read) => count += read,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Some(count),
                Err(_) => break,
            }
        }
        (count > 0).then_some(count)
    }

    fn at_work(&self, files: &Files) -> AtWork {
        let front = tcgetpgrp(self.pty.file()).ok();
        let of = |process: Pid, what| format!("/proc/{}/{what}", process.as_raw_nonzero());
        let name = front.and_then(|front| {
            let name = files.read_to_string_up_to(Path::new(&of(front, "comm")), MAX_NAME);
            Some(name.ok()?.trim().to_owned())
        });
        let folder = files.read_link(Path::new(&of(self.id, "cwd"))).ok();
        AtWork {
            name,
            is_first: front.is_none_or(|front| front == self.id),
            folder: folder.map(RawPath::from),
        }
    }
}

/// Waits until the process ends, and leaves its id to it.
fn wait_for(process: Pid) -> TaskOutcome {
    loop {
        match waitid(
            WaitId::Pid(process),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        ) {
            Ok(Some(status)) => {
                let signal = status.terminating_signal().map(TaskOutcome::Signalled);
                let code = || TaskOutcome::Exited(status.exit_status().unwrap_or(0));
                return signal.unwrap_or_else(code);
            }
            Ok(None) | Err(Errno::INTR) => {}
            Err(_) => return TaskOutcome::Cancelled,
        }
    }
}

/// Does what the window asks for.
struct Orders<'a> {
    device: &'a Device,
    files: &'a Files,
    link: &'a Link<Order, Said>,
    /// Input that the device has not taken yet.
    waiting: VecDeque<u8>,
}

impl Orders<'_> {
    /// Goes on until the program has `ended`, and has it end when the window closes the
    /// terminal.
    fn follow(mut self, ended: &Receiver<Never>) {
        loop {
            let retry = if self.waiting.is_empty() {
                never()
            } else {
                after(RETRY)
            };
            select! {
                recv(self.link.requests()) -> order => match order {
                    Ok(Order::Input(bytes)) => self.waiting.extend(bytes),
                    Ok(Order::Resize(size)) => self.resize(size),
                    Ok(Order::Look) => {
                        let now = self.device.at_work(self.files);
                        let is_asked = true;
                        self.link.tell(Said::AtWork { now, is_asked });
                    }
                    Err(_) => break,
                },
                recv(ended) -> _ => return,
                recv(retry) -> _ => {}
            }
            self.write();
        }
        let process = &self.device.process;
        process.signal(|id| kill_process(id, Signal::HUP));
        if ended.recv_timeout(GRACE) == Err(RecvTimeoutError::Timeout) {
            process.kill();
        }
    }

    /// Writes what the device takes now. The rest waits for a program that reads.
    fn write(&mut self) {
        while !self.waiting.is_empty() {
            match self.device.pty.file().write(self.waiting.as_slices().0) {
                Ok(0) => return,
                Ok(count) => drop(self.waiting.drain(..count)),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => return,
                Err(_) => return self.waiting.clear(),
            }
        }
    }

    fn resize(&self, size: Size) {
        let size = Winsize {
            ws_row: size.lines,
            ws_col: size.columns,
            ws_xpixel: size.columns.saturating_mul(size.cell_width),
            ws_ypixel: size.lines.saturating_mul(size.cell_height),
        };
        // Fails only once the device is gone.
        let _ = tcsetwinsize(self.device.pty.file(), size);
    }
}

/// The variable that says that the terminal shows any character, if `variable` has nothing
/// about a language, as in most containers. Without it, programs take a character outside of
/// English for several ones and write long lines over themselves.
fn characters(variable: impl Fn(&str) -> Option<OsString>) -> Option<(String, String)> {
    let is_said = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .any(|name| variable(name).is_some_and(|value| !value.is_empty()));
    (!is_said).then(|| ("LC_CTYPE".into(), "C.UTF-8".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_language_is_left_as_it_is_and_none_means_any_character() {
        let expected = Some(("LC_CTYPE".to_owned(), "C.UTF-8".to_owned()));
        assert_eq!(characters(|_| None), expected);
        for name in ["LC_ALL", "LC_CTYPE", "LANG"] {
            let with = |value: &'static str| {
                characters(move |asked| (asked == name).then(|| value.into()))
            };
            assert_eq!(with(""), expected);
            assert_eq!(with("C"), None);
            assert_eq!(with("de_DE.UTF-8"), None);
        }
    }
}
