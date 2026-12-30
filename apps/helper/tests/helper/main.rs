//! The helper as a window uses it.

#[path = "../../../../crates/host/tests/session/computer.rs"]
#[allow(dead_code, reason = "the tests of the host crate use the rest")]
mod computer;
mod container;
#[allow(dead_code, reason = "the build script uses the rest")]
mod sources;
mod window;

use std::{collections::BTreeSet, fs};

use computer::*;
use retrowork_host::{Connection, line::Line, work::Told};
use retrowork_platform::document_file::CreateFile;

/// Another computer that gets the helper of this window.
fn computer() -> Computer {
    let program = env!("CARGO_BIN_EXE_retrowork-helper");
    Computer::new(program, env!("RETROWORK_SOURCES"))
}

#[test]
fn a_window_gets_its_helper() {
    let computer = computer();
    let line = Line::default();
    let connection = Connection::new(line.clone(), line.clone()).unwrap();
    let (_process, _carrying) = carried(computer.reach(&new("one")).0.unwrap(), &line);
    let note = computer.home().join("note");
    let work = CreateFile {
        path: note.clone(),
        text: "for the window".into(),
    };
    let (_asked, told) = start(&connection, work);
    let Told::Ended(written) = told.recv_timeout(LIMIT).unwrap();
    written.unwrap();
    assert_eq!(fs::read_to_string(note).unwrap(), "for the window");
}

#[test]
fn the_helper_knows_all_works_of_the_window() {
    let folder = tempfile::tempdir().unwrap();
    let platform = retrowork_demo::build_platform(&retrowork_demo::Options {
        state_dir: Some(folder.path().into()),
        samples: true,
        ..retrowork_demo::Options::default()
    });
    let known: BTreeSet<_> = retrowork_helper::works(folder.path()).names().collect();
    let missing: Vec<_> = platform
        .names_of_works()
        .filter(|name| !known.contains(name))
        .collect();
    // These only reach what belongs to the user of the window.
    assert_eq!(
        missing,
        [
            "delete a container",
            "find other computers",
            "lend the agent",
            "open another window",
            "read the log of the application",
            "stand for a port",
            "stay connected",
        ]
    );
}
