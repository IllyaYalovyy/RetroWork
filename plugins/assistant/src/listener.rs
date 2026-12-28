//! A model that waits for a question, whoever provides it.

use std::{
    process::{ChildStdin, ChildStdout},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{Sender, channel},
    },
    thread,
    time::Duration,
};

use retrowork_host::task::{Process, ProcessSpec};
use retrowork_platform::{CommandContext, Inbox, here};

use crate::{Answer, Heard};

/// How long a program may take to say why it stopped.
pub(crate) const LAST_WORDS: Duration = Duration::from_millis(500);

/// Gets what is heard of a model, on the thread of the window.
type Reply = Arc<dyn Fn(Heard, &mut CommandContext<'_>) + Send + Sync>;

/// A model that waits for one question. Dropping it withdraws the question.
pub struct Listener {
    /// Takes the question to the thread that talks to the model.
    question: Option<Sender<(String, Reply)>>,
    line: Line,
}

/// Runs the programs through which a model is reached, one at a time.
#[derive(Clone, Default)]
pub(crate) struct Line(Arc<Mutex<LineState>>);

#[derive(Default)]
struct LineState {
    /// Whether nobody waits for an answer any more.
    is_closed: bool,
    program: Option<Process>,
}

impl Line {
    fn state(&self) -> MutexGuard<'_, LineState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts a program, unless the question was withdrawn.
    pub(crate) fn start(
        &self,
        spec: &ProcessSpec,
    ) -> Result<(Process, ChildStdin, ChildStdout), String> {
        let mut state = self.state();
        if state.is_closed {
            return Err("The question was withdrawn".into());
        }
        let started = Process::start(&here(), spec)?;
        state.program = Some(started.0.clone());
        Ok(started)
    }

    fn is_closed(&self) -> bool {
        self.state().is_closed
    }

    /// Withdraws the question. The thread that started the program waits for its
    /// end.
    fn close(&self) {
        let mut state = self.state();
        state.is_closed = true;
        if let Some(program) = &state.program {
            program.request_kill();
        }
    }
}

/// Why a program ended without an answer, in its own words.
pub(crate) fn last_words(program: &Process) -> String {
    let last = program.stderr_tail(LAST_WORDS).pop();
    last.unwrap_or_else(|| "The program ended without an answer".into())
}

impl Listener {
    /// Waits for the question on a thread of its own, where `converse` finds the
    /// answer then. What it tells before arrives through `inbox`.
    pub(crate) fn new(
        line: Line,
        inbox: Inbox,
        converse: impl FnOnce(&str, &dyn Fn(Heard)) -> Result<Answer, String> + Send + 'static,
    ) -> Result<Self, String> {
        let (question, asked) = channel::<(String, Reply)>();
        let listener = Self {
            question: Some(question),
            line: line.clone(),
        };
        thread::Builder::new()
            .name("assistant".into())
            .spawn(move || {
                if let Ok((question, reply)) = asked.recv() {
                    let tell = |heard| {
                        let (reply, line) = (Arc::clone(&reply), line.clone());
                        // Without a window there is nobody to tell.
                        let _ = inbox.post_blocking(Box::new(move |cx| {
                            if !line.is_closed() {
                                reply(heard, cx);
                            }
                        }));
                    };
                    tell(Heard::Answer(converse(&question, &tell)));
                }
                let program = line.state().program.take();
                if let Some(program) = program {
                    program.kill();
                }
            })
            .map_err(|error| format!("Cannot start a thread: {error}"))?;
        Ok(listener)
    }

    /// Asks `question`, the only one of this listener. `reply` gets what is
    /// heard from the model, until the listener is dropped.
    pub fn ask(
        &mut self,
        question: &str,
        reply: impl Fn(Heard, &mut CommandContext<'_>) + Send + Sync + 'static,
    ) -> Result<(), String> {
        let asked = self.question.take().ok_or("This was asked already")?;
        (asked.send((question.to_owned(), Arc::new(reply))))
            .map_err(|_| "The program has ended".into())
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.line.close();
    }
}
