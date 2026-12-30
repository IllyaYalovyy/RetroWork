//! Crash recovery of unsaved text through the platform, against real files.

mod texts;

use std::{
    fs::{self, TryLockError},
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLock, RwLockReadGuard},
    time::Duration,
};

use retrowork_host::files::{Disk, Files};
use retrowork_platform::{
    Platform, RecoveryOffer,
    document_file::SaveError,
    document_session::{ExternalChange, PendingSave},
};
use serde_json::{Value, json};
use texts::{KIND, Texts, edit, flush, open, output, session};

/// A well-formed SHA-256 digest in lowercase hex, for hand-written recovery files.
const DIGEST: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// The files of this computer.
fn files() -> Files {
    Arc::new(Disk)
}

/// Starts RetroWork with its recovery files in `state`, and waits for what it finds
/// there.
fn start(state: impl Into<PathBuf>) -> Platform {
    let mut platform = Platform::builder()
        .module(Texts(files()))
        .recovery_directory(state)
        .build();
    platform.settle(Duration::from_secs(120));
    platform
}

/// Writes a save and gives the session the result.
fn write(save: PendingSave) -> Result<(), SaveError> {
    let result = save.request().write(&files());
    let outcome = result.clone().map(drop);
    save.finish(result);
    outcome
}

/// Starting a child process copies this process's open files, including the
/// lock files of every session, until the child runs its program. A copied
/// lock file keeps its lock after the session lets go, and a loaded machine
/// can leave the child there for a long time: another test would then find a
/// finished session still alive and not offer its text. Tests that own
/// sessions share this lock; starting a child takes it exclusively.
static SESSIONS: RwLock<()> = RwLock::new(());

fn sessions() -> RwLockReadGuard<'static, ()> {
    SESSIONS.read().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `start` while no other test owns a session.
fn with_no_other_sessions<T>(start: impl FnOnce() -> T) -> T {
    let _exclusive = SESSIONS.write().unwrap_or_else(PoisonError::into_inner);
    start()
}

/// A directory with `source.txt` and a `state` directory for recovery files.
struct Fixture {
    directory: tempfile::TempDir,
    /// Held while the test owns sessions; `None` in a test that must start a
    /// child before it owns any.
    _sessions: Option<RwLockReadGuard<'static, ()>>,
}

impl Fixture {
    fn new(contents: &str) -> Self {
        Self::create(contents, Some(sessions()))
    }

    /// A fixture for a test that starts a child process before it owns any session.
    fn before_children(contents: &str) -> Self {
        Self::create(contents, None)
    }

    fn create(contents: &str, sessions: Option<RwLockReadGuard<'static, ()>>) -> Self {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("source.txt"), contents).unwrap();
        Self {
            directory,
            _sessions: sessions,
        }
    }

    fn source(&self) -> String {
        let path = self.directory.path().join("source.txt").canonicalize();
        path.unwrap().to_str().unwrap().to_owned()
    }

    fn state(&self) -> PathBuf {
        self.directory.path().join("state")
    }

    /// The recovery file of a session that wrote it without a lock.
    fn legacy(&self) -> PathBuf {
        self.state().join("recovery.json")
    }

    fn platform(&self) -> Platform {
        start(self.state())
    }

    /// Every recovery file in the state directory, in name order.
    fn files(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(self.state()) else {
            return Vec::new();
        };
        let mut files: Vec<_> = entries
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                let name = path.file_name().unwrap().to_str().unwrap();
                name.starts_with("recovery") && name.ends_with(".json")
            })
            .collect();
        files.sort();
        files
    }

    /// The documents in every recovery file, as `(resource, text)`.
    fn stored(&self) -> Vec<(String, String)> {
        self.files()
            .iter()
            .flat_map(|path| stored_in(path))
            .collect()
    }
}

/// The documents in one recovery file, as `(resource, text)`.
fn stored_in(path: &Path) -> Vec<(String, String)> {
    let file: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(file["schema"], 1);
    file["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|document| {
            (
                document["resource"].as_str().unwrap().to_owned(),
                document["text"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// Like `flush`, for snapshots of tens of MiB: unoptimized and
/// coverage-instrumented builds take seconds to escape, hash and write them.
fn flush_large(platform: &Platform) {
    platform
        .persistence()
        .unwrap()
        .flush(Duration::from_secs(120))
        .unwrap();
}

/// Puts a non-empty directory where `platform`'s own recovery file belongs,
/// before it has written one, so every write fails at its rename whatever the
/// process's privileges. Removing the returned directory lets writes succeed.
fn block_own_file(fixture: &Fixture) -> PathBuf {
    let own = fs::read_dir(fixture.state())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter_map(|path| path.to_str()?.strip_suffix(".lock").map(PathBuf::from))
        .find(|file| !file.exists())
        .expect("the session has locked a file it has not written");
    fs::create_dir(&own).unwrap();
    fs::write(own.join("obstacle"), "").unwrap();
    own
}

/// Ends a session whose text was flushed. Its file is then the same as a
/// killed process leaves; `only_abandoned_sessions_are_offered_and_live_ones_keep_their_text`
/// kills a real process.
fn terminate(platform: Platform) {
    drop(platform);
}

/// Waits until no session holds a recovery lock in the fixture's state
/// directory. A platform that is dropped while its writer is still inside a
/// write keeps its locks until that write returns, so a test that starts the
/// next session right after `terminate` must wait for the release first.
fn wait_for_locks_released(fixture: &Fixture) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let held = fs::read_dir(fixture.state())
            .into_iter()
            .flatten()
            .any(|entry| {
                let path = entry.unwrap().path();
                path.extension()
                    .is_some_and(|extension| extension == "lock")
                    && fs::File::open(&path)
                        .is_ok_and(|file| matches!(file.try_lock(), Err(TryLockError::WouldBlock)))
            });
        if !held {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "a terminated session kept its recovery locks"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Writes recovery text for `source.txt` and terminates the session.
fn interrupted_session(fixture: &Fixture, text: &str) {
    let mut platform = fixture.platform();
    let document = open(&mut platform, &fixture.source());
    edit(&mut platform, document, text);
    flush(&platform);
    terminate(platform);
    wait_for_locks_released(fixture);
}

#[test]
fn unsaved_text_is_kept_beside_the_file_until_it_is_saved() {
    let fixture = Fixture::new("original");
    let mut platform = fixture.platform();
    let document = open(&mut platform, &fixture.source());
    edit(&mut platform, document, "clean again");
    edit(&mut platform, document, "original");
    assert!(platform.persistence().is_some());
    assert!(
        fixture.files().is_empty(),
        "nothing is written before there is unsaved text"
    );

    edit(&mut platform, document, "edited");
    flush(&platform);
    assert_eq!(fixture.stored(), [(fixture.source(), "edited".to_owned())]);
    assert_eq!(fs::read_to_string(fixture.source()).unwrap(), "original");

    write(session(&platform, 0).save().unwrap()).unwrap();
    edit(&mut platform, document, "edited");
    flush(&platform);
    assert!(fixture.stored().is_empty(), "saved text needs no recovery");
    assert_eq!(fs::read_to_string(fixture.source()).unwrap(), "edited");
}

#[test]
fn a_restart_after_termination_offers_the_text_once_and_restores_identity() {
    let fixture = Fixture::new("original");
    interrupted_session(&fixture, "unsaved work");

    let mut platform = fixture.platform();
    assert!(platform.shell().documents().is_empty());
    assert_eq!(
        platform.take_recovery_offer(),
        Some(RecoveryOffer {
            documents: vec![fixture.source()]
        })
    );
    assert_eq!(platform.take_recovery_offer(), None, "offered once");
    platform.answer_recovery(true);
    assert_eq!(
        platform.shell().status(),
        "Restoring unsaved changes to 1 document"
    );
    let document = &platform.shell().documents()[0];
    assert_eq!(
        (document.kind.as_str(), document.resource.as_str()),
        (KIND, fixture.source().as_str())
    );
    let restored = session(&platform, 0);
    assert_eq!(restored.text(), "unsaved work");
    assert_eq!(restored.path().to_str().unwrap(), fixture.source());
    assert!(restored.status().dirty);
    assert_eq!(restored.status().external, None);
    assert!(output(&platform).contains(&"recovered: Restored".to_owned()));
    assert_eq!(fs::read_to_string(fixture.source()).unwrap(), "original");

    // A second answer has no effect; the restored edits are now live and kept.
    platform.answer_recovery(false);
    flush(&platform);
    assert_eq!(
        fixture.stored(),
        [(fixture.source(), "unsaved work".to_owned())]
    );
    write(restored.save().unwrap()).unwrap();
    platform.activate_document(platform.shell().documents()[0].id);
    flush(&platform);
    assert!(fixture.stored().is_empty());
    assert_eq!(
        fs::read_to_string(fixture.source()).unwrap(),
        "unsaved work"
    );
}

#[test]
fn discarding_deletes_the_text_and_leaves_the_file() {
    let fixture = Fixture::new("original");
    interrupted_session(&fixture, "unwanted");

    let mut platform = fixture.platform();
    assert!(platform.take_recovery_offer().is_some());
    platform.answer_recovery(false);
    assert_eq!(
        platform.shell().status(),
        "Discarded unsaved changes to 1 document"
    );
    flush(&platform);
    assert!(fixture.stored().is_empty());
    assert!(platform.shell().documents().is_empty());
    assert_eq!(fs::read_to_string(fixture.source()).unwrap(), "original");
    terminate(platform);
    assert_eq!(fixture.platform().take_recovery_offer(), None);
}

#[test]
fn text_for_a_file_that_changed_since_is_restored_as_a_conflict_that_save_refuses() {
    let fixture = Fixture::new("original");
    interrupted_session(&fixture, "based on original");
    fs::write(fixture.source(), "changed by another program").unwrap();

    let mut platform = fixture.platform();
    platform.answer_recovery(true);
    let restored = session(&platform, 0);
    assert_eq!(restored.text(), "based on original");
    assert_eq!(restored.status().external, Some(ExternalChange::Modified));
    assert!(output(&platform).contains(&"recovered: Stale".to_owned()));
    assert!(restored.save().err().unwrap().contains("Save As or Reload"));
    assert_eq!(
        fs::read_to_string(fixture.source()).unwrap(),
        "changed by another program"
    );

    let copy = fixture
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("copy.txt");
    write(restored.save_as(copy.clone()).unwrap()).unwrap();
    assert_eq!(restored.status().external, None);
    assert_eq!(fs::read_to_string(copy).unwrap(), "based on original");
}

#[test]
fn text_the_file_already_contains_is_dropped_without_changes() {
    let fixture = Fixture::new("original");
    interrupted_session(&fixture, "saved elsewhere");
    fs::write(fixture.source(), "saved elsewhere").unwrap();

    let mut platform = fixture.platform();
    platform.answer_recovery(true);
    assert!(!session(&platform, 0).status().dirty);
    assert!(output(&platform).contains(&"recovered: AlreadySaved".to_owned()));
    flush(&platform);
    assert!(fixture.stored().is_empty());
}

#[test]
fn text_that_cannot_be_restored_now_is_kept_for_the_next_start() {
    let fixture = Fixture::new("original");
    let pending = format!("{}.pending", fixture.source());
    fs::create_dir_all(fixture.state()).unwrap();
    let stored = json!({
        "schema": 1,
        "documents": [
            { "kind": KIND, "resource": pending, "baseline": DIGEST, "text": "waiting" },
            { "kind": "Not A Kind", "resource": "x", "baseline": DIGEST, "text": "invalid kind" },
            { "kind": "other.kind", "resource": "y", "baseline": DIGEST, "text": "no factory" },
        ]
    });
    fs::write(fixture.legacy(), stored.to_string()).unwrap();

    let mut platform = fixture.platform();
    assert_eq!(platform.take_recovery_offer().unwrap().documents.len(), 3);
    platform.answer_recovery(true);
    let failures: Vec<_> = output(&platform)
        .into_iter()
        .filter(|line| line.starts_with("Could not restore unsaved changes"))
        .collect();
    assert_eq!(failures.len(), 2, "{failures:?}");
    assert!(
        failures
            .iter()
            .all(|line| line.ends_with("kept for the next start."))
    );
    let document = open(&mut platform, &fixture.source());
    edit(&mut platform, document, "new work");
    flush(&platform);
    let mut texts: Vec<_> = fixture.stored().into_iter().map(|(_, text)| text).collect();
    texts.sort();
    assert_eq!(texts, ["invalid kind", "new work", "no factory", "waiting"]);
    assert_eq!(
        stored_in(&fixture.legacy()).len(),
        3,
        "its own file keeps the text"
    );
    terminate(platform);
    assert_eq!(
        fixture
            .platform()
            .take_recovery_offer()
            .unwrap()
            .documents
            .len(),
        4
    );
}

#[test]
fn a_corrupt_recovery_file_is_moved_aside_and_recovery_continues() {
    let fixture = Fixture::new("original");
    fs::create_dir_all(fixture.state()).unwrap();
    fs::write(fixture.legacy(), b"{ truncated").unwrap();

    let mut platform = fixture.platform();
    assert_eq!(platform.take_recovery_offer(), None);
    let moved = fixture
        .directory
        .path()
        .join("state/recovery.json.corrupt-1");
    assert_eq!(fs::read(&moved).unwrap(), b"{ truncated");
    assert!(
        output(&platform)
            .iter()
            .any(|line| line.contains("could not be read")
                && line.contains(&*moved.to_string_lossy()))
    );
    let document = open(&mut platform, &fixture.source());
    edit(&mut platform, document, "protected");
    flush(&platform);
    assert_eq!(
        fixture.stored(),
        [(fixture.source(), "protected".to_owned())]
    );
}

#[test]
fn a_newer_or_unreadable_recovery_file_is_never_written_over() {
    let fixture = Fixture::new("original");
    fs::create_dir_all(fixture.state()).unwrap();
    let newer = br#"{"schema": 2, "documents": "a layout this version cannot read"}"#;
    fs::write(fixture.legacy(), newer).unwrap();
    let mut platform = fixture.platform();
    assert_eq!(platform.take_recovery_offer(), None);
    assert!(
        output(&platform)
            .iter()
            .any(|line| line.contains("newer version"))
    );
    let document = open(&mut platform, &fixture.source());
    edit(&mut platform, document, "protected beside it");
    flush(&platform);
    drop(platform);
    assert_eq!(fs::read(fixture.legacy()).unwrap(), newer);
    let own: Vec<_> = (fixture.files().into_iter())
        .filter(|path| *path != fixture.legacy())
        .collect();
    assert_eq!(own.len(), 1);
    assert_eq!(
        stored_in(&own[0]),
        [(fixture.source(), "protected beside it".to_owned())]
    );

    fs::remove_file(fixture.legacy()).unwrap();
    fs::remove_file(&own[0]).unwrap();
    fs::create_dir(fixture.legacy()).unwrap();
    let platform = fixture.platform();
    assert!(
        output(&platform)
            .iter()
            .any(|line| line.starts_with("Could not read unsaved changes"))
    );
    drop(platform);
    assert!(fixture.legacy().is_dir());
}

#[test]
fn text_beyond_the_limit_is_reported_once_and_left_out() {
    let fixture = Fixture::new("original");
    let mut platform = fixture.platform();
    let document = open(&mut platform, &fixture.source());
    let huge = "x".repeat(retrowork_platform::recovery::MAX_RECOVERY_BYTES + 1);
    edit(&mut platform, document, &huge);
    edit(&mut platform, document, &format!("{huge}y"));
    let warnings = output(&platform)
        .into_iter()
        .filter(|line| line.contains("crash-recovery limit"))
        .count();
    assert_eq!(warnings, 1);
    assert!(fixture.files().is_empty());
    edit(&mut platform, document, "small again");
    flush(&platform);
    assert_eq!(
        fixture.stored(),
        [(fixture.source(), "small again".to_owned())]
    );
}

#[test]
fn write_failures_are_reported_and_editing_continues() {
    let fixture = Fixture::new("original");
    let mut platform = fixture.platform();
    let document = open(&mut platform, &fixture.source());
    let own = block_own_file(&fixture);
    edit(&mut platform, document, "edited");
    let error = platform
        .persistence()
        .unwrap()
        .flush(Duration::from_secs(5))
        .unwrap_err();
    edit(&mut platform, document, "edited more");
    fs::remove_dir_all(&own).unwrap();
    assert!(error.contains("previous file is unchanged"), "{error}");
    assert!(
        output(&platform)
            .iter()
            .any(|line| line.starts_with("Could not keep unsaved changes for crash recovery"))
    );
    assert_eq!(session(&platform, 0).text(), "edited more");
    flush(&platform);
    assert_eq!(
        fixture.stored(),
        [(fixture.source(), "edited more".to_owned())]
    );
}

#[test]
fn text_a_document_rejects_is_kept_beside_its_newer_edits() {
    let fixture = Fixture::new("original");
    interrupted_session(&fixture, "older work");

    let mut platform = fixture.platform();
    let document = open(&mut platform, &fixture.source());
    edit(&mut platform, document, "newer work");
    platform.answer_recovery(true);
    assert!(output(&platform).iter().any(|line| {
        line.contains("already has unsaved edits") && line.ends_with("kept for the next start.")
    }));
    assert_eq!(session(&platform, 0).text(), "newer work");
    flush(&platform);
    let texts: Vec<_> = fixture.stored().into_iter().map(|(_, text)| text).collect();
    assert_eq!(texts, ["older work", "newer work"]);
}

#[test]
fn control_characters_that_json_escapes_sixfold_survive_a_restart() {
    let fixture = Fixture::new("original");
    let other = fixture.directory.path().join("other.txt");
    fs::write(&other, "other original").unwrap();
    let other = other.canonicalize().unwrap().to_str().unwrap().to_owned();
    // 12 MiB of U+0001 across two documents: about 72 MiB once escaped.
    let half = "\u{1}".repeat(6 * 1024 * 1024);
    let texts = [format!("{half}a"), format!("{half}b")];
    let resources = [fixture.source(), other];
    {
        let mut platform = fixture.platform();
        for (resource, text) in resources.iter().zip(&texts) {
            let document = open(&mut platform, resource);
            edit(&mut platform, document, text);
        }
        flush_large(&platform);
        terminate(platform);
    }
    let [file] = &fixture.files()[..] else {
        panic!("one session file");
    };
    let written = fs::metadata(file).unwrap().len();
    assert!(
        written > 72 * 1024 * 1024,
        "the text was escaped: {written}"
    );

    let mut platform = fixture.platform();
    assert_eq!(platform.take_recovery_offer().unwrap().documents, resources);
    platform.answer_recovery(true);
    for (index, (resource, text)) in resources.iter().zip(&texts).enumerate() {
        let document = &platform.shell().documents()[index];
        assert_eq!(
            (document.kind.as_str(), document.resource.as_str()),
            (KIND, resource.as_str())
        );
        let restored = session(&platform, index);
        assert!(restored.text() == text.as_str(), "document {index} text");
        assert_eq!(restored.path().to_str().unwrap(), resource);
        assert!(restored.status().dirty);
    }
    assert_eq!(fs::read_to_string(&resources[0]).unwrap(), "original");
    assert_eq!(fs::read_to_string(&resources[1]).unwrap(), "other original");
}

#[test]
fn a_stored_file_over_the_text_limit_is_set_aside_unread() {
    let fixture = Fixture::new("original");
    fs::create_dir_all(fixture.state()).unwrap();
    let text = "x".repeat(retrowork_platform::recovery::MAX_RECOVERY_BYTES);
    let stored = json!({
        "schema": 1,
        "documents": [{ "kind": KIND, "resource": fixture.source(), "baseline": DIGEST, "text": text }]
    })
    .to_string();
    fs::write(fixture.legacy(), &stored).unwrap();

    let mut platform = fixture.platform();
    assert_eq!(platform.take_recovery_offer(), None);
    assert!(
        output(&platform)
            .iter()
            .any(|line| line.contains("holds more than the 32 MiB recovery limit"))
    );
    let moved = fixture
        .directory
        .path()
        .join("state/recovery.json.corrupt-1");
    assert!(fs::read(&moved).unwrap() == stored.as_bytes());
    assert!(!fixture.legacy().exists());
    assert_eq!(fs::read_to_string(fixture.source()).unwrap(), "original");
}

#[test]
fn a_stale_restore_stays_a_conflict_after_another_interruption() {
    let fixture = Fixture::new("original");
    interrupted_session(&fixture, "based on original");
    fs::write(fixture.source(), "changed by another program").unwrap();
    {
        let mut platform = fixture.platform();
        platform.answer_recovery(true);
        assert!(output(&platform).contains(&"recovered: Stale".to_owned()));
        let document = platform.shell().documents()[0].id;
        edit(&mut platform, document, "based on original, edited again");
        flush(&platform);
        terminate(platform);
    }
    wait_for_locks_released(&fixture);

    let mut platform = fixture.platform();
    platform.answer_recovery(true);
    assert!(output(&platform).contains(&"recovered: Stale".to_owned()));
    let restored = session(&platform, 0);
    assert_eq!(restored.text(), "based on original, edited again");
    assert_eq!(restored.path().to_str().unwrap(), fixture.source());
    assert_eq!(restored.status().external, Some(ExternalChange::Modified));
    assert!(restored.save().err().unwrap().contains("Save As or Reload"));
    assert_eq!(
        fs::read_to_string(fixture.source()).unwrap(),
        "changed by another program"
    );
}

/// Names the state directory a child process of this test binary works in.
const CHILD_STATE: &str = "RETROWORK_RECOVERY_TEST_STATE";
/// Names the file a child process edits.
const CHILD_SOURCE: &str = "RETROWORK_RECOVERY_TEST_SOURCE";

/// Starts this test binary again to run only the test `name`, with `wrap`
/// around it and the fixture's state directory and `source` in the child
/// environment, which makes that test run its child side.
fn child(fixture: &Fixture, source: &str, name: &str, wrap: &[&str]) -> std::process::Command {
    let binary = std::env::current_exe().unwrap();
    let mut command = std::process::Command::new(wrap.first().copied().unwrap_or("env"));
    command
        .args(wrap.iter().skip(1))
        .arg(binary)
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CHILD_STATE, fixture.state())
        .env(CHILD_SOURCE, source);
    command
}

/// The state directory and file a parent test handed this process, when it
/// runs as that test's child.
fn child_side() -> Option<(PathBuf, String)> {
    let state = std::env::var_os(CHILD_STATE)?;
    Some((PathBuf::from(state), std::env::var(CHILD_SOURCE).unwrap()))
}

/// A live session with unsaved text that announces itself on stdout and
/// waits until it is killed.
fn live_session(state: &Path, source: &str) {
    let mut platform = start(state);
    let document = open(&mut platform, source);
    edit(&mut platform, document, "child work");
    flush(&platform);
    println!("live session ready");
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
}

#[test]
fn only_abandoned_sessions_are_offered_and_live_ones_keep_their_text() {
    use std::io::BufRead as _;
    if let Some((state, source)) = child_side() {
        return live_session(&state, &source);
    }
    let fixture = Fixture::before_children("original");
    let other = fixture.directory.path().join("other.txt");
    fs::write(&other, "other original").unwrap();
    let other = other.canonicalize().unwrap().to_str().unwrap().to_owned();
    let mut process = with_no_other_sessions(|| {
        child(
            &fixture,
            &fixture.source(),
            "only_abandoned_sessions_are_offered_and_live_ones_keep_their_text",
            &[],
        )
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap()
    });
    let _sessions = sessions();
    let ready = std::io::BufReader::new(process.stdout.take().unwrap())
        .lines()
        .map(Result::unwrap)
        .any(|line| line.ends_with("live session ready"));
    assert!(ready, "the child session started");

    let mut live = fixture.platform();
    assert_eq!(
        live.take_recovery_offer(),
        None,
        "a live session is not offered"
    );
    let document = open(&mut live, &other);
    edit(&mut live, document, "parent work");
    flush(&live);
    let mut stored = fixture.stored();
    stored.sort();
    let mut expected = [
        (fixture.source(), "child work".to_owned()),
        (other.clone(), "parent work".to_owned()),
    ];
    expected.sort();
    assert_eq!(stored, expected);
    let mut bystander = fixture.platform();
    assert_eq!(bystander.take_recovery_offer(), None);
    drop(bystander);

    process.kill().unwrap();
    process.wait().unwrap();
    let mut successor = fixture.platform();
    assert_eq!(
        successor.take_recovery_offer(),
        Some(RecoveryOffer {
            documents: vec![fixture.source()]
        }),
        "only the killed session is offered"
    );
    successor.answer_recovery(false);
    flush(&successor);
    assert_eq!(fixture.stored(), [(other, "parent work".to_owned())]);
    assert_eq!(session(&live, 0).text(), "parent work");
    drop(successor);
    drop(live);
}

/// Run with umask 022: checks that the session's file and its lock are
/// owner-only when created and replaced, then says so on stdout.
fn check_recovery_file_modes(state: &Path, source: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let mut platform = start(state);
    let document = open(&mut platform, source);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    for text in ["created", "replaced"] {
        edit(&mut platform, document, text);
        flush(&platform);
        let files: Vec<_> = fs::read_dir(state)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(files.len(), 2, "{files:?}");
        for file in &files {
            assert_eq!(mode(file), 0o600, "{} after {text}", file.display());
        }
    }
    println!("owner-only modes checked");
}

#[test]
fn recovery_files_are_owner_only_under_umask_022() {
    if let Some((state, source)) = child_side() {
        return check_recovery_file_modes(&state, &source);
    }
    let fixture = Fixture::before_children("original");
    let output = with_no_other_sessions(|| {
        child(
            &fixture,
            &fixture.source(),
            "recovery_files_are_owner_only_under_umask_022",
            &["/bin/sh", "-c", "umask 022 && exec \"$0\" \"$@\""],
        )
        .output()
        .unwrap()
    });
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("owner-only modes checked"), "{stdout}");
}

#[test]
fn two_interrupted_sessions_over_the_limit_together_stay_recoverable() {
    let fixture = Fixture::new("original");
    let other = fixture.directory.path().join("other.txt");
    fs::write(&other, "other original").unwrap();
    let other = other.canonicalize().unwrap().to_str().unwrap().to_owned();
    let first = "a".repeat(20 << 20);
    let second = "b".repeat(20 << 20);
    let within_limits = |fixture: &Fixture| {
        for file in fixture.files() {
            let text: usize = stored_in(&file).iter().map(|(_, text)| text.len()).sum();
            assert!(
                text <= retrowork_platform::recovery::MAX_RECOVERY_BYTES,
                "{file:?}"
            );
        }
        let names: Vec<_> = fs::read_dir(fixture.state())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(
            !names.iter().any(|name| name.contains("corrupt")),
            "{names:?}"
        );
    };
    let texts = |fixture: &Fixture| {
        let mut texts: Vec<_> = fixture.stored();
        texts.sort();
        texts
    };
    // Each of two sessions leaves 20 MiB; the second adopts the first unanswered.
    for (resource, text) in [(fixture.source(), &first), (other.clone(), &second)] {
        let mut platform = fixture.platform();
        let document = open(&mut platform, &resource);
        edit(&mut platform, document, text);
        flush_large(&platform);
        terminate(platform);
    }
    let mut expected = vec![
        (fixture.source(), first.clone()),
        (other.clone(), second.clone()),
    ];
    expected.sort();
    assert!(texts(&fixture) == expected);
    within_limits(&fixture);

    // A session that offers both and is interrupted before the answer.
    let mut interrupted = fixture.platform();
    assert_eq!(
        interrupted.take_recovery_offer().unwrap().documents.len(),
        2
    );
    terminate(interrupted);
    assert!(texts(&fixture) == expected);
    within_limits(&fixture);

    let mut platform = fixture.platform();
    let mut offered = platform.take_recovery_offer().unwrap().documents;
    offered.sort();
    let resources: Vec<_> = expected
        .iter()
        .map(|(resource, _)| resource.clone())
        .collect();
    assert_eq!(offered, resources);
    platform.answer_recovery(true);
    for (resource, text) in &expected {
        let document = (platform.shell().documents().iter())
            .position(|document| &document.resource == resource)
            .unwrap();
        let restored = session(&platform, document);
        assert!(restored.text() == text.as_str(), "{resource}");
        assert_eq!(restored.path().to_str().unwrap(), resource);
    }
    platform
        .persistence()
        .unwrap()
        .flush(Duration::from_secs(60))
        .unwrap();
    // Only one restored document fits this session's file; the other keeps
    // its original copy.
    assert!(texts(&fixture) == expected);
    within_limits(&fixture);
    assert!(
        output(&platform)
            .iter()
            .any(|line| line.contains("crash-recovery limit"))
    );
    terminate(platform);
    assert_eq!(
        fixture
            .platform()
            .take_recovery_offer()
            .unwrap()
            .documents
            .len(),
        2
    );
    assert_eq!(fs::read_to_string(fixture.source()).unwrap(), "original");
    assert_eq!(fs::read_to_string(&other).unwrap(), "other original");

    // A session leaves another version of the first file without answering.
    let rejected = "a version the restore rejects";
    {
        let mut platform = fixture.platform();
        let document = open(&mut platform, &fixture.source());
        edit(&mut platform, document, rejected);
        flush(&platform);
        terminate(platform);
    }
    let mut platform = fixture.platform();
    let offered = platform.take_recovery_offer().unwrap().documents;
    assert_eq!(offered, [other.clone(), fixture.source(), fixture.source()]);
    platform.answer_recovery(true);
    assert!(
        output(&platform)
            .iter()
            .any(|line| line.contains("already has unsaved edits")),
        "the second version of the first file is rejected"
    );
    // The first file's restored edits do not fit beside the other's; the user
    // closes that document and confirms discarding them.
    let excluded = (platform.shell().documents().iter())
        .find(|document| document.resource == fixture.source())
        .unwrap()
        .id;
    assert!(session(&platform, 1).text() == first.as_str());
    platform.close_document(excluded);
    let request = platform.shell_mut().take_confirmation().unwrap();
    platform.answer_confirmation(&request, true);
    assert!(platform.shell().document(excluded).is_none());
    platform
        .persistence()
        .unwrap()
        .flush(Duration::from_secs(60))
        .unwrap();
    within_limits(&fixture);
    terminate(platform);

    let mut kept = vec![
        (other.clone(), second.clone()),
        (fixture.source(), rejected.to_owned()),
    ];
    kept.sort();
    assert!(texts(&fixture) == kept, "the discarded version is gone");
    let mut offered = fixture.platform().take_recovery_offer().unwrap().documents;
    offered.sort();
    let mut resources = vec![other.clone(), fixture.source()];
    resources.sort();
    assert_eq!(offered, resources);
    assert_eq!(fs::read_to_string(fixture.source()).unwrap(), "original");
    assert_eq!(fs::read_to_string(&other).unwrap(), "other original");
}

#[test]
fn files_that_only_resemble_recovery_files_are_left_alone() {
    let fixture = Fixture::new("original");
    fs::create_dir_all(fixture.state()).unwrap();
    let stored = |text: &str| {
        json!({
            "schema": 1,
            "documents": [{ "kind": KIND, "resource": fixture.source(), "baseline": DIGEST, "text": text }]
        })
        .to_string()
    };
    fs::write(fixture.legacy(), stored("legacy")).unwrap();
    fs::write(
        fixture.state().join("recovery-12-34.json"),
        stored("generated"),
    )
    .unwrap();
    let unrelated: [(&str, &[u8]); 6] = [
        ("recovery-notes.json", br#"{"schema":1}"#),
        ("recovery-notes.json.lock", b"notes lock"),
        ("recovery-1-x.json", br#"{"schema":1}"#),
        ("recovery-1-x.json.lock", b""),
        ("recoveryfoo.json", b"not json"),
        ("notes.json", br#"{"schema":1}"#),
    ];
    for (name, bytes) in unrelated {
        fs::write(fixture.state().join(name), bytes).unwrap();
    }

    let mut platform = fixture.platform();
    let mut offered = platform.take_recovery_offer().unwrap().documents;
    offered.dedup();
    assert_eq!(offered, [fixture.source()]);
    assert_eq!(
        platform.shell().output().lines().len(),
        0,
        "nothing else was read"
    );
    platform.answer_recovery(false);
    flush(&platform);
    terminate(platform);
    let platform = fixture.platform();
    assert_eq!(output(&platform), Vec::<String>::new());
    terminate(platform);

    assert!(!fixture.legacy().exists());
    assert!(!fixture.state().join("recovery-12-34.json").exists());
    for (name, bytes) in unrelated {
        assert_eq!(
            fs::read(fixture.state().join(name)).unwrap(),
            bytes,
            "{name}"
        );
    }
}

#[test]
fn restored_text_keeps_its_original_copy_until_a_written_snapshot_holds_it() {
    let fixture = Fixture::new("original");
    interrupted_session(&fixture, "recovered text");
    let adopted = fixture.files().pop().unwrap();
    let mut platform = fixture.platform();
    let own = block_own_file(&fixture);
    platform.answer_recovery(true);
    assert_eq!(session(&platform, 0).text(), "recovered text");
    let persistence = platform.persistence().unwrap();
    let timeout = Duration::from_secs(60);
    assert!(
        persistence
            .flush(timeout)
            .unwrap_err()
            .contains("the previous file is unchanged")
    );
    // The restored edits outgrow the limit before any snapshot with them is written.
    let document = platform.shell().documents()[0].id;
    let huge = "x".repeat(retrowork_platform::recovery::MAX_RECOVERY_BYTES);
    edit(&mut platform, document, &huge);
    // A retry that already picked up the restored text could still publish it.
    // Keep the obstacle in place until flush observes the oversized revision fail.
    assert!(
        persistence
            .flush(timeout)
            .unwrap_err()
            .contains("the previous file is unchanged")
    );
    assert_eq!(
        stored_in(&adopted),
        [(fixture.source(), "recovered text".to_owned())]
    );
    fs::remove_dir_all(&own).unwrap();
    persistence.flush(timeout).unwrap();
    assert!(stored_in(&own).is_empty());
    assert!(
        output(&platform)
            .iter()
            .any(|line| line.contains("crash-recovery limit"))
    );
    terminate(platform);
    wait_for_locks_released(&fixture);

    assert_eq!(
        fixture.stored(),
        [(fixture.source(), "recovered text".to_owned())]
    );
    let mut platform = fixture.platform();
    assert_eq!(
        platform.take_recovery_offer().unwrap().documents,
        [fixture.source()]
    );
    platform.answer_recovery(true);
    let restored = session(&platform, 0);
    assert_eq!(restored.text(), "recovered text");
    assert_eq!(restored.path().to_str().unwrap(), fixture.source());
    assert_eq!(fs::read_to_string(fixture.source()).unwrap(), "original");
    platform.persistence().unwrap().flush(timeout).unwrap();
    assert!(!adopted.exists());
    assert_eq!(
        fixture.stored(),
        [(fixture.source(), "recovered text".to_owned())]
    );
}

#[test]
fn a_baseline_that_is_not_a_digest_sets_the_file_aside_and_new_edits_stay_recoverable() {
    let fixture = Fixture::new("original");
    fs::create_dir_all(fixture.state()).unwrap();
    // Fits the aggregate limit, but no writer of this version produces it.
    let stored = json!({
        "schema": 1,
        "documents": [{
            "kind": KIND,
            "resource": fixture.source(),
            "baseline": "a".repeat(1 << 20),
            "text": "older text",
        }]
    })
    .to_string();
    fs::write(fixture.legacy(), &stored).unwrap();

    let mut platform = fixture.platform();
    assert_eq!(platform.take_recovery_offer(), None);
    assert!(
        output(&platform)
            .iter()
            .any(|line| line.contains("a baseline is not a SHA-256 digest"))
    );
    let moved = fixture.state().join("recovery.json.corrupt-1");
    assert!(fs::read(&moved).unwrap() == stored.as_bytes());
    let document = open(&mut platform, &fixture.source());
    edit(&mut platform, document, "valid edit");
    flush(&platform);
    terminate(platform);

    for file in fixture.files() {
        let written = fs::read(&file).unwrap();
        let parsed: Value = serde_json::from_slice(&written).unwrap();
        for document in parsed["documents"].as_array().unwrap() {
            assert_eq!(document["baseline"].as_str().unwrap().len(), 64, "{file:?}");
        }
    }
    let mut platform = fixture.platform();
    assert_eq!(
        platform.take_recovery_offer().unwrap().documents,
        [fixture.source()]
    );
    platform.answer_recovery(true);
    assert_eq!(session(&platform, 0).text(), "valid edit");
    assert!(fs::read(&moved).unwrap() == stored.as_bytes());
    assert_eq!(fs::read_to_string(fixture.source()).unwrap(), "original");
}
