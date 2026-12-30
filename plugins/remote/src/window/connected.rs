//! Stays connected with the helper where the project is.
//!
//! This runs on the user's computer, which has the programs that lead elsewhere.

use std::{
    env,
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, select};
use retrowork_host::{
    ask::{Answer, Asked, Questions},
    errands::Errands,
    files::Files,
    line::Line,
    place::Place,
    programs,
    reach::{Helpers, Reached, Reaching, Session, Step, Unreached},
    task::{OutputLine, Process, Stream},
    work::{Cancellation, Link, Lost, Never, Question as _, Work},
};
use serde::{Deserialize, Serialize};

use crate::{
    carry::There,
    window::{
        devcontainer::{self, DeleteContainer, Made},
        target::{Engine, Entrance, Target},
    },
};

/// How long to wait before trying again, which doubles each time.
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(30);

/// How long the other end may say nothing in the first attempt. `ssh` has a limit too, but
/// that would also count the time in which the user types a password for another computer
/// on the way.
pub(crate) const PATIENCE: Duration = Duration::from_secs(30);
/// This doubles after each silent attempt, up to so many times. Some computers need long to
/// let somebody in.
const MOST_PATIENCE: u32 = 4;

/// Stops the containers that a filter finds. The last command keeps the shell until then,
/// and with it the words by which others find it.
const STOP: &str = r#""$0" stop $("$0" ps --quiet --filter "$1"); :"#;
/// How often to look whether that is over.
const STOP_PAUSE: Duration = Duration::from_millis(100);

/// Most sessions of windows that were killed which the next one ends.
const MAX_BEFORE: usize = 8;

/// Connects with the helper, and does so again when the connection breaks. The stream that
/// the works of the project use has to be [shared](retrowork_host::work::Works::share), and
/// what keeps the way that was found.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StayConnected {
    pub target: Target,
    /// Where programs there find an agent with SSH keys, if the user lends theirs.
    pub agent: Option<PathBuf>,
    /// The folder of the helpers that come with RetroWork.
    pub helpers: PathBuf,
    /// What they say when they were made for this RetroWork.
    pub version: String,
    /// Names the sessions that no window has ended yet, so that the next one does.
    pub record: Option<PathBuf>,
    /// How long the other end may say nothing at first.
    pub patience: Duration,
}

/// What the user wants.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Order {
    /// Another attempt at once, also when one is under way.
    Try,
    /// The answer to a question. A refusal ends the attempt, and the user has to begin the
    /// next one.
    Answer(Answer),
    /// To delete the container of the project when the window has closed.
    Delete,
}

/// What the user has to know.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Said {
    Tries,
    /// The container has to be started first.
    Starts,
    /// What the program that makes the container prints.
    Printed(Vec<OutputLine>),
    /// A command of the project failed in its new container.
    Failed(String),
    /// The user needs these ports of the other end here.
    Ports(Vec<There>),
    Step(Step),
    /// The works of the project go on.
    Connected,
    /// The program that leads there asks something.
    Asks(Asked),
    /// There is no connection. The next try is after the pause, or only when the user
    /// wants it.
    Away {
        reason: String,
        pause: Option<Duration>,
    },
}

impl Work for StayConnected {
    const NAME: &'static str = "stay connected";
    type Request = Order;
    type Event = Said;
    /// Why no connection helps any more. Nothing if the window was closed.
    type Answer = Option<String>;

    fn run(self, place: &Place, link: &Link<Order, Said>) -> Self::Answer {
        let line = place.shared::<Line>().next()?.clone();
        let ended = self.stay(place, &line, link).err();
        // The works that still wait for the other end learn that nothing will come.
        line.break_off((ended.as_deref()).unwrap_or("the window was closed without one"));
        ended
    }

    fn lost(lost: Lost) -> Self::Answer {
        Some(lost.into())
    }
}

impl StayConnected {
    /// Returns `Ok` once the window is closed, and otherwise why it is over.
    fn stay(&self, place: &Place, line: &Line, link: &Link<Order, Said>) -> Result<(), String> {
        let files = place.files();
        let folder = self.helpers.display();
        let helpers = Helpers::find(files, &self.helpers, &self.version)
            .map_err(|error| format!("cannot read the helpers in {folder}: {error}"))?;
        let errands =
            (place.shared::<Errands>().next()).ok_or("this program cannot ask for a password")?;
        let teller = link.teller();
        let questions = Questions::listen(files, errands, move |asked| {
            teller.tell(Said::Asks(asked));
        })
        .map_err(|error| format!("cannot take questions: {error}"))?;
        let attempts = Attempts {
            target: &self.target,
            agent: self.agent.as_deref(),
            helpers: &helpers,
            place,
            line,
            link,
            questions: &questions,
            present: Mutex::default(),
            made: Mutex::default(),
            deletes: AtomicBool::default(),
        };
        let (tries, try_now) = bounded(1);
        // Closes when the attempts are over.
        let (attempting, over) = bounded::<Never>(0);
        thread::scope(|scope| {
            let attempts = &attempts;
            let orders = thread::Builder::new()
                .name("orders".into())
                .spawn_scoped(scope, move || {
                    attempts.take_orders(&over, &tries);
                    attempts.give_up(Cut::Closed);
                })
                .map_err(|error| error.to_string())?;
            let ended = self.go_on(attempts, &try_now);
            if ended.is_ok() {
                // The window has let go, so this ends after the last order.
                let _ = orders.join();
                attempts.leave();
            }
            drop(attempting);
            ended
        })
    }

    /// Tries until the window is closed or nothing helps any more.
    fn go_on(&self, attempts: &Attempts<'_>, try_now: &Receiver<()>) -> Result<(), String> {
        let record = Record::read(attempts.place.files(), self.record.as_deref());
        let name = format!("{:032x}", fastrand::u128(..));
        record.write(&[record.before.as_slice(), std::slice::from_ref(&name)].concat());
        let mut session = Session::New {
            name: name.clone(),
            before: record.before.clone(),
        };
        let (mut pause, mut patience) = (FIRST_PAUSE, self.patience);
        loop {
            let (present, limit) = (session.clone(), patience);
            let connected = || {
                record.write(std::slice::from_ref(&name));
                session = Session::Known(name.clone());
                (pause, patience) = (FIRST_PAUSE, self.patience);
            };
            let (reason, helps) = match attempts.attempt(&present, limit, connected) {
                Ok(()) => {
                    record.write(&[]);
                    return Ok(());
                }
                // The next window deletes what is left of the session there.
                Err(Unreached::Ended(reason)) => return Err(reason),
                // At first the user waits for it, and can see whether the name is wrong.
                Err(Unreached::Away(reason)) => (reason, matches!(session, Session::Known(_))),
                Err(Unreached::Unfit(reason)) => (reason, false),
            };
            let cut = lock(&attempts.present).cut.take();
            let (reason, helps) = match cut {
                None => (reason, helps),
                Some(Cut::Closed) => return Ok(()),
                Some(Cut::Again) => continue,
                Some(Cut::Refused) => ("a question was not answered".to_owned(), false),
                Some(Cut::Silent) => {
                    patience = (patience * 2).min(self.patience * MOST_PATIENCE);
                    let seconds = limit.as_secs();
                    (format!("there was no answer for {seconds} seconds"), helps)
                }
            };
            let pause_now = helps.then_some(pause);
            attempts.link.tell(Said::Away {
                reason,
                pause: pause_now,
            });
            let waited = match pause_now {
                Some(pause) => try_now.recv_timeout(pause),
                None => try_now.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            if waited == Err(RecvTimeoutError::Disconnected) {
                return Ok(());
            }
            pause = (pause * 2).min(LONGEST_PAUSE);
        }
    }
}

/// What each attempt to connect needs.
struct Attempts<'a> {
    target: &'a Target,
    agent: Option<&'a Path>,
    helpers: &'a Helpers,
    place: &'a Place,
    line: &'a Line,
    link: &'a Link<Order, Said>,
    questions: &'a Questions,
    present: Mutex<Present>,
    /// The container of the project, and which ones are only there for the window.
    made: Mutex<Option<(Made, Option<String>)>>,
    /// Whether that container is to be deleted.
    deletes: AtomicBool,
}

/// The attempt that is under way.
#[derive(Default)]
struct Present {
    /// The program that leads to the target while there is no connection yet.
    process: Option<Process>,
    /// Why it was ended from here.
    cut: Option<Cut>,
}

/// Why an attempt is ended from here.
enum Cut {
    /// The window closes.
    Closed,
    /// The user wants another one at once.
    Again,
    /// The user did not want to answer a question.
    Refused,
    /// The other end said nothing for too long.
    Silent,
}

impl Attempts<'_> {
    /// Hands on what the user wants until the window closes or the attempts are over.
    fn take_orders(&self, over: &Receiver<Never>, tries: &Sender<()>) {
        loop {
            select! {
                recv(self.link.requests()) -> order => match order {
                    Ok(Order::Try) => {
                        // An attempt can hang when the network changes meanwhile.
                        if !self.give_up(Cut::Again) {
                            let _ = tries.try_send(());
                        }
                    }
                    Ok(Order::Answer(answer)) => {
                        let is_refusal = answer.text.is_none();
                        // The attempt that asked can be over.
                        if self.questions.answer(answer) && is_refusal {
                            self.give_up(Cut::Refused);
                        }
                    }
                    Ok(Order::Delete) => self.deletes.store(true, Ordering::SeqCst),
                    Err(_) => break,
                },
                recv(over) -> _ => break,
            }
        }
    }

    /// Connects, and carries the stream until the connection or the stream ends. Gives up
    /// when the other end says nothing for as long as `patience`.
    fn attempt(
        &self,
        session: &Session,
        patience: Duration,
        connected: impl FnOnce(),
    ) -> Result<(), Unreached> {
        // What the user wants from now on is for this attempt.
        let mut present = lock(&self.present);
        self.link.tell(Said::Tries);
        let Entrance { way, ports, .. } = self.enter(matches!(session, Session::New { .. }))?;
        let environment = self.questions.environment();
        let mut reaching = Reaching::start(self.place, &way, self.helpers, session, environment)
            .map_err(Unreached::Unfit)?;
        present.process = Some(reaching.process().clone());
        drop(present);
        if self.link.is_over() {
            self.give_up(Cut::Closed);
        }
        let reached = self.wait(&mut reaching, patience);
        // From here on, the works of the project need the connection until they have ended.
        lock(&self.present).process.take();
        self.questions.refuse_all();
        reached?;
        if let Some(reached) = self.place.shared::<Reached>().next() {
            reached.set(way);
        }
        connected();
        self.link.tell(Said::Connected);
        if !ports.is_empty() {
            self.link.tell(Said::Ports(ports));
        }
        reaching.carry(self.line)
    }

    /// Finds out how the target is reached now. A window that `begins` starts what has to
    /// run for that.
    fn enter(&self, begins: bool) -> Result<Entrance, Unreached> {
        let over = self.link.over();
        let starts = || {
            self.link.tell(Said::Starts);
        };
        match self.target {
            Target::Always(way) => Ok(Entrance {
                way: way.clone(),
                ports: Vec::new(),
                only_for_window: None,
            }),
            Target::Container { engine, name } => {
                self.engine(engine, over).enter(name, begins, starts)
            }
            Target::Project(named) => {
                let known = lock(&self.made).clone().filter(|_| !begins);
                if let Some((made, _)) = known {
                    let engine = self.engine(&made.engine, over);
                    return engine.enter_made(&made, self.agent, false);
                }
                starts();
                self.wait_for_stop(named);
                let (made, problem) = devcontainer::up(self.place, named, over, |lines| {
                    self.link.tell(Said::Printed(lines));
                })?;
                if let Some(problem) = problem {
                    self.link.tell(Said::Failed(problem));
                }
                // It runs for this window now, whether or not the window gets there.
                let this_one = format!("id={}", made.id);
                *lock(&self.made) = Some((made.clone(), Some(this_one)));
                let engine = self.engine(&made.engine, over);
                let entrance = engine.enter_made(&made, self.agent, true)?;
                devcontainer::introduce_user(&engine, &entrance.way, named);
                *lock(&self.made) = Some((made, entrance.only_for_window.clone()));
                Ok(entrance)
            }
        }
    }

    fn engine<'a>(&'a self, program: &'a str, over: &'a Cancellation) -> Engine<'a> {
        Engine {
            place: self.place,
            program,
            over,
        }
    }

    /// Waits until the containers have stopped that the window before does not need any
    /// more. Until then they seem to run, and would end in the middle of the work.
    fn wait_for_stop(&self, named: &Path) {
        let (files, word) = (self.place.files(), stops(named));
        if !has_process(files, &word) {
            return;
        }
        self.link.tell(Said::Printed(vec![OutputLine {
            stream: Stream::Stderr,
            text: "Waiting until the containers of the last window have stopped".into(),
            styles: Vec::new(),
            truncated: false,
        }]));
        while has_process(files, &word) && !self.link.is_over() {
            thread::sleep(STOP_PAUSE);
        }
    }

    /// The window is closed, so nobody needs the container of the project now.
    fn leave(&self) {
        if self.deletes.load(Ordering::SeqCst)
            && let Target::Project(named) = self.target
        {
            DeleteContainer(named.clone()).answer(self.place);
        } else if let Target::Project(named) = self.target
            && let Some((made, Some(which))) = lock(&self.made).take()
        {
            let home = env::home_dir().unwrap_or_else(|| "/".into());
            let words = ["-c", STOP, &made.engine, &which, &stops(named)].map(Into::into);
            // It takes some seconds, for which this window does not wait.
            let _ = programs::launch(self.place, Path::new("/bin/sh"), words, &home);
        }
    }

    /// Waits until the helper is there.
    fn wait(&self, reaching: &mut Reaching, patience: Duration) -> Result<(), Unreached> {
        // Closes with the first sign of the other end. Then `ssh` sees when it is gone.
        let (sign, silence) = bounded::<Never>(0);
        let watch = move || {
            if !ends(&silence, patience, || self.questions.are_open()) {
                self.give_up(Cut::Silent);
            }
        };
        thread::scope(|scope| {
            thread::Builder::new()
                .name("patience".into())
                .spawn_scoped(scope, watch)
                .map_err(|error| Unreached::Unfit(error.to_string()))?;
            let mut sign = Some(sign);
            reaching.wait(self.place.files(), self.helpers, |step| {
                sign.take();
                self.link.tell(Said::Step(step));
            })
        })
    }

    /// Ends an attempt that has not led to a connection yet. Returns whether there was one.
    fn give_up(&self, cut: Cut) -> bool {
        let mut present = lock(&self.present);
        let Some(process) = present.process.take() else {
            return false;
        };
        process.request_kill();
        present.cut = Some(cut);
        true
    }
}

/// The word that a process has while it stops the containers of a project.
fn stops(named: &Path) -> String {
    format!("stops {}", named.display())
}

/// Whether there is a process that was started with this word.
fn has_process(files: &Files, word: &str) -> bool {
    let all = Path::new("/proc");
    let mut processes = files.read_dir(all).into_iter().flatten().flatten();
    processes.any(|process| {
        let words = files.read(&all.join(process.name).join("cmdline"));
        let is_it = |other: &[u8]| other == word.as_bytes();
        words.is_ok_and(|words| words.split(|byte| *byte == 0).any(is_it))
    })
}

/// Waits for the end of `silence`, at most as long as `patience`. The time in which the user
/// `is_asked` something does not count.
fn ends(silence: &Receiver<Never>, patience: Duration, is_asked: impl Fn() -> bool) -> bool {
    const PARTS: u32 = 20;
    let mut passed = 0;
    while passed < PARTS {
        match silence.recv_timeout(patience / PARTS) {
            Err(RecvTimeoutError::Timeout) => passed = if is_asked() { 0 } else { passed + 1 },
            _ => return true,
        }
    }
    false
}

/// The names of sessions that were begun and not ended.
struct Record<'a> {
    files: &'a Files,
    path: Option<&'a Path>,
    before: Vec<String>,
}

impl<'a> Record<'a> {
    fn read(files: &'a Files, path: Option<&'a Path>) -> Self {
        let text = path.and_then(|path| files.read_to_string(path).ok());
        let is_name = |name: &&str| name.bytes().all(|byte| byte.is_ascii_alphanumeric());
        let before = text.iter().flat_map(|text| text.split_whitespace());
        Self {
            files,
            path,
            before: (before.filter(is_name).map(Into::into))
                .take(MAX_BEFORE)
                .collect(),
        }
    }

    /// A helper whose name is lost ends by itself after some days.
    fn write(&self, names: &[String]) {
        if let Some(path) = self.path {
            let _ = match names {
                [] => self.files.remove_file(path),
                names => self.files.write(path, names.join("\n").as_bytes()),
            };
        }
    }
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::{
        cell::Cell,
        sync::{Arc, mpsc},
    };

    use retrowork_host::{
        reach::Way,
        work::{Told, Works},
    };

    use super::*;

    const LIMIT: Duration = Duration::from_secs(20);

    #[test]
    fn the_user_has_as_much_time_as_they_need() {
        let (sign, silence) = bounded::<Never>(0);
        let looks = Cell::new(0);
        let is_asked = || looks.replace(looks.get() + 1) < 100;
        assert!(!ends(&silence, Duration::from_millis(20), is_asked));
        assert_eq!(looks.get(), 120);
        drop(sign);
        assert!(ends(&silence, LIMIT, || false));
    }

    /// Stays connected through a program that never says anything.
    fn stay(patience: Duration, check: impl FnOnce(&dyn Fn(Order), &dyn Fn() -> Said)) {
        let folder = tempfile::tempdir().unwrap();
        let mut works = Works::default();
        works.add::<StayConnected>();
        works.share(Line::default());
        works.share(Errands("/bin/false".into()));
        let place = Place::this_computer(works);
        let work = StayConnected {
            target: Target::Always(Way {
                program: "sh".into(),
                args: ["-c", "exec sleep 1000"].map(Into::into).into(),
                takes_text: false,
            }),
            agent: None,
            helpers: folder.path().into(),
            version: "one".into(),
            record: None,
            patience,
        };
        let (tell, told) = mpsc::channel();
        let sink = Arc::new(move |said| tell.send(said).is_ok());
        let orders = place.start(work, sink).unwrap();
        let order = |order| assert!(orders.send(order));
        let next = || match told.recv_timeout(LIMIT) {
            Ok(Told::Event(said)) => said,
            other => panic!("{other:?}"),
        };
        check(&order, &next);
        drop(orders);
        assert!(place.close(LIMIT), "it goes on without the window");
    }

    #[test]
    fn an_attempt_ends_without_an_answer_and_the_next_one_waits_longer() {
        stay(Duration::from_millis(250), |order, next| {
            for seconds in [0, 0, 1] {
                assert_eq!(next(), Said::Tries);
                let reason = format!("there was no answer for {seconds} seconds");
                let pause = None;
                assert_eq!(next(), Said::Away { reason, pause });
                order(Order::Try);
            }
        });
    }

    #[test]
    fn the_user_can_begin_a_new_attempt_at_any_time() {
        stay(LIMIT * 10, |order, next| {
            for _ in 0..3 {
                assert_eq!(next(), Said::Tries);
                order(Order::Try);
            }
        });
    }
}
