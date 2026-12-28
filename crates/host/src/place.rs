//! Where the files of a window are.

use std::{
    any::Any,
    sync::{Arc, Mutex, Once, Weak},
    time::Duration,
};

use crate::{
    files::{Disk, Files},
    lock,
    running::{Running, RunningWork},
    work::{Cancellation, Handle, Lost, Sink, Work, Works, start},
};

/// Where the files of a window are, and where its programs run.
///
/// Files are only reached and programs only started through a place, and only
/// [works](Work) are given one. So nothing that draws a window or reacts to its
/// user can wait for a disk or a network. Clones are the same place.
#[derive(Clone)]
pub struct Place(Arc<Inner>);

struct Inner {
    files: Files,
    has_programs: bool,
    works: Works,
    /// Done once the works may run.
    prepared: Once,
    running: Arc<Running>,
    programs: Mutex<Programs>,
}

/// The programs that works have started.
#[derive(Default)]
struct Programs {
    running: Vec<Weak<dyn Program>>,
    /// Those that are being started and cannot be killed yet.
    starting: usize,
    is_closed: bool,
}

/// A program that runs at a place, with all that it has started.
pub trait Program: Send + Sync {
    /// Kills it without waiting for its end.
    fn kill(&self);
}

impl Place {
    /// The computer this program runs on.
    pub fn this_computer(works: Works) -> Self {
        Self::new(Arc::new(Disk), true, works)
    }

    /// The computer this program runs on, whose files are reached through `files`,
    /// such as [`Guarded`](crate::files::Guarded) ones. Programs do not notice that.
    pub fn with_files(files: Files, works: Works) -> Self {
        Self::new(files, true, works)
    }

    /// Files that no program can see.
    pub fn without_programs(files: Files, works: Works) -> Self {
        Self::new(files, false, works)
    }

    fn new(files: Files, has_programs: bool, works: Works) -> Self {
        Self(Arc::new(Inner {
            files,
            has_programs,
            works,
            prepared: Once::new(),
            running: Arc::default(),
            programs: Mutex::default(),
        }))
    }

    /// The files of this place.
    pub fn files(&self) -> &Files {
        &self.0.files
    }

    /// Whether programs can be started here.
    pub fn has_programs(&self) -> bool {
        self.0.has_programs
    }

    /// What was [shared](Works::share) with all works of this place.
    pub fn shared<T: Any>(&self) -> impl Iterator<Item = &T> {
        self.0.works.shared()
    }

    /// The works that this place knows.
    pub fn works(&self) -> &Works {
        &self.0.works
    }

    /// Starts a work, which ends when the handle is dropped. The sink hears of
    /// everything else, also of messages that cannot be sent.
    ///
    /// Fails only when this program can start no more threads.
    pub fn start<W: Work>(&self, work: W, sink: Sink<W>) -> Result<Handle<W::Request>, Lost> {
        start(self, work, sink)
    }

    /// Does what comes [before all works](Works::before_all), or waits until another
    /// thread has done it. When a step crashes, the first work does as well, and the
    /// others go on without it.
    pub(crate) fn prepare(&self) {
        self.0.prepared.call_once_force(|state| {
            if !state.is_poisoned() {
                (self.0.works.steps_before_all().iter()).for_each(|step| step(self));
            }
        });
    }

    /// Asks all works to end, and those that start later as well. Returns whether
    /// they did so within `limit`.
    pub fn close(&self, limit: Duration) -> bool {
        self.0.running.close(limit)
    }

    /// Kills all programs that run here, and lets none start any more. Returns
    /// false while one is just being started, as it can only be killed after that.
    ///
    /// Unlike [`Self::close`] this does not wait for the works.
    pub fn kill_programs(&self) -> bool {
        let mut programs = lock(&self.0.programs);
        programs.is_closed = true;
        for program in programs.running.iter().filter_map(Weak::upgrade) {
            program.kill();
        }
        programs.starting == 0
    }

    /// Announces a program that a work starts by itself, which [`crate::task`] does for
    /// most of them. Until the result is dropped, it counts as starting. Fails when no
    /// programs run here, or none may start any more.
    pub fn start_program(&self) -> Result<StartingProgram, String> {
        if !self.0.has_programs {
            return Err("there are only files here".into());
        }
        let mut programs = lock(&self.0.programs);
        if programs.is_closed {
            return Err("RetroWork is closing".into());
        }
        programs.starting += 1;
        Ok(StartingProgram(self.clone()))
    }

    /// Lets a test hold a program in its start.
    #[cfg(feature = "test-support")]
    pub fn hold_program_start(&self) -> StartingProgram {
        self.start_program().expect("programs can start")
    }

    /// Counts a work as running until the result is dropped.
    pub(crate) fn note_running(&self, over: Cancellation) -> RunningWork {
        self.0.running.note(over)
    }
}

/// A program that is being started.
pub struct StartingProgram(Place);

impl StartingProgram {
    /// Lets the program be killed with all others, which may be right now. That goes on
    /// until the last hold on it is dropped.
    pub fn has_started(self, program: &Arc<dyn Program>) {
        let mut programs = lock(&self.0.0.programs);
        programs.running.retain(|other| other.strong_count() > 0);
        programs.running.push(Arc::downgrade(program));
        if programs.is_closed {
            program.kill();
        }
    }
}

impl Drop for StartingProgram {
    fn drop(&mut self) {
        lock(&self.0.0.programs).starting -= 1;
    }
}
