//! Editing and save lifetimes against real files, without an editor toolkit.

use retrowork_platform::{
    Severity, TextPoint, Tone,
    document_file::{Disk, DocumentFile},
    document_session::{
        Diagnostic, DiagnosticDetails, DocumentSession, ExternalChange, Fix, FixPart, Observed,
        RecoveryOutcome, SourceEdit,
    },
    recovery::RecoveredText,
};
use ropey::Rope;
use std::{
    fs,
    sync::{Arc, atomic::Ordering},
};

fn session() -> (tempfile::TempDir, DocumentSession) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.rs");
    fs::write(&path, "original\r\n🦀").unwrap();
    let session = DocumentSession::new(DocumentFile::open(path, 128).unwrap());
    (directory, session)
}

#[test]
fn snapshots_share_the_session_and_undo_returns_to_the_saved_baseline() {
    let (_directory, session) = session();
    let original = session.text();
    let other_view = session.clone();
    assert_eq!(session, other_view);
    assert!(session.can_close().is_ok());
    assert!(session.save().is_err());
    session.edit(Rope::from("edited"));
    assert!(other_view.status().dirty);
    assert_eq!(other_view.text(), "edited");
    assert_eq!(original, "original\r\n🦀");
    assert!(
        session
            .can_close()
            .unwrap_err()
            .to_string()
            .contains("Unsaved")
    );
    session.edit(original);
    assert!(!session.status().dirty);
    assert!(session.can_close().is_ok());
    let (_, separate) = self::session();
    assert_ne!(session, separate);
}

#[test]
fn replacing_text_needs_the_current_revision_and_ignores_the_editor_echo() {
    let (_directory, session) = session();
    let revision = session.revision();
    session
        .replace(revision, Rope::from("replaced"), Some(TextPoint::new(1, 4)))
        .unwrap();
    assert_eq!(session.text(), "replaced");
    assert_eq!(session.replacement_cursor(), Some(TextPoint::new(1, 4)));
    assert_eq!(session.replacements(), 1);
    assert!(session.status().dirty);
    let after = session.revision();
    assert_ne!(after, revision);

    // The editor reports the replacement it applied; that is not an edit.
    session.edit(Rope::from("replaced"));
    assert_eq!(session.revision(), after);

    // An out-of-date revision, or text that is already there, changes nothing.
    assert!(session.replace(revision, Rope::from("late"), None).is_err());
    let late = session.replace_selecting(revision, Rope::from("late"), 0..1);
    assert!(late.is_err() && session.replacement_blanks().is_empty());
    assert_eq!(session.text(), "replaced");
    session
        .replace(after, Rope::from("replaced"), None)
        .unwrap();
    assert_eq!((session.revision(), session.replacements()), (after, 1));
}

#[test]
fn saving_an_older_snapshot_does_not_erase_new_edits() {
    let (directory, session) = session();
    session.edit(Rope::from("first edit"));
    let task = session.save().unwrap();
    assert!(session.status().saving);
    assert!(session.save().is_err());
    assert!(
        session
            .can_close()
            .unwrap_err()
            .to_string()
            .contains("running")
    );
    session.edit(Rope::from("later edit"));
    std::thread::spawn(move || task.run()).join().unwrap();
    assert_eq!(
        fs::read_to_string(directory.path().join("source.rs")).unwrap(),
        "first edit"
    );
    assert!(session.status().dirty);
    assert!(!session.status().saving);
    assert_eq!(session.text(), "later edit");
    session.save().unwrap().run();
    assert!(!session.status().dirty);
    assert!(session.can_close().is_ok());
    session.edit(Rope::from("first edit"));
    assert!(session.status().dirty);
    session.edit(Rope::from("later edit"));
    assert!(!session.status().dirty);
}

#[test]
fn failed_save_keeps_edits_and_reports_conflicts_without_overwriting_disk() {
    let (directory, session) = session();
    let path = directory.path().join("source.rs");
    session.edit(Rope::from("mine"));
    fs::write(&path, "external").unwrap();
    session.save().unwrap().run();
    assert_eq!(fs::read_to_string(&path).unwrap(), "external");
    let status = session.status();
    assert!(status.error.unwrap().contains("changed on disk"));
    assert!(status.dirty && !status.saving);
    assert_eq!(session.text(), "mine");
    assert!(session.can_close().is_err());
}

#[test]
fn unadmitted_work_can_be_retried_and_abandoned_sessions_do_not_write() {
    let (directory, session) = session();
    session.edit(Rope::from("mine"));
    drop(session.save().unwrap());
    assert!(session.status().error.unwrap().contains("cancelled"));
    assert!(!session.status().saving);
    session.save().unwrap().run();
    assert_eq!(session.status().error, None);
    let path = directory.path().join("source.rs");
    assert_eq!(fs::read_to_string(&path).unwrap(), "mine");
    session.edit(Rope::from("abandoned"));
    let task = session.save().unwrap();
    drop(session);
    task.run();
    assert_eq!(fs::read_to_string(path).unwrap(), "mine");
}

#[test]
fn oversized_edits_remain_available_after_a_save_failure() {
    let (directory, session) = session();
    session.edit(Rope::from("x".repeat(129)));
    session.save().unwrap().run();
    assert!(session.status().dirty);
    assert!(session.status().error.unwrap().contains("larger than"));
    assert_eq!(session.text().len(), 129);
    assert_eq!(
        fs::read_to_string(directory.path().join("source.rs")).unwrap(),
        "original\r\n🦀"
    );
}

#[test]
fn save_as_keeps_later_edits_and_delivers_identity_only_when_completion_is_released() {
    let (directory, session) = session();
    let original = session.path();
    let copy = directory.path().join("copy.rs");
    let task = session.save_as(copy.clone()).unwrap();
    session.edit(Rope::from("later"));
    let completed = std::thread::spawn(move || task.run()).join().unwrap();
    assert!(completed.succeeded());
    assert!(session.status().saving);
    assert_eq!(session.path(), original);
    assert!(session.can_close().is_err());
    drop(completed);
    assert_eq!(session.path(), copy);
    assert!(session.status().dirty);
    assert_eq!(session.text(), "later");
    session.save().unwrap().run();
    assert_eq!(std::fs::read_to_string(copy).unwrap(), "later");
    assert_eq!(std::fs::read_to_string(original).unwrap(), "original\r\n🦀");
}

#[test]
fn overwriting_moves_the_session_only_when_the_target_is_unchanged() {
    use retrowork_platform::document_file::Destination;
    let (directory, session) = session();
    let original = session.path();
    let target = directory.path().join("target.rs");
    let replacement = || match Destination::inspect(&target) {
        Ok(Destination::Existing(replacement)) => replacement,
        other => panic!("{other:?}"),
    };

    fs::write(&target, "theirs").unwrap();
    let stale = replacement();
    fs::write(&target, "changed").unwrap();
    session.edit("mine".into());
    let completed = session.overwrite(stale).unwrap().run();
    assert!(
        completed
            .error()
            .unwrap()
            .contains("nothing was overwritten")
    );
    drop(completed);
    assert!(session.status().error.is_some());
    assert!(session.status().dirty);
    assert_eq!(session.path(), original);
    assert_eq!(fs::read_to_string(&target).unwrap(), "changed");

    session.overwrite(replacement()).unwrap().run();
    assert_eq!(session.status().error, None);
    assert!(!session.status().dirty);
    assert_eq!(session.path(), target.canonicalize().unwrap());
    assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
    assert_eq!(fs::read_to_string(original).unwrap(), "original\r\n🦀");
}

#[test]
fn reload_advances_the_baseline_but_rejects_stale_reads_and_overlapping_writes() {
    let (directory, session) = session();
    let path = directory.path().join("source.rs");
    session.edit("mine".into());
    let revision = session.revision();
    fs::write(&path, "external").unwrap();
    session.edit("newer".into());
    assert!(
        session
            .reload(DocumentFile::open(&path, 128).unwrap(), revision)
            .is_err()
    );
    assert_eq!(session.text(), "newer");
    assert!(session.status().dirty);
    let revision = session.revision();
    let task = session.save().unwrap();
    assert!(
        session
            .reload(DocumentFile::open(&path, 128).unwrap(), revision)
            .is_err()
    );
    drop(task);
    let other = directory.path().join("other.rs");
    fs::write(&other, "other").unwrap();
    assert!(
        session
            .reload(DocumentFile::open(&other, 128).unwrap(), revision)
            .is_err()
    );
    let permissions = fs::metadata(&path).unwrap().permissions();
    let mut readonly = permissions.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly).unwrap();
    assert!(
        session
            .reload(DocumentFile::open(&path, 128).unwrap(), revision)
            .is_err()
    );
    fs::set_permissions(&path, permissions).unwrap();
    session
        .reload(DocumentFile::open(&path, 128).unwrap(), revision)
        .unwrap();
    assert_eq!(session.text(), "external");
    assert!(!session.status().dirty);
    assert_eq!(session.status().error, None);
    assert!(session.revision() > revision);
    session.edit("after reload".into());
    session.save().unwrap().run();
    assert_eq!(session.status().error, None);
    assert_eq!(fs::read_to_string(path).unwrap(), "after reload");
}

/// Looks at the file as a worker would, with the baseline counter read first.
fn look(session: &DocumentSession) -> (Disk, u64) {
    let baseline = session.baseline().load(Ordering::Acquire);
    let path = session.path();
    (Disk::read(&path, 128), baseline)
}

fn observe(session: &DocumentSession) -> Observed {
    let (disk, baseline) = look(session);
    session.observe(disk, baseline)
}

#[cfg(any(unix, windows))]
#[test]
fn file_identity_follows_replacement_observation_and_save_as() {
    use retrowork_platform::document_file::FileIdentity;

    let (directory, session) = session();
    let path = session.path();
    let initial = session.file_identity().unwrap();

    session.edit("saved".into());
    let task = session.save().unwrap();
    assert_eq!(session.file_identity(), Some(initial));
    task.run();
    let saved = session.file_identity().unwrap();
    assert_eq!(Some(saved), FileIdentity::at(&path));
    assert_ne!(saved, initial);

    let incoming = directory.path().join("incoming.rs");
    fs::write(&incoming, "saved").unwrap();
    let observed = FileIdentity::at(&incoming).unwrap();
    tempfile::TempPath::try_from_path(incoming)
        .unwrap()
        .persist(&path)
        .unwrap();
    assert_eq!(observe(&session), Observed::Unchanged);
    assert_eq!(session.file_identity(), Some(observed));
    assert_ne!(observed, saved);

    let destination = directory.path().join("destination.rs");
    fs::write(&destination, "theirs").unwrap();
    let old_destination = FileIdentity::at(&destination).unwrap();
    let retrowork_platform::document_file::Destination::Existing(target) =
        retrowork_platform::document_file::Destination::inspect(&destination).unwrap()
    else {
        panic!("expected an existing file");
    };
    session.overwrite(target).unwrap().run();
    let moved = session.file_identity().unwrap();
    assert_eq!(Some(moved), FileIdentity::at(&destination));
    assert_ne!(moved, old_destination);
    assert_eq!(session.path(), destination.canonicalize().unwrap());
}

#[test]
fn clean_documents_adopt_external_changes_and_ignore_their_own_echo() {
    let (directory, session) = session();
    let path = directory.path().join("source.rs");
    assert_eq!(observe(&session), Observed::Unchanged);
    fs::write(&path, "external").unwrap();
    let revision = session.revision();
    let Observed::Refreshed(text) = observe(&session) else {
        panic!("a clean document refreshes")
    };
    assert_eq!(&*text, "external");
    assert_eq!(session.text(), "external");
    assert!(session.revision() > revision);
    assert!(!session.status().dirty);
    assert_eq!(observe(&session), Observed::Unchanged);
    session.edit("mine".into());
    session.save().unwrap().run();
    // The first look predates collecting the save; looking again finds nothing new.
    assert_eq!(observe(&session), Observed::Stale);
    assert_eq!(observe(&session), Observed::Unchanged);
    assert_eq!(session.text(), "mine");
    assert_eq!(session.status().external, None);
}

#[test]
fn unsaved_edits_survive_external_changes_and_the_conflict_is_reported_once() {
    let (directory, session) = session();
    let path = directory.path().join("source.rs");
    session.edit("mine".into());
    fs::write(&path, "external").unwrap();
    assert_eq!(
        observe(&session),
        Observed::Flagged(ExternalChange::Modified)
    );
    assert_eq!(observe(&session), Observed::Unchanged);
    let status = session.status();
    assert_eq!(status.external, Some(ExternalChange::Modified));
    assert!(status.dirty);
    assert_eq!(session.text(), "mine");
    session.save().unwrap().run();
    assert_eq!(fs::read_to_string(&path).unwrap(), "external");
    fs::write(&path, "original\r\n🦀").unwrap();
    assert_eq!(observe(&session), Observed::Resolved);
    assert_eq!(session.status().external, None);
    assert_eq!(session.text(), "mine");
}

#[test]
fn deleted_and_unreadable_files_are_flagged_and_a_returning_file_resolves_them() {
    let (directory, session) = session();
    let path = directory.path().join("source.rs");
    fs::remove_file(&path).unwrap();
    assert_eq!(
        observe(&session),
        Observed::Flagged(ExternalChange::Removed)
    );
    assert_eq!(session.text(), "original\r\n🦀");
    assert!(!session.status().dirty);
    fs::write(&path, vec![b'x'; 200]).unwrap();
    let Observed::Flagged(ExternalChange::Unreadable(reason)) = observe(&session) else {
        panic!("an oversized file cannot be loaded")
    };
    assert!(reason.contains("larger than"));
    assert!(
        session
            .status()
            .external
            .unwrap()
            .message(false)
            .contains("cannot read")
    );
    fs::write(&path, "returned").unwrap();
    assert!(matches!(observe(&session), Observed::Refreshed(_)));
    assert_eq!(session.status().external, None);
    let gone = ExternalChange::Removed;
    assert_eq!(gone.message(true), "Conflict: file deleted on disk");
    assert!(gone.message(false).starts_with("Deleted on disk"));
    assert_eq!(
        ExternalChange::Modified.message(true),
        "Conflict: file changed on disk"
    );
}

#[test]
fn a_file_that_cannot_replace_the_baseline_is_flagged_instead() {
    let (directory, session) = session();
    let path = directory.path().join("source.rs");
    fs::write(&path, "readonly now").unwrap();
    let writable = fs::metadata(&path).unwrap().permissions();
    let mut readonly = writable.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly).unwrap();
    let Observed::Flagged(ExternalChange::Unreadable(reason)) = observe(&session) else {
        panic!("a read-only replacement is refused")
    };
    assert!(reason.contains("read-only"));
    assert_eq!(session.text(), "original\r\n🦀");
    fs::set_permissions(&path, writable).unwrap();
}

#[test]
fn observations_that_a_save_or_reload_overtook_are_stale() {
    let (directory, session) = session();
    let path = directory.path().join("source.rs");
    let (before, baseline) = look(&session);
    session.edit("saved".into());
    session.save().unwrap().run();
    assert_eq!(session.observe(before, baseline), Observed::Stale);
    assert_eq!(observe(&session), Observed::Unchanged);
    session.edit("pending".into());
    let task = session.save().unwrap();
    let (during, baseline) = look(&session);
    assert_eq!(session.observe(during, baseline), Observed::Stale);
    drop(task);
    fs::write(&path, "reloaded").unwrap();
    let (old, baseline) = look(&session);
    let revision = session.revision();
    session
        .reload(DocumentFile::open(&path, 128).unwrap(), revision)
        .unwrap();
    assert_eq!(session.observe(old, baseline), Observed::Stale);
    assert_eq!(session.text(), "reloaded");
}

#[test]
fn unsaved_reports_edits_with_counters_that_follow_text_and_baseline() {
    let (_directory, session) = session();
    assert!(session.unsaved().is_none());
    session.edit(Rope::from("edited"));
    let first = session.unsaved().unwrap();
    assert_eq!(
        (first.text.to_string(), first.saved.to_string()),
        ("edited".to_owned(), "original\r\n🦀".to_owned())
    );
    session.edit(Rope::from("edited again"));
    let second = session.unsaved().unwrap();
    assert!(second.revision > first.revision);
    assert_eq!(second.baseline, first.baseline);
    let task = session.save().unwrap();
    session.edit(Rope::from("edited during save"));
    drop(task.run());
    let third = session.unsaved().unwrap();
    assert!(third.baseline > second.baseline);
    assert_eq!(third.saved, "edited again");
}

#[test]
fn recovery_installs_edits_and_never_replaces_newer_work() {
    let (_directory, session) = session();
    let saved = session.text();
    let recovered = |text: &str| RecoveredText::new(Rope::from(text), &saved);
    assert_eq!(
        session.recover(&recovered("original\r\n🦀")),
        Ok(RecoveryOutcome::AlreadySaved)
    );
    assert!(!session.status().dirty);
    assert_eq!(
        session.recover(&recovered("recovered")),
        Ok(RecoveryOutcome::Restored)
    );
    assert_eq!(session.text(), "recovered");
    assert!(session.status().dirty);
    assert_eq!(session.status().external, None);
    assert!(
        session
            .recover(&recovered("older"))
            .unwrap_err()
            .contains("already has unsaved edits")
    );
    let task = session.save().unwrap();
    assert!(
        session
            .recover(&recovered("during save"))
            .unwrap_err()
            .contains("save is still running")
    );
    drop(task.run());
    assert_eq!(session.text(), "recovered");
}

#[test]
fn stale_recovery_is_a_conflict_until_reload_or_a_clean_buffer() {
    let (directory, session) = session();
    let stale = RecoveredText::new(Rope::from("mine"), &Rope::from("an older file"));
    assert!(!stale.is_based_on(&session.text()));
    assert_eq!(session.recover(&stale), Ok(RecoveryOutcome::Stale));
    assert_eq!(session.status().external, Some(ExternalChange::Modified));
    assert!(session.save().err().unwrap().contains("Save As or Reload"));
    // The disk agrees with the baseline, which must not end the conflict.
    assert_eq!(observe(&session), Observed::Unchanged);
    assert_eq!(session.status().external, Some(ExternalChange::Modified));
    session.edit(Rope::from("original\r\n🦀"));
    assert_eq!(session.status().external, None);

    assert_eq!(session.recover(&stale), Ok(RecoveryOutcome::Stale));
    let path = directory.path().join("source.rs");
    let file = DocumentFile::open(&path, 128).unwrap();
    session.reload(file, session.revision()).unwrap();
    assert_eq!(session.status().external, None);
    assert_eq!(session.text(), "original\r\n🦀");
}

#[test]
fn the_cursor_and_diagnostics_are_shared_by_every_view_of_the_session() {
    let (_directory, session) = session();
    let other_view = session.clone();
    assert_eq!(session.cursor(), TextPoint::new(1, 1));
    session.set_cursor(TextPoint::new(2, 3));
    assert_eq!(other_view.cursor(), TextPoint::new(2, 3));
    assert_eq!(TextPoint::new(2, 3).to_string(), "2:3");

    let none = session.diagnostics();
    assert!(none.is_empty());
    let diagnostic = Diagnostic {
        start: TextPoint::new(1, 1),
        end: TextPoint::new(1, 9),
        severity: Severity::Warning,
        message: "unused".into(),
        source: "checker".into(),
        details: Default::default(),
    };
    session.set_diagnostics(vec![diagnostic.clone()]);
    let shown = other_view.diagnostics();
    assert_eq!(*shown, *std::slice::from_ref(&diagnostic));
    assert!(!std::rc::Rc::ptr_eq(&none, &shown));
    // The same list again is a new list, so viewers place it again.
    session.set_diagnostics(vec![diagnostic]);
    assert!(!std::rc::Rc::ptr_eq(&shown, &session.diagnostics()));
}

/// Replaces the bytes `range` of the text by `new`, as an editor reports it.
fn splice(session: &DocumentSession, range: std::ops::Range<usize>, new: &str) {
    let mut text = session.text();
    text.remove(range.clone());
    text.insert(range.start, new);
    session.edit_ranges(&[SourceEdit {
        new_end: range.start + new.len(),
        old_range: range,
        text,
    }]);
}

/// A problem with the text between two columns of `line`, named after it.
fn problem(line: usize, columns: std::ops::Range<usize>, message: &str) -> Diagnostic {
    Diagnostic {
        start: TextPoint::new(line, columns.start),
        end: TextPoint::new(line, columns.end),
        severity: Severity::Error,
        message: message.into(),
        source: "checker".into(),
        details: Default::default(),
    }
}

fn places(diagnostics: &[Diagnostic]) -> Vec<String> {
    (diagnostics.iter())
        .map(|it| format!("{} {}-{}", it.message, it.start, it.end))
        .collect()
}

#[test]
fn problems_stay_with_their_text_while_it_is_edited() {
    let (directory, session) = session();
    let path = directory.path().join("source.rs");
    let text = "let a = one(two);\n  three();\n";
    fs::write(&path, text).unwrap();
    let file = DocumentFile::open(&path, 128).unwrap();
    session.reload(file, session.revision()).unwrap();
    let shown = |session: &DocumentSession| places(&session.diagnostics());
    let found = [problem(1, 9..12, "one"), problem(2, 3..8, "three")];
    session.set_saved_diagnostics(found.to_vec());
    session.set_diagnostics(vec![problem(1, 13..16, "two")]);
    assert_eq!(
        shown(&session),
        ["one 1:9-1:12", "two 1:13-1:16", "three 2:3-2:8"]
    );

    // They move with a line above them and with text before them.
    splice(&session, 0..0, "//\n");
    splice(&session, 3..6, "const");
    assert_eq!(
        shown(&session),
        ["one 2:11-2:14", "two 2:15-2:18", "three 3:3-3:8"]
    );

    // The analysis looks again at an edited name, but a tool does not, so its
    // problem is no longer marked. Its place is still known.
    splice(&session, 18..18, "x");
    splice(&session, 13..13, "x");
    assert_eq!(shown(&session), ["two 2:16-2:20", "three 3:3-3:8"]);
    let saved = |session: &DocumentSession| places(&session.saved_diagnostics());
    assert_eq!(saved(&session), ["one 2:12-2:15", "three 3:3-3:8"]);
    // Text beside a name does not change it, unless it goes on with it.
    splice(&session, 32..32, " ");
    assert_eq!(shown(&session), ["two 2:16-2:20", "three 3:3-3:8"]);
    splice(&session, 32..33, "_");
    assert_eq!(shown(&session), ["two 2:16-2:20"]);
    splice(&session, 17..23, "");
    assert!(shown(&session).is_empty());

    // Tools report places in the saved file. Its lines are found again in the
    // text, also where only their indentation changed.
    session.edit(Rope::from("\n\nlet a = one(two);\n    three();\n"));
    session.set_saved_diagnostics(found.to_vec());
    assert_eq!(shown(&session), ["one 3:9-3:12", "three 4:5-4:10"]);
    // A line that changed keeps the problems of what is the same in it.
    session.edit(Rope::from("\n\nlet bb = one(two);\nthree();\n"));
    assert_eq!(shown(&session), ["one 3:10-3:13", "three 4:1-4:6"]);
    // So do lines that a command exchanges as a block.
    splice(&session, 2..30, "three();\nlet bb = one(two);\n");
    assert_eq!(shown(&session), ["three 3:1-3:6", "one 4:10-4:13"]);
    session.edit(Rope::from("let a = One;\n"));
    assert!(shown(&session).is_empty());

    // In the text that the tools read, all is as they found it.
    session.edit(Rope::from(text));
    assert_eq!(shown(&session), ["one 1:9-1:12", "three 2:3-2:8"]);
}

#[test]
fn a_suggested_change_is_made_where_its_text_is_now() {
    let (directory, session) = session();
    let path = directory.path().join("source.rs");
    fs::write(&path, "mod x;\nlet a = one;\nprint(a);\n").unwrap();
    let file = DocumentFile::open(&path, 128).unwrap();
    session.reload(file, session.revision()).unwrap();
    let part = |line, columns: std::ops::Range<usize>, read: &str, new: &str| FixPart {
        start: TextPoint::new(line, columns.start),
        end: TextPoint::new(line, columns.end),
        lines: vec![read.into()],
        text: new.into(),
    };
    let fix = |title: &str, parts| Fix {
        title: title.into(),
        parts,
    };
    let details = Arc::new(DiagnosticDetails {
        fixes: vec![
            fix(
                "import and borrow",
                vec![
                    part(2, 1..1, "let a = one;", "use b;\n"),
                    part(3, 7..7, "print(a);", "&"),
                ],
            ),
            fix("rename", vec![part(2, 5..6, "let a = one;", "c")]),
            fix(
                "for an older text",
                vec![part(2, 5..6, "let a = two;", "c")],
            ),
        ],
        ..DiagnosticDetails::default()
    });
    session.set_saved_diagnostics(vec![Diagnostic {
        details: Arc::clone(&details),
        ..problem(3, 7..8, "a")
    }]);
    let titles = || -> Vec<_> {
        let fixes = session.fixes(&details).into_iter();
        fixes.map(|fix| fix.title).collect()
    };
    assert_eq!(titles(), ["import and borrow", "rename"]);

    // They move with the text. A change of their own text drops them.
    splice(&session, 0..0, "//\n");
    splice(&session, 14..15, "aa");
    assert_eq!(titles(), ["import and borrow"]);
    session.set_cursor(TextPoint::new(4, 3));
    session.apply_fix(&session.fixes(&details)[0]).unwrap();
    assert_eq!(
        session.text(),
        "//\nmod x;\nuse b;\nlet aa = one;\nprint(&a);\n"
    );
    assert_eq!(session.replacement_cursor(), Some(TextPoint::new(5, 3)));
    assert!(titles().is_empty() && session.diagnostics().is_empty());
}

#[test]
fn a_suggested_change_that_was_made_settles_only_its_problem() {
    let (directory, session) = session();
    let path = directory.path().join("source.rs");
    let text = "let (one, two) = a;\n";
    fs::write(&path, text).unwrap();
    let file = DocumentFile::open(&path, 128).unwrap();
    session.reload(file, session.revision()).unwrap();
    // The change is beside the name, which stays the same.
    let found = [(6..9, "one"), (11..14, "two")].map(|(columns, name)| {
        let place = TextPoint::new(1, columns.end);
        let part = FixPart {
            start: place,
            end: place,
            lines: vec![text.trim_end().into()],
            text: ".into()".into(),
        };
        let fix = Fix {
            title: format!("convert {name}"),
            parts: vec![part],
        };
        Diagnostic {
            details: Arc::new(DiagnosticDetails {
                fixes: vec![fix],
                ..DiagnosticDetails::default()
            }),
            ..problem(1, columns, name)
        }
    });
    session.set_saved_diagnostics(found.to_vec());
    let left = || {
        let found = session.saved_diagnostics();
        let fixes = found.iter().flat_map(|found| session.fixes(&found.details));
        let fixes: Vec<_> = fixes.map(|fix| fix.title).collect();
        (places(&session.diagnostics()), fixes)
    };
    session
        .apply_fix(&session.fixes(&found[0].details)[0])
        .unwrap();
    assert_eq!(session.text(), "let (one.into(), two) = a;\n");
    let second = (vec!["two 1:18-1:21".into()], vec!["convert two".into()]);
    assert_eq!(left(), second);

    // The editor takes back whole lines.
    session.edit(session.text());
    splice(&session, 0..27, text);
    assert_eq!(left().0, ["one 1:6-1:9", "two 1:11-1:14"]);
    assert_eq!(left().1, ["convert one", "convert two"]);
}

#[test]
fn severities_have_a_label_and_a_tone() {
    let all = [Severity::Error, Severity::Warning, Severity::Note];
    assert_eq!(all.map(Severity::label), ["error", "warning", "note"]);
    assert_eq!(
        all.map(Severity::tone),
        [Tone::Error, Tone::Warning, Tone::Muted]
    );
}
