//! Projects on other computers and in containers.
//!
//! The window stays on the user's computer. A small helper runs where the project is and
//! does all that has to be done beside its files. This plugin brings the helper there,
//! connects with it again when the network was gone, and tells the user how that goes.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod agent;
mod carry;
mod computers;
mod connected;
mod devcontainer;
mod ports;
mod target;

use std::{
    cell::{Cell, RefCell},
    env,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
};

use retrowork_host::{
    Connection, Route,
    ask::{Asked, Expects},
    line::Line,
    reach::{Reached, Step},
    work::{Told, Works},
};
use retrowork_platform::{
    ActivationContext, ActivationError, Answer, CommandContext, CommandDefinition, CommandId,
    Dependency, MenuId, Module, ModuleManifest, Question, Severity, StatusLabel, StatusPart,
    StatusProgress, TextLine, Tone, host::Running,
};
use semver::Version;

use agent::{AGENT, LendAgent};
use connected::{Order, PATIENCE, Said, StayConnected};
use devcontainer::DeleteContainer;
use ports::{Ports, Wish};
pub use target::Target;

const ID: &str = "retrowork.remote";
/// The menu of the item in the status bar that names the computer.
const MENU: &str = "remote";
const TRY: &str = "remote.try-now";
const ANSWER: &str = "remote.answer";
const BUILD: &str = "remote.build-container";

/// The computer or container that has the projects of a window.
pub struct Elsewhere {
    name: String,
    stay: StayConnected,
    /// Programs in a container of a project may use the keys of the user.
    lends: Option<LendAgent>,
    line: Line,
    route: Route,
    reached: Reached,
}

/// The helpers that come with RetroWork.
pub struct ComingHelpers {
    /// The folder with one for each kind of computer.
    pub folder: PathBuf,
    /// What each of them says when it was made for this RetroWork.
    pub version: String,
}

impl Elsewhere {
    /// Works on the computer or in the container `target`, which the user knows as `name`.
    /// `record` is a file for the names of sessions that no window has ended yet.
    pub fn new(
        name: String,
        target: Target,
        helpers: ComingHelpers,
        record: Option<PathBuf>,
    ) -> std::io::Result<Self> {
        let agent = env::var_os(AGENT).filter(|_| matches!(target, Target::Project(_)));
        let lends = agent.map(|agent| LendAgent::new(agent.into()));
        let stay = StayConnected {
            target,
            agent: lends.as_ref().map(|lends| lends.there.clone()),
            helpers: helpers.folder,
            version: helpers.version,
            record,
            patience: PATIENCE,
        };
        let line = Line::default();
        let connection = Connection::new(line.clone(), line.clone())?;
        Ok(Self {
            name,
            stay,
            lends,
            line,
            route: Route::Helper(connection),
            reached: Reached::default(),
        })
    }

    /// What the user calls it.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// How the works of the project get there. They wait until there is a connection.
    pub fn route(&self) -> Route {
        self.route.clone()
    }
}

/// Adds what a helper does for this plugin where the projects are.
pub fn works_there(works: &mut Works) {
    agent::works_there(works);
}

/// Opens windows for other computers, and keeps the one that is elsewhere connected.
#[derive(Default)]
pub struct RemoteModule {
    /// Where the projects of this window are, if that is not the user's computer.
    pub elsewhere: Option<Elsewhere>,
    /// The file that starts another window. An update may have replaced it since this one
    /// was started.
    pub program: PathBuf,
    /// What every window of this user is started with, such as the folder for its state.
    pub words: Vec<String>,
}

impl Module for RemoteModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(ID, "Other Computers", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }

    fn works(&self, works: &mut Works) {
        works
            .add::<StayConnected>()
            .add::<LendAgent>()
            .add::<DeleteContainer>();
        works_there(works);
        computers::works(works);
        ports::works(works);
        if let Some(elsewhere) = &self.elsewhere {
            works.share(elsewhere.line.clone());
            works.share(elsewhere.route.clone());
            works.share(elsewhere.reached.clone());
        }
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let menu = MenuId::literal(MENU);
        cx.popup_menu(menu.clone(), "Computer")?;
        if let Some(elsewhere) = &self.elsewhere {
            let ports = ports::contribute(&elsewhere.name, &menu, cx)?;
            Remote::contribute(elsewhere, ports, &menu, cx)?;
        }
        computers::contribute((&self.program, &self.words), &menu, cx)
    }
}

/// How the way to the other computer is.
enum State {
    Tries(Doing),
    Connected,
    Away {
        reason: String,
        /// The next attempt begins only when the user wants it.
        waits: bool,
    },
    /// The helper has ended, and all that ran there with it.
    Ended(String),
}

/// What an attempt to connect does at the moment.
enum Doing {
    /// Runs the container.
    Starts,
    /// Copies a helper with so many bytes.
    Copies(u64),
    /// Waits for the other side.
    Connects,
}

/// Keeps a window connected with the computer that has its projects.
struct Remote {
    name: String,
    state: RefCell<State>,
    /// Whether it was connected at least once. Before, the user waits for it.
    was_connected: Cell<bool>,
    /// What the program that leads there asks, and the user has not seen yet.
    questions: RefCell<Vec<Asked>>,
    /// Whether the user has begun to answer in this attempt, and waits for what follows.
    is_answering: Cell<bool>,
    /// Why there is no connection, as the Output has it.
    told: RefCell<Option<String>>,
    stay: RefCell<Option<Running<Order>>>,
    ports: Rc<Ports>,
    _lends: Option<Running>,
}

impl Remote {
    fn contribute(
        elsewhere: &Elsewhere,
        ports: Rc<Ports>,
        menu: &MenuId,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        let lends = elsewhere.lends.clone().map(|lends| {
            let name = elsewhere.name.clone();
            cx.own_host().start(lends, move |told, cx| {
                if let Told::Ended(Some(reason)) = told {
                    let note = format!("Programs in {name} cannot use your SSH keys: {reason}");
                    cx.shell.output().append(note, Tone::Warning);
                }
            })
        });
        let remote = Rc::new(Self {
            name: elsewhere.name.clone(),
            state: RefCell::new(State::Tries(Doing::Connects)),
            was_connected: Cell::default(),
            questions: RefCell::default(),
            is_answering: Cell::default(),
            told: RefCell::default(),
            stay: RefCell::default(),
            ports,
            _lends: lends,
        });
        let shown = Rc::clone(&remote);
        cx.status_menu("status.computer", -10, menu.clone(), move |_| {
            Some(shown.label())
        })?;

        let (tried, can_try) = (Rc::clone(&remote), Rc::clone(&remote));
        let command = CommandDefinition::new(CommandId::literal(TRY), "Connect Now", move |cx| {
            match &*tried.state.borrow() {
                State::Ended(reason) => tried.offer_to_begin_again(reason, cx),
                _ => {
                    tried.send(Order::Try);
                }
            }
            Ok(())
        });
        cx.register_command(
            command
                .hide_when_unavailable()
                .available_when(move |_, _, _| match &*can_try.state.borrow() {
                    State::Away { .. } | State::Ended(_) => Ok(()),
                    // It can hang when the network has just changed.
                    State::Tries(Doing::Connects) if can_try.questions.borrow().is_empty() => {
                        Ok(())
                    }
                    _ => Err("RetroWork does not wait for a connection".to_owned()),
                }),
        )?;
        let (asked, can_answer) = (Rc::clone(&remote), Rc::clone(&remote));
        let command = CommandDefinition::new(CommandId::literal(ANSWER), "Answer…", move |cx| {
            asked.is_answering.set(true);
            for question in asked.questions.take() {
                asked.ask(question, cx);
            }
            Ok(())
        });
        cx.register_command(
            command
                .hide_when_unavailable()
                .available_when(
                    move |_, _, _| match can_answer.questions.borrow().is_empty() {
                        true => Err("nothing was asked".to_owned()),
                        false => Ok(()),
                    },
                ),
        )?;
        for (name, title, id, order) in [
            ("answer", "Answer…", ANSWER, 0),
            ("try", "Connect Now", TRY, 1),
        ] {
            cx.menu_item(
                menu.clone(),
                name,
                title,
                CommandId::literal(id),
                None,
                order,
            )?;
        }

        if let Target::Project(named) = &elsewhere.stay.target {
            let (command, title) = (CommandId::literal(BUILD), "Build the Container Again…");
            let (builds, named) = (Rc::clone(&remote), named.clone());
            cx.command(command.clone(), title, move |cx| {
                builds.offer_to_build(&named, cx);
                Ok(())
            })?;
            cx.command_keywords(&command, &["rebuild", "devcontainer"])?;
            cx.menu_item(menu.clone(), "build", title, command, None, 3)?;
        }

        let hearing: Weak<Self> = Rc::downgrade(&remote);
        let running = cx
            .own_host()
            .start(elsewhere.stay.clone(), move |told, cx| {
                if let Some(remote) = hearing.upgrade() {
                    remote.hear(told, cx);
                }
            });
        remote.stay.replace(Some(running));
        Ok(())
    }

    /// Returns `false` when nothing connects this window any more.
    fn send(&self, order: Order) -> bool {
        (self.stay.borrow().as_ref()).is_some_and(|stay| stay.send(order))
    }

    fn hear(self: &Rc<Self>, told: Told<Said, Option<String>>, cx: &mut CommandContext<'_>) {
        let state = match told {
            Told::Event(Said::Tries) => State::Tries(Doing::Connects),
            Told::Event(Said::Starts) => State::Tries(Doing::Starts),
            Told::Event(Said::Printed(lines)) => {
                let lines = lines.into_iter().map(|line| TextLine {
                    text: line.text,
                    tone: Tone::Muted,
                    styles: line.styles,
                });
                cx.shell.output().extend(lines);
                return;
            }
            Told::Event(Said::Failed(problem)) => {
                let name = &self.name;
                cx.shell.report_failure(format!("{name}: {problem}"));
                return;
            }
            Told::Event(Said::Ports(ports)) => {
                for port in ports {
                    self.ports.want(port, Wish::Note, cx);
                }
                return;
            }
            Told::Event(Said::Step(Step::Copies(bytes))) => State::Tries(Doing::Copies(bytes)),
            Told::Event(Said::Step(Step::Note(note))) => {
                let note = format!("{}: {note}", self.name);
                cx.shell.output().append(note, Tone::Warning);
                return;
            }
            Told::Event(Said::Connected) => {
                self.was_connected.set(true);
                self.told.take();
                State::Connected
            }
            Told::Event(Said::Asks(asked)) => {
                let is_awaited = !self.was_connected.get() || self.is_answering.get();
                // Otherwise a dialog would take what the user types at that moment. A note
                // opens none.
                if is_awaited || asked.expects == Expects::Nothing {
                    self.ask(asked, cx);
                } else {
                    self.questions.borrow_mut().push(asked);
                }
                return;
            }
            Told::Event(Said::Away { reason, pause }) => {
                // The next attempts mostly fail for the same reason.
                let told = self.told.replace(Some(reason.clone()));
                if told.as_ref() != Some(&reason) {
                    let said = format!("{} cannot be reached: {reason}", self.name);
                    cx.shell.output().append(said, Tone::Warning);
                }
                let waits = pause.is_none();
                if waits {
                    self.offer_to_try(&reason, cx);
                }
                State::Away { reason, waits }
            }
            // The window is closed.
            Told::Ended(None) => return,
            Told::Ended(Some(reason)) => {
                self.offer_to_begin_again(&reason, cx);
                State::Ended(reason)
            }
        };
        // Only a step belongs to an attempt that has asked something before.
        if !matches!(state, State::Tries(Doing::Copies(_))) {
            self.questions.take();
            self.is_answering.set(false);
        }
        self.state.replace(state);
    }

    fn label(&self) -> StatusLabel {
        let name = &self.name;
        let (note, detail, severity) = match &*self.state.borrow() {
            _ if !self.questions.borrow().is_empty() => (
                "asks something",
                format!("{name} needs an answer before RetroWork can go on there"),
                Some(Severity::Warning),
            ),
            State::Connected => ("", format!("The files and programs are on {name}"), None),
            State::Tries(Doing::Starts) => (
                "starting",
                "RetroWork starts the container. Output shows how far it is.".to_owned(),
                None,
            ),
            State::Tries(Doing::Copies(bytes)) => (
                "copying a helper",
                format!(
                    "RetroWork copies a program of {} MB there once",
                    megabytes(*bytes)
                ),
                None,
            ),
            State::Tries(Doing::Connects) => (
                "connecting",
                format!("RetroWork connects with {name}"),
                None,
            ),
            State::Away { reason, waits } => {
                let next = match waits {
                    true => "",
                    false => "\nIt is tried again by itself. What you type stays here.",
                };
                let severity = Some(Severity::Warning);
                ("no connection", format!("{reason}{next}"), severity)
            }
            State::Ended(reason) => {
                let detail = format!("{reason}\nConnect Now opens the same files again.");
                ("ended", detail, Some(Severity::Error))
            }
        };
        let said = [name.as_str(), note].join(" ");
        let mut label = StatusLabel::new(said.trim_end());
        label.parts = vec![StatusPart::icon("server", said.trim_end(), Tone::Normal)];
        label.detail = Some(detail);
        label.severity = severity;
        if matches!(&*self.state.borrow(), State::Tries(_)) && severity.is_none() {
            label.progress = Some(StatusProgress::Unknown);
        }
        label
    }

    /// Shows what the program that leads there wants to know.
    fn ask(self: &Rc<Self>, asked: Asked, cx: &mut CommandContext<'_>) {
        let remote = Rc::clone(self);
        let title = format!("Connect with {}", self.name);
        cx.ask_for_program(title, asked, move |answer| {
            remote.send(Order::Answer(answer));
        });
    }

    /// Tells why there is no window for the other computer yet.
    fn offer_to_try(self: &Rc<Self>, reason: &str, cx: &mut CommandContext<'_>) {
        let question = Question {
            kind: "remote-unreached",
            title: format!("RetroWork cannot reach {}", self.name),
            detail: reason.to_owned(),
            agree: "Try Again",
            enter: Answer::Agree,
        };
        let remote = Rc::clone(self);
        let agreed = move |_: &mut CommandContext<'_>| {
            remote.send(Order::Try);
            Ok(())
        };
        if let Err(reason) = cx.confirm_action(question, agreed) {
            cx.shell.report_failure(reason);
        }
    }

    /// The container of the project that the user has `named` follows the description that
    /// it was made with.
    fn offer_to_build(self: &Rc<Self>, named: &Path, cx: &mut CommandContext<'_>) {
        let question = Question {
            kind: "remote-build",
            title: format!("Build {} again?", self.name),
            detail: "It is made as its description says now. Programs that run there end, and \
                     files there that do not belong to the project are lost. Texts that are \
                     not saved are kept."
                .into(),
            agree: "Build Again",
            enter: Answer::Cancel,
        };
        let (remote, delete) = (Rc::clone(self), DeleteContainer(named.to_owned()));
        let agreed = move |cx: &mut CommandContext<'_>| {
            cx.shell.request_restart();
            // Otherwise, the user has to look after a text first and can still stay. What runs
            // there ends before the container is deleted.
            if cx.shell.restart_requested() && !remote.send(Order::Delete) {
                cx.services.own_host().ask(delete, |(), _| {}).detach();
            }
            Ok(())
        };
        if let Err(reason) = cx.confirm_action(question, agreed) {
            cx.shell.report_failure(reason);
        }
    }

    /// Nothing that this window has begun there goes on any more.
    fn offer_to_begin_again(&self, reason: &str, cx: &mut CommandContext<'_>) {
        let question = Question {
            kind: "remote-ended",
            title: format!("RetroWork has to begin again on {}", self.name),
            detail: format!(
                "It cannot go on there: {reason}. All programs that ran there have ended.\n\n\
                 RetroWork opens the same files again. Texts that are not saved are kept."
            ),
            agree: "Begin Again",
            enter: Answer::Agree,
        };
        let agreed = |cx: &mut CommandContext<'_>| {
            cx.shell.request_restart();
            Ok(())
        };
        if let Err(reason) = cx.confirm_action(question, agreed) {
            cx.shell.report_failure(reason);
        }
    }
}

/// A size in whole megabytes, at least one.
fn megabytes(bytes: u64) -> u64 {
    bytes.div_ceil(1_000_000)
}
