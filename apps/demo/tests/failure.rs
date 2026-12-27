//! What the application writes down when a part of it fails. It is a program of its
//! own, because the log and the reports belong to a whole process.

use std::{fs, thread};

use retrowork_demo::{BUILD_INFO, own_log};

#[test]
fn a_failure_is_in_the_log_and_the_next_start_names_its_report() {
    let folder = tempfile::tempdir().unwrap();
    let start = || own_log::start(folder.path()).unwrap();
    assert_eq!(start(), None);
    let worker = thread::Builder::new().name("a worker".into());
    let ended = worker.spawn(|| panic!("no more books")).unwrap().join();
    assert!(ended.is_err());

    let log = fs::read_to_string(folder.path().join(own_log::LOG)).unwrap();
    assert!(
        log.contains(" INFO ") && log.contains("no more books"),
        "{log}"
    );
    let report = fs::read_to_string(start().unwrap()).unwrap();
    let calls = "a_failure_is_in_the_log_and_the_next_start_names_its_report";
    for part in [BUILD_INFO, "Thread: a worker", "no more books", calls] {
        assert!(report.contains(part), "{part}: {report}");
    }
    assert_eq!(start(), None);
}
