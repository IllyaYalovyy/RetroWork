//! Another computer, which is a folder of this one with a shell of its own.

use std::{
    fs,
    os::unix::fs::symlink,
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use retrowork_host::{
    Connection, Run, RunEvent,
    line::Line,
    place::Place,
    reach::{Helpers, Reaching, Session, Step, Target, Unreached},
    task::{Process, ProcessSpec},
    work::{Handle, Told, Work, Works},
};

pub const LIMIT: Duration = Duration::from_secs(30);

/// A home on a computer that never had a helper.
pub struct Computer {
    pub folder: tempfile::TempDir,
    pub helpers: Helpers,
    pub place: Place,
    pub target: Target,
}

impl Computer {
    /// It gets the helper `program`, which says this `version`.
    pub fn new(program: &str, version: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let place = Place::this_computer(Works::default());
        let machine = std::env::consts::ARCH;
        let helpers = folder.path().join("helpers");
        fs::create_dir(&helpers).unwrap();
        for name in ["home", "tmp"] {
            fs::create_dir(folder.path().join(name)).unwrap();
        }
        symlink(program, helpers.join(format!("retrowork-helper-{machine}"))).unwrap();
        let helpers = Helpers::find(place.files(), &helpers, version).unwrap();
        let mut computer = Self {
            folder,
            helpers,
            place,
            target: Target::container("", ""),
        };
        computer.target = computer.with_shell("/bin/sh");
        computer
    }

    pub fn home(&self) -> PathBuf {
        self.folder.path().join("home")
    }

    /// Runs a shell with a home of its own.
    pub fn with_shell(&self, shell: &str) -> Target {
        let home = self.home();
        let temporary = self.folder.path().join("tmp");
        Target {
            program: "env".into(),
            args: vec![
                "-u".into(),
                "XDG_CACHE_HOME".into(),
                "-u".into(),
                "XDG_STATE_HOME".into(),
                format!("HOME={}", home.display()),
                format!("TMPDIR={}", temporary.display()),
                format!("SHELL={shell}"),
                "PATH=/of/the/image:/usr/bin:/bin".into(),
            ],
            takes_text: false,
        }
    }

    /// Connects once. Returns what was told on the way.
    pub fn reach(&self, session: &Session) -> (Result<Reaching, Unreached>, Vec<Step>) {
        let mut reaching =
            Reaching::start(&self.place, &self.target, &self.helpers, session, []).unwrap();
        let mut steps = Vec::new();
        let ended = reaching.wait(self.place.files(), &self.helpers, |step| steps.push(step));
        (ended.map(|()| reaching), steps)
    }
}

/// A session that begins under this name.
pub fn new(name: &str) -> Session {
    Session::New {
        name: name.into(),
        before: Vec::new(),
    }
}

/// A connection over a line that a thread carries.
pub fn carried(
    reaching: Reaching,
    line: &Line,
) -> (Process, thread::JoinHandle<Result<(), Unreached>>) {
    let (process, line) = (reaching.process().clone(), line.clone());
    (process, thread::spawn(move || reaching.carry(&line)))
}

/// What a work tells.
pub type Heard<W> = mpsc::Receiver<Told<<W as Work>::Event, <W as Work>::Answer>>;

pub fn start<W: Work>(connection: &Connection, work: W) -> (Handle<W::Request>, Heard<W>) {
    let (sender, told) = mpsc::channel();
    let handle = connection.start(work, Arc::new(move |it| sender.send(it).is_ok()));
    (handle.unwrap(), told)
}

/// Lets a shell at the other end run some lines.
pub fn shell(lines: &str) -> Run {
    Run {
        spec: ProcessSpec::new("sh", "/").args(["-c", lines]),
        stdout_limit: 8192,
    }
}

/// What a program prints until its end.
pub fn output(told: &Heard<Run>) -> String {
    let mut text = String::new();
    loop {
        match told.recv_timeout(LIMIT).unwrap() {
            Told::Event(RunEvent::Output(lines)) => {
                lines
                    .iter()
                    .for_each(|line| text.extend([&line.text, "\n"]));
            }
            Told::Event(RunEvent::Started { .. }) => {}
            Told::Ended(end) => {
                end.unwrap();
                return text;
            }
        }
    }
}

pub fn until(what: &str, is_so: impl Fn() -> bool) {
    let begin = Instant::now();
    while !is_so() {
        assert!(begin.elapsed() < LIMIT, "{what}");
        thread::sleep(Duration::from_millis(10));
    }
}
