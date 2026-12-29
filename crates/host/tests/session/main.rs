//! The helper is copied through a shell, and goes on when the connection breaks.

mod computer;
mod ssh;

use std::{
    fs,
    process::Command,
    thread,
    time::{Duration, SystemTime},
};

use computer::*;
use retrowork_host::{
    Connection, RunEvent,
    line::Line,
    reach::{Helpers, Reaching, Session, Step, Unreached, Way},
    work::Told,
};

const HELPER: &str = env!("CARGO_BIN_EXE_retrowork-host-helper");

fn computer() -> Computer {
    Computer::new(HELPER, "for tests")
}

/// The names of the sessions that have files there.
fn left(computer: &Computer) -> Vec<String> {
    let folders = fs::read_dir(computer.folder.path().join("tmp")).unwrap();
    let files = (folders.flatten())
        .flat_map(|folder| fs::read_dir(folder.path()).into_iter().flatten().flatten());
    let mut names: Vec<_> = files
        .map(|file| file.path().with_extension(""))
        .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    names.sort();
    names.dedup();
    names
}

#[test]
fn a_computer_gets_the_helper_once() {
    let computer = computer();
    // What a shell says in a session of its own, and how it was reached.
    let ask = |name: &str| {
        let (reaching, steps) = computer.reach(&new(name));
        let line = Line::default();
        let connection = Connection::new(line.clone(), line.clone()).unwrap();
        let (_process, carrying) = carried(reaching.unwrap(), &line);
        let (run, told) = start(&connection, shell("echo \"$HOME\"; umask"));
        let said = output(&told);
        // The end of the window is the end of the helper.
        drop((run, connection));
        assert_eq!(carrying.join().unwrap(), Ok(()));
        assert!(line.is_finished());
        until("the helper ends", || left(&computer).is_empty());
        (said, steps)
    };
    let (first, steps) = ask("one");
    assert!(matches!(steps[..], [Step::Copies(_)]), "{steps:?}");
    let home = computer.home().display().to_string();
    assert_eq!(first.lines().next(), Some(&*home));

    // It keeps those of other versions that are still in use.
    let kept = computer.home().join(".cache/retrowork");
    for (name, days) in [("helper-old", 40), ("helper-new", 3)] {
        let file = fs::File::create(kept.join(name)).unwrap();
        let started = SystemTime::now() - Duration::from_hours(days * 24);
        file.set_modified(started).unwrap();
    }
    let (second, steps) = ask("two");
    assert_eq!(steps, []);
    // Files are not created with other permissions because the helper was copied.
    assert_eq!(first, second);
    assert_eq!(fs::read_dir(&kept).unwrap().count(), 2);
    assert!(kept.join("helper-new").exists());
}

#[test]
fn programs_go_on_while_the_connection_is_gone() {
    let computer = computer();
    let line = Line::default();
    let connection = Connection::new(line.clone(), line.clone()).unwrap();
    let (process, carrying) = carried(computer.reach(&new("one")).0.unwrap(), &line);
    let sign = computer.home().join("sign");
    let lines = format!(
        "echo before; while [ -e '{0}' ] || sleep 0.01; do [ -e '{0}' ] && break; done; echo after",
        sign.display()
    );
    let (run, told) = start(&connection, shell(&lines));
    until("it runs", || {
        matches!(told.try_recv(), Ok(Told::Event(RunEvent::Output(_))))
    });
    // The network goes away.
    process.kill();
    assert!(matches!(carrying.join().unwrap(), Err(Unreached::Away(_))));
    fs::write(sign, "").unwrap();
    thread::sleep(Duration::from_millis(100));
    assert!(told.try_recv().is_err());

    let (reaching, steps) = computer.reach(&Session::Known("one".into()));
    assert_eq!(steps, []);
    let (_process, _carrying) = carried(reaching.unwrap(), &line);
    assert_eq!(output(&told), "after\n");
    drop(run);
}

#[test]
fn programs_find_the_agent_of_the_newest_connection() {
    let mut computer = computer();
    let line = Line::default();
    let connection = Connection::new(line.clone(), line.clone()).unwrap();
    let mut connect = |agent: &str, session: &Session| {
        computer.way = computer.with_shell("/bin/sh");
        computer.way.args.push(format!("SSH_AUTH_SOCK={agent}"));
        carried(computer.reach(session).0.unwrap(), &line)
    };
    let agent = || {
        let (_run, told) = start(&connection, shell("readlink \"$SSH_AUTH_SOCK\""));
        output(&told)
    };
    let (process, carrying) = connect("/the/first", &new("one"));
    assert_eq!(agent(), "/the/first\n");
    process.kill();
    carrying.join().unwrap().unwrap_err();
    let _connected = connect("/the/second", &Session::Known("one".into()));
    assert_eq!(agent(), "/the/second\n");
}

#[test]
fn a_session_that_is_over_says_so() {
    let computer = computer();
    let (ended, _) = computer.reach(&Session::Known("never".into()));
    assert!(matches!(ended, Err(Unreached::Ended(_))));

    // A window that was killed leaves a session, which ends with the next one.
    let first = computer.reach(&new("one")).0.unwrap();
    let after = |before: &str, name: &str| Session::New {
        name: name.into(),
        before: vec![before.into()],
    };
    let second = computer.reach(&after("one", "two")).0.unwrap();
    drop(first);
    until("the first session ends", || {
        matches!(
            computer.reach(&Session::Known("one".into())).0,
            Err(Unreached::Ended(_))
        )
    });
    until("it leaves nothing", || left(&computer) == ["two"]);

    // The next one also deletes what a helper has left that was killed.
    let serving = format!("serve {}", computer.folder.path().join("tmp").display());
    let killed = Command::new("pkill").args(["-9", "-f", &serving]).status();
    assert!(killed.unwrap().success());
    drop(second);
    assert_eq!(left(&computer), ["two"]);
    let _third = computer.reach(&after("two", "three")).0.unwrap();
    assert_eq!(left(&computer), ["three"]);
}

#[test]
fn a_shell_may_print_and_fail() {
    let mut computer = computer();
    // What the login shell adds to PATH counts also when it takes all others away, and its
    // noise does not.
    let home = computer.home();
    fs::write(
        home.join(".profile"),
        "echo Welcome; PATH=/usr/bin:/of/the/profile\n",
    )
    .unwrap();
    let path = |computer: &Computer, name: &str| {
        let (reaching, steps) = computer.reach(&new(name));
        let line = Line::default();
        let connection = Connection::new(line.clone(), line.clone()).unwrap();
        let (_process, _carrying) = carried(reaching.unwrap(), &line);
        let (_run, told) = start(&connection, shell("echo \"$PATH\""));
        (output(&told), steps)
    };
    let folders = path(&computer, "one").0;
    let has = |folder: &str| folders.trim_end().split(':').any(|found| found == folder);
    assert!(has("/of/the/profile") && has("/of/the/image"), "{folders}");

    computer.way = computer.with_shell("/bin/false");
    let (path, steps) = path(&computer, "two");
    assert!(!path.contains("/of/the/profile"));
    assert!(
        steps
            .iter()
            .any(|step| matches!(step, Step::Note(note) if note.contains("PATH"))),
        "{steps:?}"
    );
}

#[test]
fn a_way_that_leads_to_no_helper_says_why() {
    let computer = computer();
    let failure = |way: Way, helpers: &Helpers| {
        let mut reaching =
            Reaching::start(&computer.place, &way, helpers, &new("one"), []).unwrap();
        reaching
            .wait(computer.place.files(), helpers, |_| {})
            .unwrap_err()
    };
    let none = Helpers::default();
    let unfit = failure(computer.way.clone(), &none);
    assert!(
        matches!(&unfit, Unreached::Unfit(why) if why.contains("has no helper for Linux")),
        "{unfit:?}"
    );

    let folder = computer.folder.path().join("helpers");
    let other = Helpers::find(computer.place.files(), &folder, "other").unwrap();
    let unfit = failure(computer.way.clone(), &other);
    assert!(
        matches!(&unfit, Unreached::Unfit(why) if why.contains("another version")),
        "{unfit:?}"
    );

    let missing = Way {
        program: "sh".into(),
        args: vec!["-c".into(), "echo no route >&2; exit 255".into()],
        takes_text: false,
    };
    assert_eq!(
        failure(missing, &computer.helpers),
        Unreached::Away("no route".into())
    );

    // Nothing was copied there yet.
    let mut computer = self::computer();
    fs::write(computer.home().join(".cache"), "no folder").unwrap();
    computer.way.args.push("TMPDIR=/no/such/folder".into());
    let unfit = failure(computer.way.clone(), &computer.helpers);
    assert!(
        matches!(&unfit, Unreached::Unfit(why)
            if why.contains("cannot be copied") && why.contains("mkdir: ")),
        "{unfit:?}"
    );
}

/// As in a container whose user is only a number.
#[test]
fn a_user_without_a_home_folder_gets_the_helper_too() {
    let mut computer = computer();
    computer.way.args.push("HOME=/no/such/folder".into());
    let line = Line::default();
    let connection = Connection::new(line.clone(), line.clone()).unwrap();
    let (reaching, steps) = computer.reach(&new("one"));
    let (_process, _carrying) = carried(reaching.unwrap(), &line);
    assert!(matches!(steps[..], [Step::Copies(_)]), "{steps:?}");
    let (_run, told) = start(&connection, shell("echo there"));
    assert_eq!(output(&told), "there\n");
    // It is there now.
    let (reaching, steps) = computer.reach(&new("two"));
    assert!(reaching.is_ok() && steps.is_empty(), "{steps:?}");

    // Nobody else can put another program there.
    let folders = fs::read_dir(computer.folder.path().join("tmp")).unwrap();
    let folder = folders.flatten().next().unwrap().path();
    let elsewhere = computer.folder.path().join("elsewhere");
    fs::rename(&folder, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &folder).unwrap();
    let (refused, _) = computer.reach(&new("three"));
    assert!(matches!(refused, Err(Unreached::Unfit(_))));
}
