//! Works run the same in this program and in a helper.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    os::unix::{ffi::OsStrExt as _, net::UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

use async_io::Async;
use retrowork_host::{
    Connection, RawPath, Route,
    files::{Files, Kind, Memory},
    place::Place,
    serve,
    work::{Link, Lost, Never, Question, Sink, Told, Work, Works},
};
use serde::{Deserialize, Serialize};

const LIMIT: Duration = Duration::from_secs(20);

/// The first line of a file, and a word that the place shares.
#[derive(Serialize, Deserialize)]
struct FirstLine(PathBuf);

impl Question for FirstLine {
    const NAME: &'static str = "first line";
    type Answer = Result<String, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let text = place.files().read_to_string(&self.0);
        let text = text.map_err(|error| error.to_string())?;
        let words: Vec<_> = place.shared::<&'static str>().copied().collect();
        Ok(format!(
            "{} {words:?}",
            text.lines().next().unwrap_or_default()
        ))
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// What a folder has, and whether that is a folder. Goes on with `below`.
#[derive(Serialize, Deserialize)]
struct Names {
    folder: PathBuf,
    below: Option<RawPath>,
}

impl Question for Names {
    const NAME: &'static str = "names";
    type Answer = Result<BTreeMap<RawPath, bool>, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let below = self.below.as_deref().unwrap_or(Path::new(""));
        let entries = place.files().read_dir(&self.folder.join(below));
        let entries = entries.map_err(|error| error.to_string())?;
        let entries =
            entries.map(|entry| entry.map(|it| (it.name.into(), it.kind == Kind::Folder)));
        entries
            .collect::<Result<_, _>>()
            .map_err(|error| error.to_string())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Adds the numbers it is sent, and tells each sum.
#[derive(Serialize, Deserialize)]
struct Sums {
    from: i64,
}

#[derive(Debug, Serialize, Deserialize)]
enum Ask {
    Add(i64),
    Finish,
}

impl Work for Sums {
    const NAME: &'static str = "sums";
    type Request = Ask;
    type Event = i64;
    type Answer = Result<String, String>;

    fn run(self, _: &Place, link: &Link<Ask, i64>) -> Self::Answer {
        let mut sum = self.from;
        for request in link.requests() {
            match request {
                Ask::Add(number) => sum += number,
                Ask::Finish => return Ok(format!("finished at {sum}")),
            }
            link.tell(sum);
        }
        Err("nobody is interested".into())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Tells large events until it is told to stop.
#[derive(Serialize, Deserialize)]
struct Flood {
    is_counted: bool,
}

static TOLD: AtomicUsize = AtomicUsize::new(0);

impl Work for Flood {
    const NAME: &'static str = "flood";
    type Request = Never;
    type Event = Vec<String>;
    type Answer = ();

    fn run(self, _: &Place, link: &Link<Never, Vec<String>>) {
        while link.tell(vec!["x".repeat(1000); 100]) {
            TOLD.fetch_add(self.is_counted.into(), Ordering::SeqCst);
        }
    }

    fn lost(_: Lost) {}
}

/// Tells two things once nobody listens any more, and whether somebody did.
#[derive(Serialize, Deserialize)]
struct Late;

impl Work for Late {
    const NAME: &'static str = "late";
    type Request = Never;
    type Event = String;
    type Answer = [bool; 2];

    fn run(self, _: &Place, link: &Link<Never, String>) -> [bool; 2] {
        let _ = link.requests().recv();
        ["all is well", "the disk is full"].map(|text| link.tell(text.into()))
    }

    fn lost(_: Lost) -> [bool; 2] {
        [true; 2]
    }

    fn unheard(told: Told<&String, &[bool; 2]>) -> Option<String> {
        match told {
            Told::Event(text) if text.contains("full") => Some(text.clone()),
            _ => None,
        }
    }
}

/// Breaks in different ways.
#[derive(Serialize, Deserialize)]
enum Broken {
    Panics,
    TellsUnreadable,
    AnswersUnreadable,
    TakesUnreadable,
}

/// Can be sent when it is empty.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Name(PathBuf);

/// A name that cannot be sent.
fn unreadable() -> Name {
    Name(OsStr::from_bytes(b"\xff").into())
}

/// A folder with a name that is no text.
fn cafe() -> &'static Path {
    Path::new(OsStr::from_bytes(b"caf\xe9"))
}

impl Work for Broken {
    const NAME: &'static str = "broken";
    type Request = Name;
    type Event = Name;
    type Answer = Result<Name, String>;

    fn run(self, _: &Place, link: &Link<Name, Name>) -> Self::Answer {
        match self {
            Self::Panics => panic!("a table is missing"),
            Self::TellsUnreadable => {
                assert!(!link.tell(unreadable()));
                assert!(link.is_over());
                Ok(Name("ignored".into()))
            }
            Self::AnswersUnreadable => Ok(unreadable()),
            Self::TakesUnreadable => {
                assert_eq!(link.requests().iter().count(), 0);
                Ok(Name("ignored".into()))
            }
        }
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

fn place() -> Place {
    let files: Files = Arc::new(Memory::new());
    files.write(Path::new("/note"), b"one\ntwo").unwrap();
    let below = Path::new("/found").join(cafe());
    files.create_dir_all(&below).unwrap();
    files.write(Path::new("/found/plain"), b"").unwrap();
    files.write(&below.join("menu"), b"").unwrap();
    let mut works = Works::default();
    works
        .add::<FirstLine>()
        .add::<Names>()
        .add::<Sums>()
        .add::<Flood>()
        .add::<Late>()
        .add::<Broken>();
    works.share("shared").share("twice");
    Place::without_programs(files, works)
}

/// Connects two ends of a socket pair with a helper on one of them.
fn helper(place: Place) -> (Connection, thread::JoinHandle<()>) {
    let (window, helper) = UnixStream::pair().unwrap();
    let serving = thread::spawn(move || {
        let input = Async::new(helper.try_clone().unwrap()).unwrap();
        let _ = serve(&place, input, Async::new(helper).unwrap());
    });
    let input = Async::new(window.try_clone().unwrap()).unwrap();
    let connection = Connection::new(input, Async::new(window).unwrap()).unwrap();
    (connection, serving)
}

/// Runs a check in this program, then with a helper.
fn both_ways(check: impl Fn(&Route)) {
    println!("in this program");
    check(&Route::Here(place()));
    println!("with a helper");
    let (connection, serving) = helper(place());
    check(&Route::Helper(connection));
    serving.join().unwrap();
}

/// All that a work told.
type Heard<W> = Receiver<Told<<W as Work>::Event, <W as Work>::Answer>>;

/// A channel with everything that a work tells.
fn listen<W: Work>() -> (Sink<W>, Heard<W>) {
    let (send, told) = mpsc::sync_channel(4);
    (Arc::new(move |event| send.send(event).is_ok()), told)
}

fn ask<Q: Question>(route: &Route, question: Q) -> Q::Answer {
    let (sink, told) = listen::<Q>();
    let _asked = route.start(question, sink).unwrap();
    match told.recv_timeout(LIMIT).unwrap() {
        Told::Ended(answer) => answer,
        Told::Event(never) => match never {},
    }
}

fn wait_until(what: &str, is_so: impl Fn() -> bool) {
    let until = Instant::now() + LIMIT;
    while !is_so() {
        assert!(Instant::now() < until, "{what}");
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_question_is_answered_from_the_files_of_the_place() {
    both_ways(|route| {
        let line = ask(route, FirstLine("/note".into()));
        assert_eq!(line.unwrap(), r#"one ["shared", "twice"]"#);
        let missing = ask(route, FirstLine("/missing".into())).unwrap_err();
        assert!(missing.contains("No such file"), "{missing}");
        assert!(route.close(LIMIT));
    });
}

#[test]
fn many_questions_at_once_are_all_answered() {
    both_ways(|route| {
        let (send, answers) = mpsc::channel();
        let ask = |_| {
            let send = send.clone();
            let sink: Sink<FirstLine> = Arc::new(move |told| send.send(told).is_ok());
            route.start(FirstLine("/note".into()), sink).unwrap()
        };
        let _asked: Vec<_> = (0..300).map(ask).collect();
        for _ in 0..300 {
            let answer = answers.recv_timeout(LIMIT).unwrap();
            assert!(matches!(answer, Told::Ended(Ok(_))), "{answer:?}");
        }
    });
}

#[test]
fn requests_and_events_keep_their_order() {
    both_ways(|route| {
        let (sink, told) = listen::<Sums>();
        let sums = route.start(Sums { from: 10 }, sink).unwrap();
        for number in 1..=200 {
            assert!(sums.send(Ask::Add(number)));
        }
        assert!(sums.send(Ask::Finish));
        let mut sum = 10;
        for number in 1..=200 {
            sum += number;
            assert_eq!(told.recv_timeout(LIMIT).unwrap(), Told::Event(sum));
        }
        let end = told.recv_timeout(LIMIT).unwrap();
        assert_eq!(end, Told::Ended(Ok("finished at 20110".into())));
        wait_until("an ended work takes no requests", || {
            !sums.send(Ask::Finish)
        });
    });
}

#[test]
fn a_work_that_waits_for_requests_ends_with_its_handle_and_with_the_route() {
    both_ways(|route| {
        let start = || {
            let (sink, told) = listen::<Sums>();
            (route.start(Sums { from: 0 }, sink).unwrap(), told)
        };
        let nobody = Told::Ended(Err("nobody is interested".into()));
        let ((dropped, told), kept) = (start(), start());
        drop(dropped);
        assert_eq!(told.recv_timeout(LIMIT).unwrap(), nobody);
        assert!(kept.0.send(Ask::Add(1)));
        assert_eq!(kept.1.recv_timeout(LIMIT).unwrap(), Told::Event(1));
        assert!(route.close(LIMIT));
        assert!(!kept.0.send(Ask::Add(1)));
        let late = start();
        for (_, told) in [kept, late] {
            assert_eq!(told.recv_timeout(LIMIT).unwrap(), nobody);
        }
    });
}

#[test]
fn a_work_waits_for_a_window_that_is_behind_and_lets_others_through() {
    both_ways(|route| {
        TOLD.store(0, Ordering::SeqCst);
        let (sink, told) = listen::<Flood>();
        let flood = route.start(Flood { is_counted: true }, sink).unwrap();
        wait_until("nothing is told", || TOLD.load(Ordering::SeqCst) >= 4);
        thread::sleep(Duration::from_millis(300));
        let waiting = TOLD.load(Ordering::SeqCst);
        // A stream holds 256 KiB, and each event has 100 KiB.
        assert!(waiting < 20, "{waiting} events were told and none taken");
        let line = ask(route, FirstLine("/note".into()));
        assert!(line.is_ok(), "{line:?}");
        for _ in 0..50 {
            assert!(matches!(told.recv_timeout(LIMIT).unwrap(), Told::Event(_)));
        }
        drop((flood, told));
        assert!(route.close(LIMIT));
    });
}

#[test]
fn a_work_ends_with_its_handle_while_its_events_are_taken_at_once() {
    both_ways(|route| {
        let taken = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&taken);
        let sink: Sink<Flood> =
            Arc::new(move |_| count.fetch_add(1, Ordering::SeqCst) < usize::MAX);
        let flood = route.start(Flood { is_counted: false }, sink).unwrap();
        wait_until("nothing is told", || taken.load(Ordering::SeqCst) > 50);
        drop(flood);
        assert!(route.close(LIMIT));
    });
}

#[test]
fn what_the_user_has_to_know_is_told_when_nobody_listens_any_more() {
    both_ways(|route| {
        let (sink, told) = listen::<Late>();
        drop(route.start(Late, sink).unwrap());
        let heard = [(); 2].map(|()| told.recv_timeout(LIMIT).unwrap());
        let known = Told::Event("the disk is full".to_owned());
        assert_eq!(heard, [known, Told::Ended([false; 2])]);
    });
}

#[test]
fn a_work_that_breaks_says_why() {
    both_ways(|route| {
        for (broken, reason) in [
            (
                Broken::Panics,
                "RetroWork made a mistake: a table is missing",
            ),
            (Broken::TellsUnreadable, "cannot exchange data: "),
            (Broken::AnswersUnreadable, "cannot exchange data: "),
            (Broken::TakesUnreadable, "cannot exchange data: "),
        ] {
            let takes = matches!(broken, Broken::TakesUnreadable);
            let (sink, told) = listen::<Broken>();
            let broken = route.start(broken, sink).unwrap();
            if takes {
                broken.send(unreadable());
            }
            let Told::Ended(Err(told)) = told.recv_timeout(LIMIT).unwrap() else {
                panic!("it gives an answer");
            };
            assert!(told.starts_with(reason), "{told}");
        }
    });
}

#[test]
fn names_that_are_no_text_travel_as_they_are() {
    both_ways(|route| {
        let names = |below: Option<RawPath>| {
            let folder = "/found".into();
            ask(route, Names { folder, below }).unwrap()
        };
        let found = names(None);
        let expected = [(cafe(), true), (Path::new("plain"), false)];
        assert!(
            found
                .iter()
                .map(|(name, is_folder)| (&**name, *is_folder))
                .eq(expected)
        );
        // A name that was told can be asked for.
        let (first, _) = found.into_iter().next().unwrap();
        assert_eq!(
            names(Some(first)),
            BTreeMap::from([(Path::new("menu").into(), false)])
        );
    });
}

#[test]
fn a_connection_can_end_while_somebody_holds_it() {
    let (connection, serving) = helper(place());
    let route = Route::Helper(connection);
    assert!(ask(&route, FirstLine("/note".into())).is_ok());
    assert!(route.close(LIMIT));
    route.end();
    serving.join().unwrap();
    let late = ask(&route, FirstLine("/note".into()));
    assert!(late.unwrap_err().contains("the helper ended"));
}

#[test]
fn a_lost_helper_ends_its_works() {
    let (window, helper) = UnixStream::pair().unwrap();
    let input = Async::new(window.try_clone().unwrap()).unwrap();
    let connection = Connection::new(input, Async::new(window).unwrap()).unwrap();
    let (sink, told) = listen::<Sums>();
    let sums = connection.start(Sums { from: 0 }, sink).unwrap();
    thread::sleep(Duration::from_millis(50));
    drop(helper);
    let Told::Ended(Err(reason)) = told.recv_timeout(LIMIT).unwrap() else {
        panic!("it gives an answer");
    };
    // Depends on whether the helper had read everything.
    let ends = [
        "the helper ended",
        "Connection reset by peer (os error 104)",
    ];
    let ends = ends.map(|end| format!("the connection is lost: {end}"));
    assert!(ends.contains(&reason), "{reason}");
    let later = ask(&Route::Helper(connection), FirstLine("/note".into()));
    assert_eq!(later.unwrap_err(), reason);
    assert!(!sums.send(Ask::Finish));
}

#[test]
fn a_helper_says_when_it_does_not_know_a_work() {
    let files: Files = Arc::new(Memory::new());
    let (connection, _serving) = helper(Place::without_programs(files, Works::default()));
    let reason = ask(&Route::Helper(connection), FirstLine("/note".into())).unwrap_err();
    assert_eq!(
        reason,
        "cannot start the work: the helper does not know `first line`"
    );
}

#[test]
#[should_panic(expected = "has the name `first line` of another work")]
fn two_works_cannot_share_a_name() {
    #[derive(Serialize, Deserialize)]
    struct Other;
    impl Question for Other {
        const NAME: &'static str = "first line";
        type Answer = ();
        fn answer(self, _: &Place) {}
        fn lost(_: Lost) {}
    }
    Works::default()
        .add::<FirstLine>()
        .add::<FirstLine>()
        .add::<Other>();
}

#[test]
fn works_wait_for_what_comes_before_all() {
    static READY: AtomicUsize = AtomicUsize::new(0);
    fn get_ready(place: &Place) {
        thread::sleep(Duration::from_millis(50));
        READY.fetch_add(1, Ordering::SeqCst);
        place.files().write(Path::new("/note"), b"ready").unwrap();
    }
    let mut works = Works::default();
    works.add::<FirstLine>().before_all(get_ready);
    let route = Route::Here(Place::without_programs(Arc::new(Memory::new()), works));
    let (sink, told) = listen::<FirstLine>();
    let asked: Vec<_> = (0..4)
        .map(|_| route.start(FirstLine("/note".into()), Arc::clone(&sink)))
        .collect();
    for _ in &asked {
        let answer = told.recv_timeout(LIMIT).unwrap();
        assert_eq!(answer, Told::Ended(Ok("ready []".to_owned())));
    }
    assert_eq!(READY.load(Ordering::SeqCst), 1);
}

#[test]
fn a_crash_before_all_works_breaks_only_the_first() {
    let mut works = Works::default();
    works
        .add::<FirstLine>()
        .before_all(|_| panic!("a journal is damaged"));
    let files: Files = Arc::new(Memory::new());
    files.write(Path::new("/note"), b"one").unwrap();
    let route = Route::Here(Place::without_programs(files, works));
    let reason = "RetroWork made a mistake: a journal is damaged";
    assert_eq!(
        ask(&route, FirstLine("/note".into())),
        Err(reason.to_owned())
    );
    assert_eq!(
        ask(&route, FirstLine("/note".into())),
        Ok("one []".to_owned())
    );
}
