//! The recovery files of a running session, which has a window.

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use retrowork_host::files::Files;
use ropey::Rope;

use super::{
    Owned, SessionFiles, StoredDocument, file_of, is_recovery_name, new_recovery_name, remove,
};
use crate::{
    DocumentId,
    document_file::digest,
    recovery::{DIGEST_LEN, cost},
    state::UNFINISHED,
};

/// Unsaved edits and the saved text they started from.
#[derive(Clone, Debug)]
pub struct Unsaved {
    /// Changes whenever the edited text changes.
    pub revision: u64,
    /// Changes whenever the saved text changes.
    pub baseline: u64,
    /// The edited text.
    pub text: Rope,
    /// The saved text the edits are measured against.
    pub saved: Rope,
    /// The digest of the saved text recovered edits started from, when the
    /// file no longer has that text. Storing it keeps the conflict across
    /// another interruption.
    pub stale_baseline: Option<String>,
}

/// Shortest time between two recovery writes while edits keep arriving.
pub(crate) const RECOVERY_INTERVAL: Duration = Duration::from_millis(500);

/// The cost of unsaved edits that will be stored with a digest.
pub(crate) fn live_cost(kind: &str, resource: &str, text: usize) -> usize {
    cost(kind, resource, DIGEST_LEN, text)
}

/// The unsaved edits of one open document.
#[derive(Clone, Debug)]
pub(crate) struct Live {
    pub document: DocumentId,
    pub resource_sequence: u64,
    pub kind: String,
    pub resource: String,
    pub opened_paths: Vec<String>,
    pub unsaved: Unsaved,
    pub clean: bool,
}

impl Live {
    /// Identifies the text: a document's edit and baseline counters change with it.
    fn key(&self) -> (DocumentId, u64, &str, &[String], u64, u64) {
        let unsaved = &self.unsaved;
        (
            self.document,
            self.resource_sequence,
            &self.resource,
            &self.opened_paths,
            unsaved.revision,
            unsaved.baseline,
        )
    }

    /// The edits as stored. Copies and hashes text, so this runs on the
    /// writer thread.
    pub(crate) fn stored(&self) -> StoredDocument {
        StoredDocument {
            kind: self.kind.clone(),
            resource: self.resource.clone(),
            opened_paths: self.opened_paths.clone(),
            baseline: if self.clean {
                digest(&Rope::new())
            } else {
                self.unsaved
                    .stale_baseline
                    .clone()
                    .unwrap_or_else(|| digest(&self.unsaved.saved))
            },
            text: if self.clean {
                String::new()
            } else {
                self.unsaved.text.to_string()
            },
            clean: self.clean,
            superseded: false,
            instance: Some(self.document.0),
            resource_sequence: Some(self.resource_sequence),
            origin: None,
            revision: Some(self.unsaved.revision),
        }
    }
}

/// What a snapshot asks for one adopted document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fate {
    /// Keep it in its file.
    Keep,
    /// This snapshot's live edits replace it: it goes once this snapshot's
    /// own file is written.
    Replaced,
    /// The user saved or discarded it: it goes.
    Resolved,
}

/// An edit across files that is made, and whose journal has the unsaved texts of
/// open documents. Once a snapshot has them as well, the journal can go.
#[derive(Clone, Debug)]
pub(crate) struct FinishedEdit {
    /// The name of the journal.
    pub journal: String,
    documents: Vec<DocumentId>,
    /// Set by the writer once the texts are on the disk.
    is_covered: Arc<AtomicBool>,
    /// Whether somebody is deleting the journal, or tried to.
    pub is_asked: bool,
}

impl FinishedEdit {
    pub fn new(journal: String, documents: Vec<DocumentId>) -> Self {
        Self {
            journal,
            documents,
            is_covered: Arc::default(),
            is_asked: false,
        }
    }

    /// Whether a snapshot without these documents has all texts of the journal.
    pub fn can_be_covered(&self, omitted: &BTreeSet<DocumentId>) -> bool {
        self.documents.iter().all(|id| !omitted.contains(id))
    }

    pub fn is_covered(&self) -> bool {
        self.is_covered.load(Ordering::Acquire)
    }
}

impl PartialEq for FinishedEdit {
    fn eq(&self, other: &Self) -> bool {
        self.journal == other.journal
    }
}

/// What the recovery files should hold.
#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    /// Unsaved edits of open documents, for this session's file, within
    /// [`MAX_RECOVERY_BYTES`].
    pub live: Vec<Live>,
    /// The edits whose journals have no text that this snapshot lacks.
    pub edits: Vec<FinishedEdit>,
    /// What should happen to each document of each adopted file, both in the order
    /// of [`Adopted`]. A file only ever loses documents, so it always fits where it
    /// was read from.
    pub adopted: Vec<Vec<Fate>>,
}

/// Compares identities instead of text so submitting an unchanged snapshot
/// stays cheap.
impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        (&self.edits, &self.adopted) == (&other.edits, &other.adopted)
            && self.live.len() == other.live.len()
            && (self.live.iter().zip(&other.live)).all(|(left, right)| left.key() == right.key())
    }
}

impl SessionFiles {
    pub(crate) fn new(own: Owned, abandoned: Vec<Owned>) -> Self {
        Self {
            own,
            abandoned,
            adopted: Vec::new(),
        }
    }

    /// Writes this session's file first, so live edits that replace adopted
    /// documents are durable before those go. Then removes from each adopted
    /// file the documents it still holds that the snapshot marks replaced or
    /// resolved, deleting the file once none remain. A document leaves its
    /// file only through a snapshot written here, so a pending, superseded or
    /// failed snapshot never removes anything; after a failed rewrite the
    /// file still holds it and the next snapshot tries again.
    pub(crate) fn save(&mut self, snapshot: &Snapshot) -> io::Result<()> {
        let mut file = file_of(snapshot.live.iter().map(Live::stored).collect());
        let edits = snapshot.edits.iter();
        file.finished_edits = edits.map(|edit| edit.journal.clone()).collect();
        self.own.store.save(&file)?;
        for edit in &snapshot.edits {
            edit.is_covered.store(true, Ordering::Release);
        }
        for (slot, fates) in self.adopted.iter_mut().zip(&snapshot.adopted) {
            let Some(adopted) = slot else { continue };
            let documents: Vec<_> = (adopted.documents.iter().zip(fates))
                .map(|(document, fate)| document.clone().filter(|_| *fate == Fate::Keep))
                .collect();
            let kept: Vec<_> = documents.iter().flatten().collect();
            if kept.is_empty() {
                adopted.owned.retire()?;
                *slot = None;
            } else if kept.len() < adopted.documents.iter().flatten().count() {
                let kept = kept.into_iter().map(|document| (**document).clone());
                adopted.owned.store.save(&file_of(kept.collect()))?;
                adopted.documents = documents;
            }
        }
        Ok(())
    }
}

/// This session's new recovery file and the files of interrupted sessions.
pub(crate) struct Sessions {
    pub own: Owned,
    pub abandoned: Vec<Owned>,
    /// Files that could not be inspected; they are left as they are.
    pub problems: Vec<String>,
}

/// Creates this session's recovery file in `directory` and takes over the
/// files of every session that has ended.
pub(crate) fn open(files: &Files, directory: &Path) -> io::Result<Sessions> {
    files.create_dir_all_synced(directory)?;
    let name = new_recovery_name();
    let own = Owned::claim(files, directory.join(name))?
        .ok_or_else(|| io::Error::other("a new recovery file is already locked"))?;
    let found = candidates(files, directory)?;
    Ok(take_over(files, own, found))
}

/// Recovery files, each with the files that saves of it have left unfinished.
type Candidates = BTreeMap<PathBuf, Vec<PathBuf>>;

/// The recovery files in `directory` and those whose lock exists without
/// them. A session creates its lock before its file.
fn candidates(files: &Files, directory: &Path) -> io::Result<Candidates> {
    let mut found = Candidates::new();
    for entry in files.read_dir(directory)? {
        let name = entry?.name;
        let Some(name) = name.to_str() else { continue };
        let (file, is_unfinished) = match name.split_once(UNFINISHED) {
            Some((file, _)) => (file, true),
            None => (name.strip_suffix(".lock").unwrap_or(name), false),
        };
        if is_recovery_name(file) {
            let unfinished = found.entry(directory.join(file)).or_default();
            unfinished.extend(is_unfinished.then(|| directory.join(name)));
        }
    }
    Ok(found)
}

/// Locks each candidate that no live session holds, then decides under the
/// lock: a file that exists was left by an interrupted session; a lock
/// without a file was left by one that never wrote, and only the lock goes.
/// What a crash left of a save goes as well.
fn take_over(files: &Files, own: Owned, candidates: Candidates) -> Sessions {
    let mut abandoned = Vec::new();
    let mut problems = Vec::new();
    for (path, unfinished) in candidates {
        if path == own.store.path() {
            continue;
        }
        let inspected = Owned::claim(files, path.clone()).and_then(|claimed| {
            let Some(claimed) = claimed else {
                return Ok(());
            };
            (unfinished.iter()).try_for_each(|path| remove(files, path))?;
            match files.metadata(&path) {
                Ok(_) => {
                    abandoned.push(claimed);
                    Ok(())
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    remove(files, &claimed.lock)
                }
                Err(error) => Err(error),
            }
        });
        if let Err(error) = inspected {
            problems.push(format!("Cannot inspect {}: {error}", path.display()));
        }
    }
    Sessions {
        own,
        abandoned,
        problems,
    }
}

/// Unsaved text from an interrupted session and the saved text it was based on.
#[derive(Clone, Debug, PartialEq)]
pub struct RecoveredText {
    /// The unsaved text.
    pub text: Rope,
    /// SHA-256 of the saved text the edits started from, in lowercase hex.
    pub baseline: String,
}

impl RecoveredText {
    /// Recovered `text` whose edits started from `saved`.
    pub fn new(text: Rope, saved: &Rope) -> Self {
        Self {
            text,
            baseline: digest(saved),
        }
    }

    /// Whether these edits started from `saved`.
    pub fn is_based_on(&self, saved: &Rope) -> bool {
        digest(saved) == self.baseline
    }
}

impl StoredDocument {
    /// The text in the form editors and sessions use.
    pub(crate) fn recovered(&self) -> RecoveredText {
        RecoveredText {
            text: Rope::from(self.text.as_str()),
            baseline: self.baseline.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use retrowork_host::files::{Access, Guarded, Memory};

    use super::*;
    use crate::{
        StateStore,
        recovery::{
            Adopted, RECOVERY_SCHEMA_VERSION, RecoveryFile, discard_superseded, is_digest, load,
        },
        workspace_edit::Handoff,
    };

    const HOME: &str = "/state";

    fn memory() -> Files {
        let files: Files = Arc::new(Memory::new());
        files.create_dir(Path::new(HOME)).unwrap();
        files
    }

    fn claim(files: &Files, name: &str) -> Owned {
        (Owned::claim(files, Path::new(HOME).join(name)).unwrap()).expect("nobody has the file")
    }

    fn document(text: &str) -> StoredDocument {
        StoredDocument {
            kind: "texts.text".into(),
            resource: "/source.txt".into(),
            opened_paths: vec![],
            baseline: digest(&Rope::from("saved")),
            text: text.into(),
            clean: false,
            superseded: false,
            instance: None,
            resource_sequence: None,
            origin: None,
            revision: None,
        }
    }

    #[test]
    fn retry_keeps_the_witness_that_suppresses_a_draft_at_a_former_path() {
        let memory = memory();
        let is_blocked = Arc::new(AtomicBool::new(false));
        let blocked = Arc::clone(&is_blocked);
        let disk: Files = Arc::new(Guarded::new(Files::clone(&memory), move |access, path| {
            let is_obsolete = path.ends_with("recovery-1-3.json");
            if access == Access::Change && is_obsolete && blocked.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::StorageFull.into());
            }
            Ok(())
        }));
        let origin = "recovery-1-1.json";
        let draft = |resource: &str, instance, revision, text: &str, clean| StoredDocument {
            resource: resource.into(),
            instance: Some(instance),
            revision: Some(revision),
            origin: Some(origin.into()),
            clean,
            ..document(text)
        };
        let mut files = [
            (
                "recovery-1-2.json",
                vec![draft("/new", 1, 2, "moved draft", false)],
            ),
            (
                "recovery-1-3.json",
                vec![draft("/old", 1, 1, "obsolete draft", false)],
            ),
            (
                "recovery-1-4.json",
                vec![
                    draft("/new", 2, 0, "", true),
                    draft("/kept", 3, 1, "", true),
                ],
            ),
            (
                "recovery-1-5.json",
                vec![draft("/kept", 3, 2, "newer draft", false)],
            ),
        ]
        .map(|(name, drafts)| {
            let owned = claim(&disk, name);
            let file = file_of(drafts);
            owned.store.save(&file).unwrap();
            (owned, file)
        });
        is_blocked.store(true, Ordering::Relaxed);
        assert!(discard_superseded(&mut files).is_err());
        drop(files);

        let mut files: Vec<_> = (open(&memory, Path::new(HOME)).unwrap().abandoned)
            .into_iter()
            .map(|mut owned| {
                let crate::LoadOutcome::Loaded(file) = load(&mut owned.store).unwrap() else {
                    panic!("expected an interrupted recovery file");
                };
                (owned, file)
            })
            .collect();
        discard_superseded(&mut files).unwrap();
        let offered: Vec<_> = files
            .iter()
            .flat_map(|(_, file)| file.documents.iter())
            .map(|document| document.text.as_str())
            .collect();
        assert_eq!(offered, ["newer draft"]);
    }

    /// Unsaved edits of one open document, numbered by `revision`.
    fn live(resource: &str, text: &str, revision: u64) -> Live {
        Live {
            document: DocumentId(1),
            resource_sequence: 1,
            kind: "texts.text".into(),
            resource: resource.into(),
            opened_paths: vec![],
            clean: false,
            unsaved: Unsaved {
                revision,
                baseline: 0,
                text: Rope::from(text),
                saved: Rope::from("saved"),
                stale_baseline: None,
            },
        }
    }

    /// The documents of every file another session could take over now.
    fn recoverable(files: &Files) -> Vec<StoredDocument> {
        let own = claim(files, "recovery-99-99.json");
        let mut documents = Vec::new();
        let found = candidates(files, Path::new(HOME)).unwrap();
        for mut abandoned in take_over(files, own, found).abandoned {
            let crate::LoadOutcome::Loaded(file) = load(&mut abandoned.store).unwrap() else {
                panic!("{} is readable", abandoned.store.path().display());
            };
            documents.extend(file.documents);
        }
        documents
    }

    /// The files of a new session after it has taken over what others left.
    fn adopt(files: &Files, handoffs: Vec<Handoff>) -> (SessionFiles, Adopted) {
        let sessions = open(files, Path::new(HOME)).unwrap();
        let mut session = SessionFiles::new(sessions.own, sessions.abandoned);
        let adopted = session.adopt(handoffs);
        (session, adopted)
    }

    fn texts(adopted: &Adopted) -> Vec<(usize, &str)> {
        let documents = adopted.documents.iter();
        documents
            .map(|(file, document)| (*file, document.text.as_str()))
            .collect()
    }

    #[test]
    fn a_transferred_document_leaves_its_adopted_file_once() {
        let files = memory();
        let of = |resource: &str, text| StoredDocument {
            resource: resource.into(),
            ..document(text)
        };
        let both = [
            of("/transferred", "restored text"),
            of("/unresolved", "waiting text"),
        ];
        let previous = claim(&files, "recovery-1-2.json");
        previous.store.save(&file_of(both.to_vec())).unwrap();
        drop(previous);

        let (mut session, adopted) = adopt(&files, Vec::new());
        assert_eq!(adopted.files, 1);
        assert_eq!(texts(&adopted), [(0, "restored text"), (0, "waiting text")]);
        for revision in 1..=6 {
            let snapshot = Snapshot {
                edits: Vec::new(),
                live: vec![live("/transferred", &format!("edit {revision}"), revision)],
                adopted: vec![vec![Fate::Replaced, Fate::Keep]],
            };
            session.save(&snapshot).unwrap();
        }
        // A later snapshot that wants it back does not bring it back.
        let snapshot = Snapshot {
            edits: Vec::new(),
            live: vec![live("/transferred", "edit 7", 7)],
            adopted: vec![vec![Fate::Keep, Fate::Keep]],
        };
        session.save(&snapshot).unwrap();
        let mut file = StateStore::new(&files, Path::new(HOME).join("recovery-1-2.json"));
        let crate::LoadOutcome::Loaded(file) = load(&mut file).unwrap() else {
            panic!("the adopted file is readable");
        };
        assert_eq!(file.documents, [both[1].clone()]);

        drop(session);
        let mut documents: Vec<_> = (recoverable(&files).into_iter())
            .map(|document| (document.resource, document.text))
            .collect();
        documents.sort();
        let expected = [("/transferred", "edit 7"), ("/unresolved", "waiting text")];
        assert_eq!(
            documents,
            expected.map(|(resource, text)| (resource.to_owned(), text.to_owned()))
        );
    }

    fn handoff(edit: &str, file: &str, text: &str) -> Handoff {
        Handoff {
            edit: edit.into(),
            session: "recovery-1-2.json".into(),
            file: file.into(),
            documents: vec![document(text)],
        }
    }

    #[test]
    fn the_texts_of_an_interrupted_edit_get_a_file_and_are_offered_until_they_are_resolved() {
        let files = memory();
        let left = || {
            vec![handoff(
                "workspace-edit-a",
                "recovery-1-9.json",
                "left text",
            )]
        };
        let (session, adopted) = adopt(&files, left());
        assert_eq!(texts(&adopted), [(0, "left text")]);
        assert_eq!(adopted.kept, ["workspace-edit-a"]);
        assert_eq!(adopted.notices, []);
        // The journal is still there after a crash, and its texts are not stored twice.
        drop(session);
        let (mut session, adopted) = adopt(&files, left());
        assert_eq!(
            (adopted.files, texts(&adopted)),
            (1, vec![(0, "left text")])
        );
        // Another session has them already.
        let (_, other) = adopt(&files, left());
        assert_eq!((other.files, other.kept.len()), (0, 1));

        let resolved = Snapshot {
            edits: Vec::new(),
            live: Vec::new(),
            adopted: vec![vec![Fate::Resolved]],
        };
        session.save(&resolved).unwrap();
        assert!(!files.exists(&Path::new(HOME).join("recovery-1-9.json")));
    }

    #[test]
    fn a_file_that_names_a_finished_edit_stays_until_the_next_one_does() {
        let files = memory();
        let previous = claim(&files, "recovery-1-2.json");
        let mut empty = file_of(Vec::new());
        empty.finished_edits = vec!["workspace-edit-a".into()];
        previous.store.save(&empty).unwrap();
        drop(previous);
        let left = || {
            vec![handoff(
                "workspace-edit-a",
                "recovery-1-9.json",
                "saved since",
            )]
        };

        // The texts are no news, however often RetroWork crashes on the way.
        for _ in 0..2 {
            let (_, adopted) = adopt(&files, left());
            assert_eq!((adopted.files, texts(&adopted)), (1, vec![]));
            assert_eq!(adopted.kept, ["workspace-edit-a"]);
        }
        let (mut session, adopted) = adopt(&files, left());
        let edit = FinishedEdit::new(adopted.kept[0].clone(), Vec::new());
        let snapshot = Snapshot {
            edits: vec![edit.clone()],
            live: Vec::new(),
            adopted: vec![Vec::new()],
        };
        assert!(!edit.is_covered());
        session.save(&snapshot).unwrap();
        assert!(edit.is_covered());
        assert!(!files.exists(&Path::new(HOME).join("recovery-1-2.json")));
        drop(session);
        // Without the journal nobody asks for the name any more.
        let (_, adopted) = adopt(&files, Vec::new());
        assert_eq!(adopted.files, 0);
        assert_eq!(recoverable(&files), []);
    }

    #[test]
    fn a_text_that_cannot_be_kept_leaves_its_journal() {
        let files = memory();
        let (_, adopted) = adopt(&files, vec![handoff("workspace-edit-a", "../x", "text")]);
        assert_eq!((adopted.files, adopted.kept.len()), (0, 0));
        let [notice] = &adopted.notices[..] else {
            panic!("{adopted:?}");
        };
        assert!(notice.is_warning && notice.message.contains("names no recovery file"));
    }

    #[test]
    fn a_digest_is_exactly_what_the_writer_produces() {
        assert!(is_digest(&digest(&Rope::from("saved"))));
        for malformed in [
            "",
            &"a".repeat(63),
            &"a".repeat(65),
            &"A".repeat(64),
            &"g".repeat(64),
        ] {
            assert!(!is_digest(malformed), "{malformed}");
        }
    }

    #[test]
    fn only_the_legacy_and_generated_session_names_are_recovery_files() {
        for name in [
            "recovery.json",
            "recovery-12-34.json",
            "recovery-0-1795117935731914923.json",
        ] {
            assert!(is_recovery_name(name), "{name}");
        }
        for name in [
            "recovery-notes.json",
            "recovery-1-x.json",
            "recovery-12.json",
            "recovery--1.json",
            "recovery-1-2-3.json",
            "recovery-1-2.json.lock",
            "recoveryfoo.json",
            "recovery.json.corrupt-1",
            "notes.json",
        ] {
            assert!(!is_recovery_name(name), "{name}");
        }
    }

    #[test]
    fn a_session_that_publishes_after_discovery_saw_its_lock_is_taken_over() {
        let files = memory();
        let owner = claim(&files, "recovery-1-2.json");
        // Discovery sees only the lock of a session that has not written yet.
        let found = candidates(&files, Path::new(HOME)).unwrap();
        let path = Path::new(HOME).join("recovery-1-2.json");
        assert!(found.keys().eq([&path]));
        // That session publishes its text and ends before discovery resumes.
        let published = file_of(vec![document("published")]);
        owner.store.save(&published).unwrap();
        drop(owner);

        let mut sessions = take_over(&files, claim(&files, "recovery-3-4.json"), found);
        assert!(sessions.problems.is_empty());
        let [abandoned] = &mut sessions.abandoned[..] else {
            panic!("the published file is taken over");
        };
        let crate::LoadOutcome::Loaded(file) = load(&mut abandoned.store).unwrap() else {
            panic!("the published file is read");
        };
        assert_eq!(file.documents, [document("published")]);
    }

    #[test]
    fn only_a_lock_without_a_file_is_removed_and_live_sessions_stay() {
        let files = memory();
        let live = claim(&files, "recovery-5-6.json");
        live.store.save(&file_of(vec![document("live")])).unwrap();
        drop(claim(&files, "recovery-7-8.json"));
        let own = claim(&files, "recovery-9-10.json");
        let found = candidates(&files, Path::new(HOME)).unwrap();
        let sessions = take_over(&files, own, found);
        assert!(sessions.abandoned.is_empty());
        let exists = |name: &str| files.exists(&Path::new(HOME).join(name));
        assert!(!exists("recovery-7-8.json.lock"));
        assert!(exists("recovery-5-6.json") && exists("recovery-5-6.json.lock"));
        drop(live);
    }

    #[test]
    fn what_a_crash_left_of_a_save_goes_once_the_session_has_ended() {
        let files = memory();
        let of = |name: &str| Path::new(HOME).join(name);
        let names = ["recovery-1-2.json", "recovery-3-4.json"];
        let live = claim(&files, names[0]);
        live.store.save(&file_of(vec![document("live")])).unwrap();
        drop(claim(&files, names[1]));
        for name in names {
            let unfinished = of(&format!("{name}{UNFINISHED}aB3dE6gH"));
            files.write(&unfinished, b"half a te").unwrap();
        }
        let other = of("notes.json.tmp-aB3dE6gH");
        files.write(&other, b"of another program").unwrap();

        let sessions = open(&files, Path::new(HOME)).unwrap();
        assert!(sessions.abandoned.is_empty() && sessions.problems.is_empty());
        let names = files.read_dir(Path::new(HOME)).unwrap();
        let mut names: Vec<_> = names
            .map(|entry| entry.unwrap().name.into_string().unwrap())
            .filter(|name| !sessions.own.lock.ends_with(name))
            .collect();
        names.sort();
        let left = [
            "notes.json.tmp-aB3dE6gH",
            "recovery-1-2.json",
            "recovery-1-2.json.lock",
            "recovery-1-2.json.tmp-aB3dE6gH",
        ];
        assert_eq!(names, left);
    }

    #[test]
    fn a_written_file_never_exceeds_the_read_limit_for_its_cost() {
        let worst = "\u{1}".repeat(1000);
        let document = StoredDocument {
            kind: worst.clone(),
            resource: worst.clone(),
            opened_paths: vec![],
            baseline: digest(&Rope::from("saved")),
            text: worst,
            clean: false,
            superseded: false,
            instance: None,
            resource_sequence: None,
            origin: None,
            revision: None,
        };
        assert_eq!(
            document.cost(),
            live_cost(&document.kind, &document.resource, 1000)
        );
        let file = RecoveryFile {
            schema: RECOVERY_SCHEMA_VERSION,
            documents: vec![document.clone(), document.clone()],
            finished_edits: Vec::new(),
        };
        let written = serde_json::to_vec_pretty(&file).unwrap().len() + 1;
        let empty = RecoveryFile {
            schema: RECOVERY_SCHEMA_VERSION,
            documents: vec![],
            finished_edits: Vec::new(),
        };
        assert!(serde_json::to_vec_pretty(&empty).unwrap().len() < 1024);
        assert!(written as u64 <= 6 * 2 * document.cost() as u64 + 1024);
        assert!(written > 5 * 3000, "control characters were escaped");
    }

    #[test]
    fn the_baseline_digest_identifies_the_saved_text_across_chunk_boundaries() {
        let long = "x".repeat(100_000);
        let mut built = Rope::from(&long[..50_000]);
        built.insert(50_000, &long[50_000..]);
        let recovered = RecoveredText::new(Rope::from("edited"), &Rope::from(long.as_str()));
        assert!(recovered.is_based_on(&built));
        assert!(!recovered.is_based_on(&Rope::from("other")));
        assert_eq!(
            digest(&Rope::from("")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
