//! The talk with a model about one question. It goes on beside the programs that reach
//! the model, on the computer of the user, who has a login there.

use std::{
    process::{ChildStdin, ChildStdout},
    sync::{Mutex, MutexGuard, OnceLock, PoisonError},
    thread,
    time::Duration,
};

use crossbeam_channel::{Receiver, bounded, select, unbounded};
use retrowork_host::{
    place::Place,
    task::{Process, ProcessSpec},
    work::{Link, Lost, Never, Work},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Answer, Heard, Topic, claude, codex,
    server::{self, Server},
};

/// How long a program may take to say why it stopped.
pub(crate) const LAST_WORDS: Duration = Duration::from_millis(500);
/// Why a talk ends early.
const WITHDRAWN: &str = "The question was withdrawn";

/// Gets a model ready for one question, and has it answer that.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct AskModel {
    pub(crate) model: Reached,
    pub(crate) topic: Topic,
    /// The hidden files that the model may see.
    pub(crate) opened: Vec<String>,
}

/// How a model is reached.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Reached {
    /// Through the program of Claude, which knows the model by this name.
    Claude { program: String, name: String },
    /// Through the program of Codex, which knows the model by this name.
    Codex { program: String, name: String },
    /// Through a server, which the program `curl` asks.
    Server(Server),
}

/// What the window tells a talk.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Order {
    /// The question.
    Ask(String),
    /// What the tool said that the model used.
    Used(Result<String, String>),
}

/// What a talk tells the window before the answer is there.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Said {
    /// What the model does.
    Heard(Heard),
    /// The model uses a tool on the files of the project, and waits for what that says.
    Uses {
        tool: String,
        #[serde(with = "retrowork_host::json")]
        arguments: Value,
    },
}

impl Work for AskModel {
    const NAME: &'static str = "ask a model";
    type Request = Order;
    type Event = Said;
    /// The answer comes only after the question, also when the model cannot be reached.
    type Answer = Result<Answer, String>;

    fn run(self, place: &Place, link: &Link<Order, Said>) -> Self::Answer {
        let Self {
            model,
            topic,
            opened,
        } = self;
        let (pass_on, orders) = unbounded();
        let talk = Talk {
            place,
            link,
            orders,
            question: OnceLock::new(),
            line: Mutex::default(),
        };
        let (is_open, closed) = bounded::<Never>(0);
        thread::scope(|scope| {
            let talk = &talk;
            let listen = move || {
                loop {
                    select! {
                        recv(talk.link.requests()) -> order => match order {
                            Ok(order) => drop(pass_on.send(order)),
                            Err(_) => return talk.close(),
                        },
                        recv(closed) -> _ => return,
                    }
                }
            };
            (thread::Builder::new().name("assistant-orders".into()))
                .spawn_scoped(scope, listen)
                .map_err(|error| format!("Cannot start a thread: {error}"))?;
            let _is_open = is_open;
            let answer = match &model {
                Reached::Claude { program, name } => {
                    claude::answer(talk, program, name, &topic, &opened)
                }
                Reached::Codex { program, name } => codex::answer(talk, program, name, &topic),
                Reached::Server(server) => server::answer(talk, server, &topic),
            };
            talk.question()?;
            answer
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// The side of the model in a talk with the window.
pub(crate) struct Talk<'a> {
    pub(crate) place: &'a Place,
    link: &'a Link<Order, Said>,
    /// What the window says. The channel closes when the question is withdrawn.
    orders: Receiver<Order>,
    question: OnceLock<String>,
    line: Mutex<Line>,
}

/// The programs through which a model is reached, one at a time.
#[derive(Default)]
struct Line {
    /// Whether nobody waits for an answer any more.
    is_closed: bool,
    program: Option<Process>,
}

impl Talk<'_> {
    /// Waits for the question.
    pub(crate) fn question(&self) -> Result<&str, String> {
        if let Some(question) = self.question.get() {
            return Ok(question);
        }
        match self.orders.recv() {
            Ok(Order::Ask(question)) => Ok(self.question.get_or_init(|| question)),
            _ => Err(WITHDRAWN.into()),
        }
    }

    /// Tells the window what the model does.
    pub(crate) fn tell(&self, heard: Option<Heard>) {
        if let Some(heard) = heard {
            self.link.tell(Said::Heard(heard));
        }
    }

    /// Uses a tool on the files of the project, and waits for what that says. The model uses
    /// one after the other.
    pub(crate) fn use_tool(&self, tool: &str, arguments: &Value) -> Result<String, String> {
        self.link.tell(Said::Uses {
            tool: tool.to_owned(),
            arguments: arguments.clone(),
        });
        match self.orders.recv() {
            Ok(Order::Used(result)) => result,
            _ => Err(WITHDRAWN.into()),
        }
    }

    /// Starts a program in place of the one before, unless the question was withdrawn. It
    /// ends with the talk.
    pub(crate) fn start(
        &self,
        spec: &ProcessSpec,
    ) -> Result<(Process, ChildStdin, ChildStdout), String> {
        let mut line = self.line();
        if line.is_closed {
            return Err(WITHDRAWN.into());
        }
        let started = Process::start(self.place, spec)?;
        line.program = Some(started.0.clone());
        Ok(started)
    }

    /// Ends the program, as nobody waits for an answer any more.
    fn close(&self) {
        let mut line = self.line();
        line.is_closed = true;
        if let Some(program) = &line.program {
            program.request_kill();
        }
    }

    fn line(&self) -> MutexGuard<'_, Line> {
        self.line.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Why a program ended without an answer, in its own words.
pub(crate) fn last_words(program: &Process) -> String {
    let last = program.stderr_tail(LAST_WORDS).pop();
    last.unwrap_or_else(|| "The program ended without an answer".into())
}
