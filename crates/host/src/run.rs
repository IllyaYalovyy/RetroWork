//! Runs a program for a window.

use std::time::Duration;

use crossbeam_channel::{select, unbounded};
use serde::{Deserialize, Serialize};

use crate::{
    place::Place,
    task::{
        MAX_LINE_BYTES, OutputLine, ProcessSpec, TaskEvent, TaskOutcome, spawn_with_stdout_limit,
    },
    work::{Link, Lost, Work},
};

/// Runs a program and tells its output. When the window lets go, the program is
/// killed with all that it started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    /// What to run.
    pub spec: ProcessSpec,
    /// The bytes kept of each line on standard output.
    pub stdout_limit: usize,
}

impl Run {
    /// Runs `spec` and keeps lines of the usual length.
    pub fn new(spec: ProcessSpec) -> Self {
        Self {
            spec,
            stdout_limit: MAX_LINE_BYTES,
        }
    }
}

/// Asks a program to stop, and kills it when it does not soon.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stop;

/// What a running program reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunEvent {
    /// The program runs.
    Started {
        /// Its process id, which is also the id of its group.
        pid: u32,
    },
    /// It printed these lines.
    Output(Vec<OutputLine>),
}

/// How a program ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunEnd {
    /// How it ended.
    pub outcome: TaskOutcome,
    /// From its start to its exit.
    pub duration: Duration,
}

impl Work for Run {
    const NAME: &'static str = "run";
    type Request = Stop;
    type Event = RunEvent;
    /// Fails when the program cannot start.
    type Answer = Result<RunEnd, String>;

    fn run(self, place: &Place, link: &Link<Stop, RunEvent>) -> Self::Answer {
        run(place, &self.spec, self.stdout_limit, link, |event| {
            link.tell(event);
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Runs a program to its end for a work that does something with its output, which
/// `told` gets. The program ends with the work, and when the window asks for that.
///
/// The output waits for `told`. Fails when the program cannot start.
pub fn run<E>(
    place: &Place,
    spec: &ProcessSpec,
    stdout_limit: usize,
    link: &Link<Stop, E>,
    mut told: impl FnMut(RunEvent),
) -> Result<RunEnd, String> {
    let (send, events) = unbounded();
    let program = spawn_with_stdout_limit(place, spec, stdout_limit, move |event| {
        let _ = send.send(event);
    })?;
    told(RunEvent::Started { pid: program.pid() });
    let mut program = Some(program);
    loop {
        let event = if let Some(running) = &program {
            select! {
                recv(events) -> event => event,
                recv(link.requests()) -> request => {
                    match request {
                        Ok(Stop) => running.cancel(),
                        // Dropping it kills the program. Its end is still
                        // awaited, so that nothing runs on unnoticed.
                        Err(_) => program = None,
                    }
                    continue;
                }
            }
        } else {
            events.recv()
        };
        match event {
            Ok(TaskEvent::Output(batch)) => told(RunEvent::Output(batch.lines)),
            Ok(TaskEvent::Finished { outcome, duration }) => {
                return Ok(RunEnd { outcome, duration });
            }
            Err(_) => return Err(format!("lost sight of `{}`", spec.program)),
        }
    }
}
