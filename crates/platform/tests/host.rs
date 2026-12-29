//! The window's side of works: who is told what, on which services, and for how long.

use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_host::{
    Route,
    files::{Files, Memory},
    place::Place,
    task::ProcessSpec,
    work::{Link, Lost, Never, Question, Told, Work, Works},
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandError, Module, ModuleManifest, ModuleResource,
    Platform,
    dap::{Client, requests::Command},
    host::{Host, Running},
};
use semver::Version;
use serde::{Deserialize, Serialize};

const LIMIT: Duration = Duration::from_secs(10);

/// Reads a text file.
#[derive(Serialize, Deserialize)]
struct Read(PathBuf);

impl Question for Read {
    const NAME: &'static str = "read";
    type Answer = Result<String, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        (place.files().read_to_string(&self.0)).map_err(|error| error.to_string())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Tells the numbers below each number it is asked for. A zero ends it.
#[derive(Serialize, Deserialize)]
struct Count;

/// Makes [`Count`] fail.
const UNLUCKY: u32 = 13;

impl Work for Count {
    const NAME: &'static str = "count";
    type Request = u32;
    type Event = u32;
    type Answer = String;

    fn run(self, place: &Place, link: &Link<u32, u32>) -> String {
        for end in link.requests() {
            assert_ne!(end, UNLUCKY, "that number brings bad luck");
            if end == 0 {
                return "counted".into();
            }
            for number in 0..end {
                link.tell(number);
                let text = number.to_string();
                (place.files().write(Path::new("/told"), text.as_bytes())).unwrap();
            }
        }
        place.files().write(Path::new("/ended"), b"").unwrap();
        "let go".into()
    }

    fn lost(lost: Lost) -> String {
        lost.into()
    }
}

/// Tells that something is lost, at once or when nobody listens any more.
#[derive(Serialize, Deserialize)]
struct Lose {
    is_late: bool,
}

impl Work for Lose {
    const NAME: &'static str = "lose";
    type Request = Never;
    type Event = String;
    type Answer = ();

    fn run(self, _: &Place, link: &Link<Never, String>) {
        if self.is_late {
            let _ = link.requests().recv();
        }
        link.tell("the last change is lost".into());
    }

    fn lost(_: Lost) {}

    fn unheard(told: Told<&String, &()>) -> Option<String> {
        match told {
            Told::Event(problem) => Some(problem.clone()),
            Told::Ended(()) => None,
        }
    }
}

/// Offers its services to the test.
#[derive(Clone, Default)]
struct Tester {
    hosts: Rc<RefCell<Vec<Host>>>,
    owner: Rc<Owner>,
}

/// Keeps a work until the window closes. Nothing depends on it then.
#[derive(Default)]
struct Owner(RefCell<Option<Running>>);

impl ModuleResource for Owner {
    fn shutdown(&self) {
        if let Some(work) = self.0.take() {
            work.dismiss();
        }
    }
}

/// Seen by callbacks of [`Tester`] only when they run with its services.
struct Known;

impl Module for Tester {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.host", "Tester", Version::new(1, 0, 0))
    }

    fn works(&self, works: &mut Works) {
        works.add::<Read>().add::<Count>().add::<Lose>();
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.provide(Rc::new(Known))?;
        cx.manage(self.owner.clone());
        self.hosts.replace(vec![cx.host(), cx.own_host()]);
        Ok(())
    }
}

/// A platform whose project has the file `/a`, and the user the file `/mine`.
struct Fixture {
    platform: Platform,
    project: Host,
    own: Host,
    owner: Rc<Owner>,
    files: Files,
}

impl Fixture {
    fn new() -> Self {
        let files: Files = Arc::new(Memory::new());
        files.write(Path::new("/a"), b"/b").unwrap();
        files.write(Path::new("/b"), b"the end").unwrap();
        let mut works = Works::default();
        retrowork_platform::works(&mut works);
        works.add::<Read>().add::<Count>().add::<Lose>();
        let project = Route::Here(Place::without_programs(Arc::clone(&files), works));
        let tester = Tester::default();
        let mut platform = Platform::builder()
            .module(tester.clone())
            .place(|works| {
                let own: Files = Arc::new(Memory::new());
                own.write(Path::new("/mine"), b"mine").unwrap();
                Place::without_programs(own, works)
            })
            .project("elsewhere", project)
            .build();
        // What it asks by itself is not what a test waits for.
        platform.settle(LIMIT);
        let [project, own] = tester.hosts.take().try_into().ok().unwrap();
        Self {
            platform,
            project,
            own,
            owner: tester.owner,
            files,
        }
    }

    /// Runs the window until `done`.
    fn pump_until(&mut self, done: impl Fn() -> bool) {
        let end = Instant::now() + LIMIT;
        while !done() {
            assert!(Instant::now() < end, "it did not happen in time");
            self.platform.wait(Duration::from_millis(5));
            self.platform.pump();
        }
    }

    /// Runs the window until a work notices that it was let go.
    fn pump_until_let_go(&mut self) {
        let files = Arc::clone(&self.files);
        self.pump_until(|| has_ended(&files));
    }
}

/// Whether [`Count`] ended because it was let go.
fn has_ended(files: &Files) -> bool {
    files.exists(Path::new("/ended"))
}

/// Collects what is told, and a function that takes it.
fn listener<T: 'static>() -> (Rc<RefCell<Vec<T>>>, impl Fn(T) + Clone) {
    let heard = Rc::new(RefCell::new(Vec::new()));
    let into = Rc::clone(&heard);
    (heard, move |told| into.borrow_mut().push(told))
}

#[test]
fn an_answer_comes_later_on_the_windows_thread_and_can_ask_again() {
    let mut fixture = Fixture::new();
    let (heard, hear) = listener();
    let host = fixture.project.clone();
    let asked = fixture.project.ask(Read("/a".into()), move |answer, cx| {
        assert!(cx.services.get::<Known>().is_some());
        cx.shell.set_status("half way");
        let next = answer.unwrap();
        (host.ask(Read(next.into()), move |answer, _| hear(answer))).detach();
    });
    assert!(asked.is_running() && heard.borrow().is_empty());
    fixture.platform.settle(LIMIT);
    assert!(!asked.is_running());
    assert_eq!(fixture.platform.shell().status(), "half way");
    assert_eq!(*heard.borrow(), [Ok("the end".into())]);
}

#[test]
fn the_files_of_the_project_and_of_the_user_are_apart() {
    let mut fixture = Fixture::new();
    let (heard, hear) = listener();
    for (host, path) in [
        (&fixture.own, "/mine"),
        (&fixture.own, "/a"),
        (&fixture.project, "/mine"),
    ] {
        let hear = hear.clone();
        (host.ask(Read(path.into()), move |answer, _| hear(answer.ok()))).detach();
    }
    fixture.platform.settle(LIMIT);
    let mut heard = heard.take();
    heard.sort();
    assert_eq!(heard, [None, None, Some("mine".into())]);
}

#[test]
fn a_work_that_follows_the_user_begins_once_they_rest() {
    let mut fixture = Fixture::new();
    let (heard, hear) = listener();
    let (rest, start) = (Duration::from_millis(50), Instant::now());
    let heard_first = hear.clone();
    let passed = (fixture.project).start_after(rest, Count, move |told, _| heard_first(told));
    assert!(passed.is_running() && !passed.send(1), "it has not begun");
    drop(passed);
    let work = (fixture.project).start_after(rest, Count, move |told, _| hear(told));
    fixture.pump_until(|| work.send(1));
    assert!(start.elapsed() >= rest);
    work.send(0);
    fixture.pump_until(|| !work.is_running());
    let told = [Told::Event(0), Told::Ended("counted".into())];
    assert_eq!(heard.take(), told);
    assert!(!has_ended(&fixture.files), "the first one never began");

    let (heard, hear) = listener();
    let asked = (fixture.project).ask_after(rest, Read("/b".into()), move |answer, _| hear(answer));
    fixture.platform.settle(LIMIT);
    assert!(!asked.is_running());
    assert_eq!(*heard.borrow(), [Ok("the end".into())]);
}

#[test]
fn nobody_is_told_after_letting_go() {
    let mut fixture = Fixture::new();
    let (heard, hear) = listener();
    drop((fixture.project).ask(Read("/a".into()), {
        let hear = hear.clone();
        move |answer, _| hear(answer.unwrap())
    }));
    let work = (fixture.project).start(Count, move |told, _| hear(format!("{told:?}")));
    assert!(work.send(2));
    fixture.pump_until(|| heard.borrow().len() == 2);
    drop(work);
    fixture.pump_until_let_go();
    fixture.platform.settle(LIMIT);
    assert_eq!(*heard.borrow(), ["Event(0)", "Event(1)"]);
}

#[test]
fn the_user_hears_what_is_lost_after_letting_go() {
    let problem = "the last change is lost";
    for is_late in [false, true] {
        println!("late: {is_late}");
        // While the window is open.
        let mut fixture = Fixture::new();
        drop(
            fixture
                .project
                .start(Lose { is_late }, |_, _| panic!("nobody listens")),
        );
        let end = Instant::now() + LIMIT;
        while fixture.platform.shell().status() != problem {
            assert!(Instant::now() < end, "the user heard nothing");
            fixture.platform.wait(Duration::from_millis(5));
            fixture.platform.pump();
        }
        let shutdown = fixture.platform.begin_shutdown().unwrap();
        assert_eq!(shutdown.shutdown(LIMIT), Ok(()), "it was told once");

        // When it closes, also if the window was told and had no turn since.
        let fixture = Fixture::new();
        let work = fixture
            .project
            .start(Lose { is_late }, |_, _| panic!("it had no turn"));
        assert!(is_late || fixture.platform.wait(LIMIT));
        let shutdown = fixture.platform.begin_shutdown().unwrap();
        assert_eq!(shutdown.shutdown(LIMIT), Err(problem.into()));
        drop(work);

        // Not when nothing depends on it.
        let fixture = Fixture::new();
        let work = fixture
            .project
            .start(Lose { is_late }, |_, _| panic!("it had no turn"));
        assert!(is_late || fixture.platform.wait(LIMIT));
        fixture.owner.0.replace(Some(work));
        let shutdown = fixture.platform.begin_shutdown().unwrap();
        assert_eq!(shutdown.shutdown(LIMIT), Ok(()));
    }
}

#[test]
fn a_work_takes_requests_and_its_answer_comes_last() {
    let mut fixture = Fixture::new();
    let (heard, hear) = listener();
    let work = (fixture.project).start(Count, move |told, _| hear(told));
    assert!(work.send(2) && work.send(1) && work.send(0));
    fixture.pump_until(|| !work.is_running());
    let told = [0, 1, 0].map(Told::Event);
    let told = (told.into_iter()).chain([Told::Ended("counted".into())]);
    assert_eq!(heard.take(), told.collect::<Vec<_>>());
    assert!(!work.send(1), "it has ended");
}

#[test]
fn a_work_waits_for_a_window_that_is_behind() {
    let mut fixture = Fixture::new();
    let (heard, hear) = listener();
    let work = (fixture.project).start(Count, move |told, _| hear(told));
    work.send(100);
    // It gets no further while the window does something else.
    let told = |files: &Files| files.read_to_string(Path::new("/told")).unwrap_or_default();
    let end = Instant::now() + LIMIT;
    while told(&fixture.files) != "7" {
        assert!(Instant::now() < end, "it told {}", told(&fixture.files));
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(told(&fixture.files), "7");
    fixture.pump_until(|| heard.borrow().len() == 100);
    drop(work);
}

#[test]
fn a_work_that_breaks_off_says_so() {
    let mut fixture = Fixture::new();
    let (heard, hear) = listener();
    let work = (fixture.project).start(Count, move |told, _| hear(told));
    work.send(UNLUCKY);
    fixture.pump_until(|| !work.is_running());
    let [Told::Ended(reason)] = &heard.take()[..] else {
        panic!("only the end is told");
    };
    assert!(reason.contains("that number brings bad luck"), "{reason}");
    let error = CommandError::from(Lost::Disconnected("cable".into()));
    assert_eq!(error.to_string(), "the connection is lost: cable");
}

#[test]
fn a_debugger_that_does_not_start_says_why() {
    let mut fixture = Fixture::new();
    let (heard, hear) = listener();
    let spec = ProcessSpec::new("adapter", "/");
    let adapter = Client::start(&fixture.project, spec, move |told, _| hear(told));
    // It has ended already, and the window did not hear of it yet.
    assert!(fixture.platform.wait(LIMIT));
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(adapter.request(Command::Threads), Ok(1));
    fixture.pump_until(|| !heard.borrow().is_empty());
    let [Told::Ended(Err(reason))] = &heard.take()[..] else {
        panic!("only the end is told");
    };
    assert!(reason.contains("cannot start"), "{reason}");
    let refused = adapter.request(Command::Threads).unwrap_err();
    assert!(refused.contains("closed"), "{refused}");
}

#[test]
fn a_callback_may_let_go_of_its_work_and_start_others() {
    let mut fixture = Fixture::new();
    let own = Rc::new(RefCell::new(None::<Running<u32>>));
    let count = Rc::new(Cell::new(0));
    let (held, counted, host) = (Rc::clone(&own), Rc::clone(&count), fixture.project.clone());
    let work = fixture.project.start(Count, move |_, _| {
        counted.set(counted.get() + 1);
        held.take();
        let counted = Rc::clone(&counted);
        (host.ask(Read("/b".into()), move |_, _| counted.set(10))).detach();
    });
    work.send(5);
    own.replace(Some(work));
    fixture.pump_until(|| count.get() == 10);
    fixture.pump_until_let_go();
    fixture.platform.settle(LIMIT);
    assert_eq!(count.get(), 10, "it was told nothing more");
}

#[test]
fn the_end_of_the_window_ends_all_works() {
    let mut fixture = Fixture::new();
    let work = fixture.project.start(Count, |_, _| {});
    let shutdown = fixture.platform.begin_shutdown().expect("a work runs");
    shutdown.shutdown(LIMIT).unwrap();
    assert!(has_ended(&fixture.files));
    assert!(!work.is_running() && !work.send(1));
    let late = (fixture.project).ask(Read("/a".into()), |_, _| panic!("nothing starts now"));
    assert!(!late.is_running());
    fixture.platform.settle(LIMIT);

    // The same without anyone waiting for it.
    let fixture = Fixture::new();
    let files = Arc::clone(&fixture.files);
    let host = fixture.project.clone();
    let holder = Rc::new(RefCell::new(None));
    // This holds itself through the callback, so only the window can end it.
    let itself = Rc::clone(&holder);
    let work = host.start(Count, move |_, _| drop(Rc::clone(&itself)));
    holder.replace(Some((work, host)));
    drop(fixture);
    let end = Instant::now() + LIMIT;
    while !has_ended(&files) {
        assert!(Instant::now() < end, "it goes on without a window");
        std::thread::sleep(Duration::from_millis(1));
    }
}
