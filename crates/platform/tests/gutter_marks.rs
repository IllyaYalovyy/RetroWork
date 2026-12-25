//! Gutter contributions, revision checks and anchors without a UI toolkit.

use std::{cell::RefCell, fs, ops::Range, path::Path, rc::Rc};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandError, CommandId, DocumentFactory,
    DocumentId, DocumentKind, GutterClick, GutterMark, MAX_GUTTER_MARKS, Module, ModuleManifest,
    OpenedDocument, Platform, Shell, TextModel, ViewContent, ViewProvider,
    document_file::DocumentFile,
    document_session::{DocumentSession, SourceEdit},
};

const KIND: &str = "test.source";
const TEST_SOURCE_LIMIT: u64 = 1024 * 1024;

struct Source;

impl Module for Source {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.source", "Source", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.document_factory(DocumentKind::literal(KIND), Rc::new(Self))
    }
}

impl DocumentFactory for Source {
    fn open(
        &self,
        resource: &str,
        _: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        Ok(OpenedDocument {
            title: resource.into(),
            provider: Rc::new(TestDocument(DocumentSession::new(
                DocumentFile::open(resource, TEST_SOURCE_LIMIT).unwrap(),
            ))),
        })
    }
}

struct TestDocument(DocumentSession);

impl ViewProvider for TestDocument {
    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Text(TextModel::default())
    }

    fn session(&self) -> Option<DocumentSession> {
        Some(self.0.clone())
    }

    fn source_edits(
        &self,
        edits: &[SourceEdit],
        _: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.0.edit_ranges(edits);
        Ok(())
    }
}

type Clicks = Rc<RefCell<Vec<(&'static str, GutterClick)>>>;

struct Marker {
    id: &'static str,
    clicks: Clicks,
}

impl Module for Marker {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(self.id, self.id, semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let id = self.id;
        let clicks = self.clicks.clone();
        cx.on_gutter_click(move |click, cx| {
            clicks.borrow_mut().push((id, click));
            cx.set_gutter_mark(click.document, click.revision, mark(click.line, "shared"))
        })?;
        cx.command(
            CommandId::literal(if id == "marker.a" {
                "marker.a.manage"
            } else {
                "marker.z.manage"
            }),
            "Manage marks",
            |cx| {
                let document = cx.shell.active_document().unwrap();
                let (id, revision) = (document.id, document.provider.session().unwrap().revision());
                match cx.string_arg("action")? {
                    "clear" => cx.clear_gutter_marks(id),
                    "remove" => cx.remove_gutter_mark(id, revision, 2, "shared"),
                    "invalid" => cx.set_gutter_mark(id, revision, mark(2, "")),
                    "stale" => cx.set_gutter_mark(id, revision + 1, mark(2, "stale")),
                    "fill" => {
                        for number in 0..MAX_GUTTER_MARKS {
                            cx.set_gutter_mark(id, revision, mark(2, &number.to_string()))?;
                        }
                        Ok(())
                    }
                    action => cx.set_gutter_mark(id, revision, mark(2, action)),
                }
            },
        )
    }
}

fn mark(line: usize, kind: &str) -> GutterMark {
    GutterMark {
        line,
        kind: kind.into(),
        description: format!("Mark {kind}"),
        shape: retrowork_platform::GutterShape::Bar,
    }
}

fn platform() -> (Platform, Clicks) {
    let clicks = Clicks::default();
    let platform = Platform::builder()
        .module(Source)
        .module(Marker {
            id: "marker.z",
            clicks: clicks.clone(),
        })
        .module(Marker {
            id: "marker.a",
            clicks: clicks.clone(),
        })
        .build();
    (platform, clicks)
}

fn open(platform: &mut Platform, path: &Path) -> (DocumentId, DocumentSession) {
    platform
        .shell_mut()
        .open_document(DocumentKind::literal(KIND), path.to_str().unwrap());
    platform.flush_requests().unwrap();
    let document = platform.shell().active_document().unwrap();
    (document.id, document.provider.session().unwrap())
}

fn manage(
    platform: &mut Platform,
    command: &'static str,
    action: &str,
) -> Result<(), CommandError> {
    platform.execute(
        &CommandId::literal(command),
        Some(&serde_json::json!({ "action": action })),
    )
}

const A: &str = "marker.a.manage";
const Z: &str = "marker.z.manage";

fn edit(platform: &mut Platform, document: DocumentId, old_range: Range<usize>, inserted: &str) {
    let mut text = platform
        .shell()
        .document(document)
        .unwrap()
        .provider
        .session()
        .unwrap()
        .text();
    text.remove(old_range.clone());
    text.insert(old_range.start, inserted);
    platform
        .source_edits(
            document,
            &[SourceEdit {
                new_end: old_range.start + inserted.len(),
                old_range,
                text,
            }],
        )
        .unwrap();
}

#[test]
fn clicks_are_revision_checked_and_marks_are_ordered_and_owned() {
    let (mut platform, clicks) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "top\nmarked\n").unwrap();
    let (document, session) = open(&mut platform, &path);
    let click = GutterClick {
        document,
        line: 2,
        revision: session.revision(),
    };
    platform.gutter_click(GutterClick { line: 0, ..click });
    platform.gutter_click(GutterClick { line: 4, ..click });
    platform.gutter_click(GutterClick {
        revision: click.revision + 1,
        ..click
    });
    assert!(clicks.borrow().is_empty());

    platform.gutter_click(click);
    assert_eq!(
        &*clicks.borrow(),
        &[("marker.a", click), ("marker.z", click)]
    );
    manage(&mut platform, A, "alpha").unwrap();
    assert_eq!(
        session
            .gutter_marks()
            .iter()
            .map(|p| (p.owner.as_str(), p.mark.kind.as_str()))
            .collect::<Vec<_>>(),
        [
            ("marker.a", "alpha"),
            ("marker.a", "shared"),
            ("marker.z", "shared")
        ]
    );
    assert!(manage(&mut platform, A, "invalid").is_err());
    assert!(manage(&mut platform, Z, "stale").is_err());
    manage(&mut platform, A, "remove").unwrap();
    assert_eq!(session.gutter_marks().len(), 2);
    manage(&mut platform, A, "clear").unwrap();
    assert_eq!(session.gutter_marks()[0].owner.as_str(), "marker.z");
    assert_eq!(session.revision(), click.revision);
    assert!(!session.status().dirty);

    platform.close_document(document);
    assert!(
        session.gutter_marks().is_empty(),
        "a retained handle has no marks after closing"
    );
    let (reopened, new_session) = open(&mut platform, &path);
    assert_ne!(reopened, document);
    platform.gutter_click(click);
    assert_eq!(clicks.borrow().len(), 2);
    assert!(new_session.gutter_marks().is_empty());
    manage(&mut platform, A, "alpha").unwrap();
    drop(platform.begin_shutdown());
    platform.gutter_click(GutterClick {
        document: reopened,
        ..click
    });
    assert_eq!(clicks.borrow().len(), 2);
    assert!(new_session.gutter_marks().is_empty());
}

#[test]
fn exact_edits_recover_deleted_marks_and_reload_retries_keep_the_current_anchors() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "repeat\r\nrepeat\r\nlast").unwrap();
    let (document, session) = open(&mut platform, &path);
    manage(&mut platform, A, "tracked").unwrap();
    let line = || session.gutter_marks().first().map(|p| p.mark.line);
    let edit = |platform: &mut Platform, old_range, new_end, text: &str| {
        platform
            .source_edits(
                document,
                &[SourceEdit {
                    old_range,
                    new_end,
                    text: text.into(),
                }],
            )
            .unwrap()
    };
    edit(
        &mut platform,
        8..8,
        16,
        "repeat\r\nrepeat\r\nrepeat\r\nlast",
    );
    assert_eq!(
        line(),
        Some(3),
        "identical inserted text must stay unmarked"
    );
    edit(&mut platform, 16..24, 16, "repeat\r\nrepeat\r\nlast");
    assert_eq!(line(), None);
    edit(
        &mut platform,
        16..16,
        24,
        "repeat\r\nrepeat\r\nrepeat\r\nlast",
    );
    assert_eq!(line(), Some(3));
    edit(&mut platform, 8..16, 8, "repeat\r\nrepeat\r\nlast");
    assert_eq!(line(), Some(2));
    assert!(!session.status().dirty);

    fs::write(&path, "inserted\nrepeat\nrepeat\nlast changed").unwrap();
    let replacement = || DocumentFile::open(&path, 4096).unwrap();
    let revision = session.revision();
    assert!(session.reload(replacement(), revision - 1).is_err());
    assert_eq!(line(), Some(2));
    session.reload(replacement(), revision).unwrap();
    assert_eq!(line(), Some(3));
    assert!(!session.status().dirty);
    assert!(session.reload(replacement(), revision).is_err());
    assert_eq!(line(), Some(3));
}

#[test]
fn the_limit_counts_other_owners_and_hidden_marks() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "top\nmarked\nlast").unwrap();
    let (_, session) = open(&mut platform, &path);
    manage(&mut platform, A, "fill").unwrap();
    assert_eq!(session.gutter_marks().len(), MAX_GUTTER_MARKS);
    manage(&mut platform, A, "0").unwrap();
    assert!(manage(&mut platform, Z, "overflow").is_err());

    session.edit("top\nlast\nextra".into());
    assert!(session.gutter_marks().is_empty());
    assert!(manage(&mut platform, Z, "overflow").is_err());
    manage(&mut platform, A, "clear").unwrap();
    manage(&mut platform, Z, "free").unwrap();
    assert_eq!(session.gutter_marks().len(), 1);
}

#[test]
fn reordering_distinct_lines_keeps_both_marks_with_their_text() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    let original = "top\nmarked\nswap\nbottom";
    fs::write(&path, original).unwrap();
    let (document, session) = open(&mut platform, &path);
    manage(&mut platform, A, "move").unwrap();
    platform.gutter_click(GutterClick {
        document,
        line: 3,
        revision: session.revision(),
    });
    let lines = || {
        session
            .gutter_marks()
            .iter()
            .map(|item| (item.mark.line, item.mark.kind.clone()))
            .collect::<Vec<_>>()
    };
    session
        .replace(session.revision(), "top\nswap\nmarked\nbottom".into(), None)
        .unwrap();
    let changed = lines();
    assert_eq!(
        changed,
        [
            (2, "shared".into()),
            (2, "shared".into()),
            (3, "move".into())
        ]
    );
    session.edit("top\nswap\nmarked\nbottom".into());
    assert_eq!(lines(), changed);
    session.edit(original.into());
    assert_eq!(
        lines(),
        [
            (2, "move".into()),
            (3, "shared".into()),
            (3, "shared".into())
        ]
    );
}

#[test]
fn a_multiline_paste_at_the_start_of_a_marked_line_tracks_the_original_text() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.rs");
    let original = "// source\nfn main() {}\n";
    fs::write(&path, original).unwrap();
    let (document, session) = open(&mut platform, &path);
    manage(&mut platform, A, "main").unwrap();

    let at = "// source\n".len();
    let inserted = "// heading\npub ";
    edit(&mut platform, document, at..at, inserted);
    assert_eq!(session.text(), "// source\n// heading\npub fn main() {}\n");
    assert_eq!(session.gutter_marks()[0].mark.line, 3);

    edit(&mut platform, document, at..at + inserted.len(), "");
    assert_eq!(session.text(), original);
    assert_eq!(session.gutter_marks()[0].mark.line, 2);
}

#[test]
fn deleting_a_whole_line_and_part_of_the_next_keeps_only_the_surviving_mark() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    let original = "alpha\nbravo\ncharlie\ndelta";
    fs::write(&path, original).unwrap();
    let (document, session) = open(&mut platform, &path);
    manage(&mut platform, A, "bravo").unwrap();
    platform.gutter_click(GutterClick {
        document,
        line: 3,
        revision: session.revision(),
    });

    let at = "alpha\n".len();
    let deleted = "bravo\nc";
    edit(&mut platform, document, at..at + deleted.len(), "");
    assert_eq!(session.text(), "alpha\nharlie\ndelta");
    let marks = session.gutter_marks();
    assert_eq!(marks.len(), 2);
    assert!(
        marks
            .iter()
            .all(|item| item.mark.kind == "shared" && item.mark.line == 2)
    );

    edit(&mut platform, document, at..at, deleted);
    assert_eq!(session.text(), original);
    let marks = session.gutter_marks();
    assert_eq!(marks.len(), 3);
    assert_eq!(
        (marks[0].mark.kind.as_str(), marks[0].mark.line),
        ("bravo", 2)
    );
    assert!(
        marks[1..]
            .iter()
            .all(|item| item.mark.kind == "shared" && item.mark.line == 3)
    );
}

#[test]
fn undoing_adjacent_deletions_preserves_the_first_deletion_boundary() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    let original = "A\nB\nC\nD\n";
    fs::write(&path, original).unwrap();
    let (document, session) = open(&mut platform, &path);
    manage(&mut platform, A, "B").unwrap();

    for remaining in ["A\nC\nD\n", "A\nD\n"] {
        edit(&mut platform, document, 2..4, "");
        assert_eq!(session.text(), remaining);
        assert!(session.gutter_marks().is_empty());
    }
    edit(&mut platform, document, 2..2, "C\n");
    assert_eq!(session.text(), "A\nC\nD\n");
    assert!(session.gutter_marks().is_empty());

    edit(&mut platform, document, 2..2, "B\n");
    assert_eq!(session.text(), original);
    assert_eq!(session.gutter_marks()[0].mark.line, 2);

    // Snapshot-only edits can restore the same lines in separate turns.
    for remaining in ["A\nC\nD\n", "A\nD\n", "A\nC\nD\n"] {
        session.edit(remaining.into());
        assert!(session.gutter_marks().is_empty());
    }
    session.edit(original.into());
    assert_eq!(session.gutter_marks()[0].mark.line, 2);
}

#[test]
fn reload_follows_a_unique_line_moved_between_equal_length_replacements() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    let original = "A\nmarked\nB\nC\nD\nold\nE";
    fs::write(&path, original).unwrap();
    let (document, session) = open(&mut platform, &path);
    manage(&mut platform, A, "moved").unwrap();
    click_line(&mut platform, document, &session, 6);
    let original_marks = session.gutter_marks();

    fs::write(&path, "A\nreplacement\nB\nC\nD\nmarked\nE").unwrap();
    let revision = session.revision();
    let reloaded = DocumentFile::open(&path, 4096).unwrap();
    session.reload(reloaded.clone(), revision).unwrap();
    assert_eq!(marked_rows(&session), [("moved".into(), 6)]);
    assert_eq!(session.gutter_marks().len(), 1);
    assert!(session.reload(reloaded, revision).is_err());
    assert_eq!(marked_rows(&session), [("moved".into(), 6)]);
    assert_eq!(session.gutter_marks().len(), 1);

    fs::write(&path, original).unwrap();
    session
        .reload(DocumentFile::open(&path, 4096).unwrap(), session.revision())
        .unwrap();
    assert_eq!(session.gutter_marks(), original_marks);
}

#[test]
fn undo_splits_joined_marks_back_to_their_own_lines() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "alpha\nbeta").unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 1);
    manage(&mut platform, A, "beta").unwrap();
    let original = marked_rows(&session);

    edit(&mut platform, document, 5..6, "");
    assert_eq!(session.text(), "alphabeta");
    assert_eq!(
        marked_rows(&session),
        [("beta".into(), 1), ("shared".into(), 1)]
    );

    edit(&mut platform, document, 0..6, "X");
    assert_eq!(session.text(), "Xeta");
    assert_eq!(
        marked_rows(&session),
        [("beta".into(), 1), ("shared".into(), 1)]
    );
    edit(&mut platform, document, 0..1, "alphab");
    assert_eq!(session.text(), "alphabeta");
    assert_eq!(
        marked_rows(&session),
        [("beta".into(), 1), ("shared".into(), 1)]
    );
    edit(&mut platform, document, 5..5, "\n");
    assert_eq!(session.text(), "alpha\nbeta");
    assert_eq!(marked_rows(&session), original);

    // Repeating the same edits and their inverses keeps the two positions distinct.
    edit(&mut platform, document, 5..6, "");
    edit(&mut platform, document, 0..6, "X");
    edit(&mut platform, document, 0..1, "alphab");
    edit(&mut platform, document, 5..5, "\n");
    assert_eq!(marked_rows(&session), original);
}

#[test]
fn marks_follow_new_empty_rows_and_leave_with_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.txt");
    fs::write(&path, "alpha\n\nbeta\n").unwrap();
    let (mut platform, _) = platform();
    let (document, session) = open(&mut platform, &path);
    manage(&mut platform, "marker.a.manage", "added").unwrap();
    let rows = || -> Vec<usize> { marked_rows(&session).iter().map(|row| row.1).collect() };

    // Text typed on the empty row keeps its mark when the row is broken.
    edit(&mut platform, document, 6..6, "x");
    edit(&mut platform, document, 7..7, "\n");
    assert_eq!(rows(), [2]);
    edit(&mut platform, document, 7..8, "");
    edit(&mut platform, document, 6..7, "");
    assert_eq!(rows(), [2]);

    // Nothing of the row is left to mark the row above, until undo.
    edit(&mut platform, document, 5..6, "");
    assert_eq!(session.text(), "alpha\nbeta\n");
    assert!(rows().is_empty());
    edit(&mut platform, document, 5..5, "\n");
    assert_eq!(rows(), [2]);

    // A row goes the same way together with its text.
    edit(&mut platform, document, 6..6, "x");
    edit(&mut platform, document, 5..7, "");
    assert!(rows().is_empty());
    edit(&mut platform, document, 5..5, "\nx");
    assert_eq!(rows(), [2]);

    // Joined text takes its mark along.
    edit(&mut platform, document, 5..6, "");
    assert_eq!(session.text(), "alphax\nbeta\n");
    assert_eq!(rows(), [1]);
}

#[test]
fn whole_lines_above_a_marked_empty_row_come_and_go_without_its_mark() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.txt");
    fs::write(&path, "\n\nbeta\n").unwrap();
    let (mut platform, _) = platform();
    let (document, session) = open(&mut platform, &path);
    manage(&mut platform, "marker.a.manage", "added").unwrap();
    let rows = || -> Vec<usize> { marked_rows(&session).iter().map(|row| row.1).collect() };

    // The lines are removed and pasted back in other pieces, so that undo
    // history cannot answer for the edits.
    edit(&mut platform, document, 0..0, "A\n");
    for (lines, row) in [("B\n", 4), ("\nC\n", 5), ("D\r\nE\r\n", 5)] {
        edit(&mut platform, document, 3..3, lines);
        assert_eq!(rows(), [row], "{lines:?} pasted");
        edit(&mut platform, document, 2..3 + lines.len(), "");
        assert_eq!(session.text(), "A\n\nbeta\n");
        assert_eq!(rows(), [2], "{lines:?} deleted");
        edit(&mut platform, document, 2..2, "\n\n");
        assert_eq!(rows(), [4]);
        edit(&mut platform, document, 2..3, "");
        assert_eq!(rows(), [3]);
    }

    // Enter keeps the row above the break.
    edit(&mut platform, document, 3..3, "\n  ");
    assert_eq!(rows(), [3]);
}

#[test]
fn replacing_whole_and_partial_lines_keeps_the_surviving_suffix_mark() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "bravo\ncharlie").unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 1);
    manage(&mut platform, A, "charlie").unwrap();
    let original = marked_rows(&session);

    edit(&mut platform, document, 0..7, "X");
    assert_eq!(session.text(), "Xharlie");
    assert_eq!(marked_rows(&session), [("charlie".into(), 1)]);
    edit(&mut platform, document, 0..1, "bravo\nc");
    assert_eq!(session.text(), "bravo\ncharlie");
    assert_eq!(marked_rows(&session), original);
}

#[test]
fn undo_restores_a_hidden_mark_after_an_adjacent_deletion_to_its_left() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "A\nB\nC\nD").unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 3);

    edit(&mut platform, document, 4..6, "");
    assert_eq!(session.text(), "A\nB\nD");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 2..4, "");
    assert_eq!(session.text(), "A\nD");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 2..2, "B\n");
    assert_eq!(session.text(), "A\nB\nD");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 4..4, "C\n");
    assert_eq!(session.text(), "A\nB\nC\nD");
    assert_eq!(marked_rows(&session), [("shared".into(), 3)]);
}

#[test]
fn an_unchanged_duplicate_cannot_restore_a_hidden_mark() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    let original = "A\nB\nrepeat\nrepeat\nD";
    fs::write(&path, original).unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 3);

    edit(&mut platform, document, 2..11, "");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 2..2, "X\n");
    assert_eq!(session.text(), "A\nX\nrepeat\nD");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 2..4, "");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 2..2, "B\nrepeat\n");
    assert_eq!(session.text(), original);
    assert_eq!(marked_rows(&session), [("shared".into(), 3)]);
}

#[test]
fn reloads_restore_a_hidden_mark_after_adjacent_lines_return_separately() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "A\nB\nC\nD").unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 3);

    for (text, line) in [
        ("A\nB\nD", None),
        ("A\nD", None),
        ("A\nB\nD", None),
        ("A\nB\nC\nD", Some(3)),
    ] {
        fs::write(&path, text).unwrap();
        session
            .reload(DocumentFile::open(&path, 4096).unwrap(), session.revision())
            .unwrap();
        assert_eq!(session.text(), text);
        assert_eq!(
            marked_rows(&session),
            line.map(|line| ("shared".into(), line)).as_slice()
        );
    }
}

#[test]
fn reload_restores_a_mark_after_a_deleted_block_returns_in_separate_writes() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "A\nB\nC\nD").unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 3);

    for (text, line) in [("A\nD", None), ("A\nB\nD", None), ("A\nB\nC\nD", Some(3))] {
        fs::write(&path, text).unwrap();
        session
            .reload(DocumentFile::open(&path, 4096).unwrap(), session.revision())
            .unwrap();
        assert_eq!(session.text(), text);
        assert_eq!(
            marked_rows(&session),
            line.map(|line| ("shared".into(), line)).as_slice()
        );
    }
}

#[test]
fn prepending_identical_text_keeps_a_later_deleted_mark_hidden() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "A\nB\nC\nD").unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 3);

    edit(&mut platform, document, 4..6, "");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 0..0, "X\n");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 0..0, "C\n");
    assert_eq!(session.text(), "C\nX\nA\nB\nD");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 8..8, "C\n");
    assert_eq!(marked_rows(&session), [("shared".into(), 5)]);
}

#[test]
fn undo_a_whole_line_replacement_restores_unpaired_marks() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "A\nB\nC").unwrap();
    let (document, session) = open(&mut platform, &path);
    manage(&mut platform, A, "B").unwrap();

    edit(&mut platform, document, 0..4, "X\n");
    assert_eq!(session.text(), "X\nC");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 0..2, "A\nB\n");
    assert_eq!(session.text(), "A\nB\nC");
    assert_eq!(marked_rows(&session), [("B".into(), 2)]);
}

#[test]
fn shortening_the_preceding_row_does_not_restore_a_deleted_mark() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "A\nCkeep\nC\nD").unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 3);

    edit(&mut platform, document, 8..10, "");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 3..8, "\n");
    assert_eq!(session.text(), "A\nC\nD");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 3..4, "keep\n");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 8..8, "C\n");
    assert_eq!(marked_rows(&session), [("shared".into(), 3)]);
}

#[test]
fn a_matching_edit_on_an_unmarked_row_cannot_recover_a_displaced_anchor() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "X\nB\nD").unwrap();
    let (document, session) = open(&mut platform, &path);
    manage(&mut platform, A, "B").unwrap();

    edit(&mut platform, document, 2..3, "X");
    edit(&mut platform, document, 0..0, "Z\n");
    edit(&mut platform, document, 2..3, "B");
    assert_eq!(session.text(), "Z\nB\nX\nD");
    assert_eq!(marked_rows(&session), [("B".into(), 3)]);

    edit(&mut platform, document, 2..3, "X");
    edit(&mut platform, document, 0..2, "");
    edit(&mut platform, document, 2..3, "B");
    assert_eq!(session.text(), "X\nB\nD");
    assert_eq!(marked_rows(&session), [("B".into(), 2)]);
}

#[test]
fn undo_a_replacement_with_a_partial_edge_restores_unpaired_complete_rows() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "A\nB\nC\nD").unwrap();
    let (document, session) = open(&mut platform, &path);
    manage(&mut platform, A, "B").unwrap();
    click_line(&mut platform, document, &session, 3);

    edit(&mut platform, document, 0..5, "X\nY");
    assert_eq!(session.text(), "X\nY\nD");
    assert_eq!(marked_rows(&session), [("shared".into(), 2)]);
    edit(&mut platform, document, 0..3, "A\nB\nC");
    assert_eq!(session.text(), "A\nB\nC\nD");
    assert_eq!(
        marked_rows(&session),
        [("B".into(), 2), ("shared".into(), 3)]
    );
}

#[test]
fn duplicate_rows_restored_by_separate_reloads_recover_distinct_marks() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "A\nrepeat\nrepeat\nD").unwrap();
    let (document, session) = open(&mut platform, &path);
    manage(&mut platform, A, "first").unwrap();
    click_line(&mut platform, document, &session, 2);
    click_line(&mut platform, document, &session, 3);
    let original = session.gutter_marks();

    let reload = |text| {
        fs::write(&path, text).unwrap();
        session
            .reload(DocumentFile::open(&path, 4096).unwrap(), session.revision())
            .unwrap();
    };
    reload("A\nD");
    assert!(session.gutter_marks().is_empty());
    // The surviving rows fit either duplicate, so one copy identifies neither.
    reload("A\nrepeat\nD");
    assert!(session.gutter_marks().is_empty());
    reload("A\nrepeat\nrepeat\nD");
    assert_eq!(session.gutter_marks(), original);
}

#[test]
fn staged_pastes_respect_an_unmarked_preceding_duplicate() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "A\nrepeat\nrepeat\nD").unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 3);

    edit(&mut platform, document, 2..16, "");
    assert_eq!(session.text(), "A\nD");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 2..2, "repeat\n");
    assert!(session.gutter_marks().is_empty());
    // Unrelated tail edits keep this removal from being an immediate inverse.
    edit(&mut platform, document, 10..10, "!");
    edit(&mut platform, document, 2..9, "");
    edit(&mut platform, document, 4..4, "?");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 2..2, "repeat\n");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 9..9, "repeat\n");
    assert_eq!(session.text(), "A\nrepeat\nrepeat\nD!?");
    assert_eq!(marked_rows(&session), [("shared".into(), 3)]);
}

#[test]
fn staged_reloads_respect_an_unmarked_preceding_duplicate() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "A\nrepeat\nrepeat\nD").unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 3);

    for text in [
        "A\nD",
        "A\nrepeat\nD",
        "A\nD",
        "A\nrepeat\nD",
        "A\nrepeat\nrepeat\nD",
    ] {
        fs::write(&path, text).unwrap();
        let revision = session.revision();
        let file = DocumentFile::open(&path, 4096).unwrap();
        session.reload(file.clone(), revision).unwrap();
        assert!(session.reload(file, revision).is_err());
        if text == "A\nrepeat\nrepeat\nD" {
            assert_eq!(marked_rows(&session), [("shared".into(), 3)]);
        } else {
            assert!(session.gutter_marks().is_empty());
        }
    }
}

#[test]
fn reload_restores_a_duplicate_after_replacing_its_preceding_row() {
    reload_round_trip_restores_second_duplicate("A\nrepeat\nrepeat\nD", "X\nD");
}

#[test]
fn staged_reload_keeps_the_first_returning_duplicate_across_a_replacement() {
    check_staged_duplicate_reload("A\nrepeat\nrepeat\nD", "A\nrepeat\nD", 3);
}

#[test]
fn reload_resolves_duplicate_rank_across_aligned_regions() {
    check_staged_duplicate_reload("A\nrepeat\nS\nrepeat\nD", "X\nS\nD", 4);
}

fn check_staged_duplicate_reload(original: &str, partial: &str, line: usize) {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, original).unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, line);

    for text in ["X\nD", partial] {
        reload_text(&session, &path, text);
        assert!(session.gutter_marks().is_empty());
    }
    reload_text(&session, &path, original);
    assert_eq!(marked_rows(&session), [("shared".into(), line)]);
}

#[test]
fn staged_paste_keeps_the_first_returning_duplicate_across_a_replacement() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    let original = "A\nrepeat\nrepeat\nD";
    fs::write(&path, original).unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 3);

    edit(&mut platform, document, 0..16, "X\n");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 0..2, "A\nrepeat\n");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 9..9, "repeat\n");
    assert_eq!(session.text(), original);
    assert_eq!(marked_rows(&session), [("shared".into(), 3)]);
}

#[test]
fn suffix_first_pastes_restore_each_duplicate_to_its_original_row() {
    check_suffix_first_restoration(|platform, document, session, original, suffix, tail| {
        edit(platform, document, 0..original.len() - tail.len(), "");
        assert_eq!(session.text(), tail);
        assert!(session.gutter_marks().is_empty());
        edit(platform, document, 0..0, suffix);
        assert!(session.gutter_marks().is_empty());
        edit(platform, document, 0..0, "A\nrepeat\n");
    });
}

#[test]
fn suffix_first_reloads_restore_each_duplicate_to_its_original_row() {
    check_suffix_first_restoration(|_, _, session, original, suffix, tail| {
        let path = session.path();
        for text in [tail, &format!("{suffix}{tail}")] {
            reload_text(session, &path, text);
            assert!(session.gutter_marks().is_empty());
        }
        reload_text(session, &path, original);
    });
}

fn check_suffix_first_restoration(
    restore: impl Fn(&mut Platform, DocumentId, &DocumentSession, &str, &str, &str),
) {
    for suffix in ["S\nrepeat\n", "S\nA\nrepeat\n"] {
        for tail in ["D", "repeat\nD"] {
            let original = format!("A\nrepeat\n{suffix}{tail}");
            for line in [2, 2 + suffix.lines().count()] {
                let (mut platform, _) = platform();
                let directory = tempfile::tempdir().unwrap();
                let path = directory.path().join("source.txt");
                fs::write(&path, &original).unwrap();
                let (document, session) = open(&mut platform, &path);
                click_line(&mut platform, document, &session, line);

                restore(&mut platform, document, &session, &original, suffix, tail);
                assert_eq!(session.text(), original.as_str());
                assert_eq!(marked_rows(&session), [("shared".into(), line)]);
            }
        }
    }
}

/// A surviving row above the gap equals the marked row's original neighbour.
const ABOVE: (&str, usize) = ("H\nA\nH\nR\nX\nR\nS\nD", 4);
/// A surviving row below the gap equals the marked row's original neighbour.
const BELOW: (&str, usize) = ("H\nA\nR\nD\nX\nR\nS\nD", 3);

#[test]
fn staged_pastes_beside_a_matching_survivor_keep_the_first_duplicate_hidden() {
    check_staged_pastes(ABOVE, &[(2, "R\nS\n"), (2, "A\nH\nR\nX\n")]);
    check_staged_pastes(BELOW, &[(2, "R\n"), (4, "S\n"), (2, "A\nR\nD\nX\n")]);
    check_staged_pastes(("H\nR\nX\nR\nS\nD", 2), &[(2, "R\nS\n"), (2, "R\nX\n")]);
}

#[test]
fn staged_reloads_beside_a_matching_survivor_keep_the_first_duplicate_hidden() {
    check_staged_reloads(ABOVE, &["H\nD", "H\nR\nS\nD"]);
    check_staged_reloads(BELOW, &["H\nD", "H\nR\nD", "H\nR\nS\nD"]);
}

/// Deletes everything between the first and last rows, then pastes it back in
/// stages. The mark must stay hidden until the original text has returned.
fn check_staged_pastes((original, line): (&str, usize), pastes: &[(usize, &str)]) {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, original).unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, line);

    edit(&mut platform, document, 2..original.len() - 1, "");
    assert_eq!(session.text(), "H\nD");
    for &(start, text) in pastes {
        assert!(session.gutter_marks().is_empty());
        edit(&mut platform, document, start..start, text);
    }
    assert_eq!(session.text(), original);
    assert_eq!(marked_rows(&session), [("shared".into(), line)]);
}

fn check_staged_reloads((original, line): (&str, usize), stages: &[&str]) {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, original).unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, line);

    for text in stages {
        reload_text(&session, &path, text);
        assert!(session.gutter_marks().is_empty());
    }
    reload_text(&session, &path, original);
    assert_eq!(marked_rows(&session), [("shared".into(), line)]);
}

#[test]
fn reload_restores_a_duplicate_above_the_alignment_threshold() {
    let repeats = "repeat\n".repeat(32_769);
    reload_round_trip_restores_second_duplicate(&format!("A\n{repeats}D"), "A\nD");
}

fn reload_round_trip_restores_second_duplicate(original: &str, replacement: &str) {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, original).unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 3);

    reload_text(&session, &path, replacement);
    assert!(session.gutter_marks().is_empty());
    reload_text(&session, &path, original);
    assert_eq!(marked_rows(&session), [("shared".into(), 3)]);
}

#[test]
fn paste_restores_a_duplicate_after_replacing_its_preceding_row() {
    paste_restores_second_duplicate("A\nrepeat\nrepeat\n", 0, "X\n");
}

#[test]
fn paste_restores_a_duplicate_above_the_alignment_threshold() {
    let repeats = "repeat\n".repeat(32_769);
    paste_restores_second_duplicate(&format!("A\n{repeats}"), 2, "");
}

fn paste_restores_second_duplicate(original_prefix: &str, start: usize, replacement: &str) {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, format!("{original_prefix}D")).unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 3);

    edit(
        &mut platform,
        document,
        start..original_prefix.len(),
        replacement,
    );
    assert!(session.gutter_marks().is_empty());
    let end = start + replacement.len() + 1;
    edit(&mut platform, document, end..end, "!");
    edit(
        &mut platform,
        document,
        start..end - 1,
        &original_prefix[start..],
    );
    assert_eq!(session.text(), format!("{original_prefix}D!").as_str());
    assert_eq!(marked_rows(&session), [("shared".into(), 3)]);
}

#[test]
fn a_large_partial_reload_finds_a_unique_row_at_its_new_ordinal() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    let repeats = "repeat\n".repeat(32_768);
    let original = format!("A\nbefore\nMARK\n{repeats}D");
    fs::write(&path, &original).unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 3);

    reload_text(&session, &path, "A\nD");
    assert!(session.gutter_marks().is_empty());
    reload_text(&session, &path, &format!("A\nMARK\n{repeats}D"));
    assert_eq!(marked_rows(&session), [("shared".into(), 2)]);
    reload_text(&session, &path, &original);
    assert_eq!(marked_rows(&session), [("shared".into(), 3)]);
}

fn reload_text(session: &DocumentSession, path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    session
        .reload(
            DocumentFile::open(path, TEST_SOURCE_LIMIT).unwrap(),
            session.revision(),
        )
        .unwrap();
}

#[test]
fn separate_pastes_restore_a_mark_from_a_deleted_block() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "A\nB\nC\nD").unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 3);

    edit(&mut platform, document, 2..6, "");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 2..2, "B\n");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 4..4, "C\n");
    assert_eq!(session.text(), "A\nB\nC\nD");
    assert_eq!(marked_rows(&session), [("shared".into(), 3)]);
}

#[test]
fn undoable_tool_replacement_keeps_earlier_anchor_history() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "alpha\nbeta\nTAIL").unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 1);
    manage(&mut platform, A, "beta").unwrap();
    let original = marked_rows(&session);

    edit(&mut platform, document, 5..6, "");
    edit(&mut platform, document, 0..6, "X");
    session
        .replace(session.revision(), "Xeta\nDONE".into(), None)
        .unwrap();
    // The workbench applies and undoes the workspace change as a full-buffer
    // editor replacement, including the first row that the tool left alone.
    edit(&mut platform, document, 0..9, "Xeta\nDONE");
    edit(&mut platform, document, 0..9, "Xeta\nTAIL");
    assert_eq!(session.text(), "Xeta\nTAIL");
    edit(&mut platform, document, 0..1, "alphab");
    assert_eq!(session.text(), "alphabeta\nTAIL");
    edit(&mut platform, document, 5..5, "\n");
    assert_eq!(session.text(), "alpha\nbeta\nTAIL");
    assert_eq!(marked_rows(&session), original);
}

#[test]
fn nested_editor_replacements_restore_earlier_join_positions() {
    undo_covering_replacement(false);
}

#[test]
fn nested_tool_replacements_restore_earlier_join_positions() {
    undo_covering_replacement(true);
}

fn undo_covering_replacement(tool: bool) {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "alpha\nbeta\nTAIL").unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 1);
    manage(&mut platform, A, "beta").unwrap();
    let original = session.gutter_marks();

    edit(&mut platform, document, 5..6, "");
    edit(&mut platform, document, 0..6, "X");
    if tool {
        session
            .replace(session.revision(), "Z\nTAIL".into(), None)
            .unwrap();
        edit(&mut platform, document, 0..6, "Z\nTAIL");
    } else {
        edit(&mut platform, document, 0..4, "Z");
    }
    assert_eq!(session.text(), "Z\nTAIL");
    assert_eq!(
        marked_rows(&session),
        [("beta".into(), 1), ("shared".into(), 1)]
    );

    if tool {
        edit(&mut platform, document, 0..6, "Xeta\nTAIL");
    } else {
        // The editor replays a run of typing as a single deletion.
        edit(&mut platform, document, 1..1, "1");
        edit(&mut platform, document, 2..2, "2");
        edit(&mut platform, document, 1..3, "");
        assert_eq!(session.text(), "Z\nTAIL");
        edit(&mut platform, document, 0..1, "Xeta");
    }
    assert_eq!(session.text(), "Xeta\nTAIL");
    edit(&mut platform, document, 0..1, "alphab");
    assert_eq!(session.text(), "alphabeta\nTAIL");
    edit(&mut platform, document, 5..5, "\n");
    assert_eq!(session.text(), "alpha\nbeta\nTAIL");
    assert_eq!(session.gutter_marks(), original);
}

#[test]
fn restoring_a_deleted_joined_row_preserves_both_mark_columns() {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "alpha\nbeta\nTAIL").unwrap();
    let (document, session) = open(&mut platform, &path);
    click_line(&mut platform, document, &session, 1);
    manage(&mut platform, A, "beta").unwrap();
    let original = session.gutter_marks();

    edit(&mut platform, document, 5..6, "");
    edit(&mut platform, document, 0..10, "");
    assert_eq!(session.text(), "TAIL");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 0..0, "alphabeta\n");
    assert_eq!(
        marked_rows(&session),
        [("beta".into(), 1), ("shared".into(), 1)]
    );
    edit(&mut platform, document, 5..5, "\n");
    assert_eq!(session.gutter_marks(), original);

    // A paste without a matching inverse also restores positions in the row.
    edit(&mut platform, document, 5..6, "");
    edit(&mut platform, document, 0..10, "");
    edit(&mut platform, document, 4..4, "!");
    edit(&mut platform, document, 0..0, "alphabeta\n");
    edit(&mut platform, document, 5..5, "\n");
    assert_eq!(session.text(), "alpha\nbeta\nTAIL!");
    assert_eq!(session.gutter_marks(), original);
}

#[test]
fn undo_separate_duplicate_deletions_respects_the_deletion_order() {
    undo_duplicate_deletions(true);
}

#[test]
fn undo_deleting_an_unmarked_duplicate_keeps_the_first_mark_hidden() {
    undo_duplicate_deletions(false);
}

fn undo_duplicate_deletions(mark_second: bool) {
    let (mut platform, _) = platform();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, "A\nrepeat\nrepeat\nD").unwrap();
    let (document, session) = open(&mut platform, &path);
    manage(&mut platform, A, "first").unwrap();
    if mark_second {
        click_line(&mut platform, document, &session, 3);
    }
    let original = session.gutter_marks();
    let remaining = mark_second.then(|| ("shared".into(), 2));
    edit(&mut platform, document, 2..9, "");
    assert_eq!(marked_rows(&session), remaining.as_slice());
    edit(&mut platform, document, 2..9, "");
    assert_eq!(session.text(), "A\nD");
    assert!(session.gutter_marks().is_empty());
    edit(&mut platform, document, 2..2, "repeat\n");
    assert_eq!(session.text(), "A\nrepeat\nD");
    assert_eq!(marked_rows(&session), remaining.as_slice());
    edit(&mut platform, document, 2..2, "repeat\n");
    assert_eq!(session.text(), "A\nrepeat\nrepeat\nD");
    assert_eq!(session.gutter_marks(), original);
}

fn click_line(
    platform: &mut Platform,
    document: DocumentId,
    session: &DocumentSession,
    line: usize,
) {
    platform.gutter_click(GutterClick {
        document,
        line,
        revision: session.revision(),
    });
}

fn marked_rows(session: &DocumentSession) -> Vec<(String, usize)> {
    session
        .gutter_marks()
        .iter()
        .filter(|item| item.owner.as_str() == "marker.a")
        .map(|item| (item.mark.kind.clone(), item.mark.line))
        .collect()
}
