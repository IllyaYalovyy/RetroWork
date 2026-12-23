//! Crash recovery of unsaved document text.
//!
//! While documents have unsaved edits, a background writer keeps their text in
//! a recovery file that belongs to this session. The file is replaced
//! atomically, readable only by its owner, never touches the documents' own
//! files and holds at most [`MAX_RECOVERY_BYTES`]. Each session holds a lock
//! while it owns the recovery file. Once another session can take the lock,
//! it can offer the stored text for restoring or discarding.

use std::{
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ropey::Rope;
use serde::{Deserialize, Serialize};

use crate::{DocumentId, StateStore, document_file::digest};

/// Version of the recovery file's layout.
pub const RECOVERY_SCHEMA_VERSION: u32 = 1;

/// Most bytes one recovery file holds, counting each document's text, names
/// and digest plus a fixed allowance. Documents that do not fit are
/// left out and reported; a stored file over the limit is set aside.
pub const MAX_RECOVERY_BYTES: usize = 32 * 1024 * 1024;

/// Shortest time between two recovery writes while edits keep arriving.
pub(crate) const RECOVERY_INTERVAL: Duration = Duration::from_millis(500);

/// Counted for each document beyond its strings: field names, quotes and
/// indentation, which take about 100 bytes once written.
const DOCUMENT_ALLOWANCE: usize = 192;

/// Length of a digest in lowercase hex.
const DIGEST_LEN: usize = 64;

/// Largest recovery file that is read; a larger file is set aside. JSON
/// writes any byte in at most six (`\u0001`), and six allowances cover a
/// document's layout, so everything [`MAX_RECOVERY_BYTES`] admits fits, with
/// 1 KiB for the file's own layout.
pub(crate) const MAX_FILE_BYTES: u64 = 6 * MAX_RECOVERY_BYTES as u64 + 1024;

/// The bytes one document counts against [`MAX_RECOVERY_BYTES`].
pub(crate) fn cost(kind: &str, resource: &str, baseline: usize, text: usize) -> usize {
    kind.len() + resource.len() + baseline + text + DOCUMENT_ALLOWANCE
}

/// The cost of unsaved edits that will be stored with a digest.
pub(crate) fn live_cost(kind: &str, resource: &str, text: usize) -> usize {
    cost(kind, resource, DIGEST_LEN, text)
}

/// Counts the text and delimiters of remembered aliases.
pub(crate) fn aliases_cost(paths: &[String]) -> usize {
    paths.iter().map(|path| path.len() + 3).sum()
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

/// One document's unsaved text as stored in the recovery file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct StoredDocument {
    pub kind: String,
    pub resource: String,
    /// Whether `resource` is the key its document was opened under. Drafts that
    /// predate document keys hold whatever spelling was typed, so restoring
    /// them cannot require the opened document's key to match.
    #[serde(default)]
    pub keyed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opened_paths: Vec<String>,
    /// SHA-256 of the saved text the edits started from, in lowercase hex.
    pub baseline: String,
    pub text: String,
    /// A version that supersedes earlier drafts but has no text to offer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clean: bool,
    /// The payload was retired, but this version still orders other records.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub superseded: bool,
    /// The tab instance within the originating session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<u64>,
    /// Orders assignments and vacancies of a resource within one session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_sequence: Option<u64>,
    /// The session file name when a journal hands the draft off in a separate file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// Orders snapshots within one tab instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
}

impl StoredDocument {
    /// Orders versions within one tab, with a fallback for older recovery files.
    pub(crate) fn version(&self) -> (Option<u64>, Option<u64>) {
        (self.instance, self.revision)
    }

    /// What this document counts against [`MAX_RECOVERY_BYTES`].
    pub(crate) fn cost(&self) -> usize {
        cost(
            &self.kind,
            &self.resource,
            self.baseline.len(),
            self.text.len(),
        ) + aliases_cost(&self.opened_paths)
    }

    /// The text in the form editors and sessions use.
    pub(crate) fn recovered(&self) -> RecoveredText {
        RecoveredText {
            text: Rope::from(self.text.as_str()),
            baseline: self.baseline.clone(),
        }
    }
}

/// The layout of the recovery file.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct RecoveryFile {
    pub schema: u32,
    #[serde(default)]
    pub documents: Vec<StoredDocument>,
    /// Completed edits covered by this snapshot, awaiting journal deletion.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub finished_edits: Vec<String>,
}

/// The unsaved edits of one open document.
#[derive(Clone, Debug)]
pub(crate) struct Live {
    pub document: DocumentId,
    pub resource_sequence: u64,
    pub kind: String,
    pub resource: String,
    pub opened_paths: Vec<String>,
    pub unsaved: crate::document_session::Unsaved,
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
            keyed: true,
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

/// What the recovery files should hold.
#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    /// Unsaved edits of open documents, for this session's file, within
    /// [`MAX_RECOVERY_BYTES`].
    pub live: Vec<Live>,
    pub edits: Vec<crate::workspace_recovery::Pending>,
    /// Every document of each adopted file, by the file's position, with what
    /// should happen to it. A file only ever loses documents, so it always
    /// fits where it was read from.
    pub adopted: Vec<Vec<(Arc<StoredDocument>, Fate)>>,
}

/// Compares identities instead of text so submitting an unchanged snapshot
/// stays cheap.
impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        type Documents = Vec<(Arc<StoredDocument>, Fate)>;
        let same_documents = |left: &Documents, right: &Documents| {
            left.len() == right.len()
                && (left.iter().zip(right)).all(|((left, left_fate), (right, right_fate))| {
                    Arc::ptr_eq(left, right) && left_fate == right_fate
                })
        };
        self.edits == other.edits
            && self.live.len() == other.live.len()
            && self
                .live
                .iter()
                .zip(&other.live)
                .all(|(left, right)| left.key() == right.key())
            && self.adopted.len() == other.adopted.len()
            && (self.adopted.iter().zip(&other.adopted))
                .all(|(left, right)| same_documents(left, right))
    }
}

/// A recovery file holding `documents`.
pub(crate) fn file_of(documents: Vec<StoredDocument>) -> RecoveryFile {
    RecoveryFile {
        schema: RECOVERY_SCHEMA_VERSION,
        documents,
        finished_edits: Vec::new(),
    }
}

/// Reads the recovery file following [`StateStore::load`]'s rules. A file
/// this version's writer could not have written, because it holds more than
/// [`MAX_RECOVERY_BYTES`] or a baseline that is not a digest, is set aside
/// like any file that cannot be understood.
pub(crate) fn load(store: &mut StateStore) -> io::Result<crate::LoadOutcome<RecoveryFile>> {
    let outcome = store.load_versioned::<RecoveryFile>(RECOVERY_SCHEMA_VERSION, MAX_FILE_BYTES)?;
    let crate::LoadOutcome::Loaded(file) = &outcome else {
        return Ok(outcome);
    };
    if file
        .documents
        .iter()
        .map(StoredDocument::cost)
        .sum::<usize>()
        > MAX_RECOVERY_BYTES
    {
        return store.quarantine(format!(
            "holds more than the {} MiB recovery limit",
            MAX_RECOVERY_BYTES >> 20
        ));
    }
    if !file
        .documents
        .iter()
        .all(|document| is_digest(&document.baseline))
    {
        return store.quarantine("a baseline is not a SHA-256 digest".to_owned());
    }
    Ok(outcome)
}

/// Whether `text` has the form [`digest`] writes: 64 lowercase hex digits.
fn is_digest(text: &str) -> bool {
    text.len() == DIGEST_LEN
        && (text.bytes()).all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The recovery file of a session that wrote it without a lock.
const LEGACY_NAME: &str = "recovery.json";

/// Whether `name` is a recovery file this platform writes: the legacy
/// `recovery.json` or a session's `recovery-<pid>-<nanoseconds>.json`. Other
/// files in the directory are never opened, moved or deleted.
pub(crate) fn is_recovery_name(name: &str) -> bool {
    let decimal = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    name == LEGACY_NAME
        || name
            .strip_prefix("recovery-")
            .and_then(|rest| rest.strip_suffix(".json"))
            .and_then(|rest| rest.split_once('-'))
            .is_some_and(|(pid, time)| decimal(pid) && decimal(time))
}

/// A recovery file and the lock that makes this process its only user.
pub(crate) struct Owned {
    pub store: StateStore,
    lock: PathBuf,
    held: File,
}

impl Owned {
    /// Takes the lock of the recovery file at `path` without waiting.
    /// Returns `None` while a live process holds it.
    pub(crate) fn claim(path: PathBuf) -> io::Result<Option<Self>> {
        let mut lock = path.clone().into_os_string();
        lock.push(".lock");
        let lock = PathBuf::from(lock);
        let held = crate::state::owner_only()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock)?;
        match held.try_lock() {
            Ok(()) => Ok(Some(Self {
                store: StateStore::new(path),
                lock,
                held,
            })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    /// Deletes the file, then its lock. Call it only once no text exists
    /// solely in this file.
    pub fn retire(&self) -> io::Result<()> {
        remove(self.store.path())?;
        remove(&self.lock)
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // A child between fork and exec can still hold a copy of the handle.
        // Unlock now so the next session can adopt the file immediately.
        let _ = self.held.unlock();
    }
}

/// Removes `path`, accepting that it is already gone.
fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Retires superseded drafts before offering them. A draft must be current
/// both for its tab and for the resource it occupied. The winning copy stays
/// on disk throughout the rewrites.
pub(crate) fn discard_superseded(files: &mut [(Owned, RecoveryFile)]) -> io::Result<()> {
    use std::collections::HashMap;

    let mut by_tab = HashMap::new();
    let mut by_path = HashMap::new();
    let mut keep: Vec<Vec<bool>> = files
        .iter()
        .map(|(_, file)| vec![true; file.documents.len()])
        .collect();
    for (file_index, (owned, file)) in files.iter().enumerate() {
        let name = owned
            .store
            .path()
            .file_name()
            .and_then(|name| name.to_str());
        for (index, document) in file.documents.iter().enumerate() {
            if document.clean || document.superseded {
                keep[file_index][index] = false;
            }
            let (Some(origin), Some(instance)) =
                (document.origin.as_deref().or(name), document.instance)
            else {
                continue;
            };
            let candidate = ((document.version(), document.clean), file_index, index);
            let tab = by_tab.entry((origin, instance)).or_insert(candidate);
            *tab = (*tab).max(candidate);
            let assignment = (document.resource_sequence, candidate);
            let path = by_path
                .entry((origin, document.kind.as_str(), document.resource.as_str()))
                .or_insert(assignment);
            *path = (*path).max(assignment);
        }
    }
    for (file_index, (owned, file)) in files.iter().enumerate() {
        let name = owned
            .store
            .path()
            .file_name()
            .and_then(|name| name.to_str());
        for (index, document) in file.documents.iter().enumerate() {
            let Some(origin) = document.origin.as_deref().or(name) else {
                continue;
            };
            let path = by_path.get(&(origin, document.kind.as_str(), document.resource.as_str()));
            if let Some(instance) = document.instance {
                let candidate = ((document.version(), document.clean), file_index, index);
                let assignment = (document.resource_sequence, candidate);
                keep[file_index][index] &=
                    by_tab[&(origin, instance)] == candidate && path == Some(&assignment);
            } else if path.is_some() {
                keep[file_index][index] = false;
            }
        }
    }
    // A record that loses at one key can still suppress older versions at
    // the other. Retain its ordering information until all obsolete text is gone.
    for ((owned, file), flags) in files.iter_mut().zip(&keep) {
        let mut changed = false;
        for (document, keep) in file.documents.iter_mut().zip(flags) {
            if !keep && !document.clean && !document.superseded {
                document.superseded = true;
                document.text.clear();
                changed = true;
            }
        }
        if changed {
            owned.store.save(file)?;
        }
    }
    // The writer can now remove the markers as it resolves the offered text.
    for ((_, file), flags) in files.iter_mut().zip(keep) {
        let mut flags = flags.into_iter();
        file.documents.retain(|_| flags.next().unwrap());
    }
    Ok(())
}

/// An interrupted session's file and how many documents it holds now.
struct Adopted {
    owned: Owned,
    /// The documents the file holds now. A document leaves it once and never
    /// returns, whatever later snapshots say.
    holds: Vec<Arc<StoredDocument>>,
}

/// This session's recovery file and the interrupted sessions' files it took
/// over. An adopted file keeps its text until each document is resolved, so
/// adopting never moves text into a file that could exceed the limit.
/// Dropping this releases every lock.
pub(crate) struct Files {
    own: Owned,
    adopted: Vec<Option<Adopted>>,
}

impl Files {
    /// `adopted` pairs each taken-over file with the documents read from it,
    /// in the order [`Snapshot::adopted`] refers to them.
    pub(crate) fn new(own: Owned, adopted: Vec<(Owned, Vec<Arc<StoredDocument>>)>) -> Self {
        let adopted = (adopted.into_iter())
            .map(|(owned, holds)| Some(Adopted { owned, holds }))
            .collect();
        Self { own, adopted }
    }

    /// Writes this session's file first, so live edits that replace adopted
    /// documents are durable before those go. Then removes from each adopted
    /// file the documents it still holds that the snapshot marks replaced or
    /// resolved, deleting the file once none remain. A document leaves its
    /// file only through a snapshot written here, so a pending, superseded or
    /// failed snapshot never removes anything; after a failed rewrite the
    /// file still holds it and the next snapshot tries again.
    pub(crate) fn save(&mut self, snapshot: &Snapshot) -> io::Result<()> {
        let live = snapshot.live.iter().map(Live::stored).collect();
        let mut file = file_of(live);
        file.finished_edits = snapshot
            .edits
            .iter()
            .filter(|edit| !edit.done())
            .map(|edit| edit.id.clone())
            .collect();
        self.own.store.save(&file)?;
        for edit in &snapshot.edits {
            edit.retire()?;
        }
        for (slot, wanted) in self.adopted.iter_mut().zip(&snapshot.adopted) {
            let Some(adopted) = slot else { continue };
            let leaving = |document: &Arc<StoredDocument>| {
                (wanted.iter())
                    .any(|(wanted, fate)| *fate != Fate::Keep && Arc::ptr_eq(wanted, document))
            };
            let keep: Vec<_> = (adopted.holds.iter())
                .filter(|document| !leaving(document))
                .cloned()
                .collect();
            if keep.len() == adopted.holds.len() {
                continue;
            }
            if keep.is_empty() {
                adopted.owned.retire()?;
                *slot = None;
            } else {
                let documents = keep.iter().map(|document| (**document).clone()).collect();
                adopted.owned.store.save(&file_of(documents))?;
                adopted.holds = keep;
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

/// Names a recovery file for a new session or a journal's draft handoff.
pub(crate) fn new_recovery_name() -> String {
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("recovery-{}-{started}.json", std::process::id())
}

/// Creates this session's recovery file in `directory` and takes over the
/// files of every session that has ended.
pub(crate) fn open(directory: &Path) -> io::Result<Sessions> {
    fs::create_dir_all(directory)?;
    let name = new_recovery_name();
    let own = Owned::claim(directory.join(name))?
        .ok_or_else(|| io::Error::other("a new recovery file is already locked"))?;
    let found = candidates(directory)?;
    Ok(take_over(own, found))
}

/// The recovery files in `directory` and those whose lock exists without
/// them, in name order. A session creates its lock before its file.
fn candidates(directory: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = std::collections::BTreeSet::new();
    for entry in fs::read_dir(directory)? {
        let name = entry?.file_name();
        let Some(name) = name.to_str() else { continue };
        let file = name.strip_suffix(".lock").unwrap_or(name);
        if is_recovery_name(file) {
            found.insert(directory.join(file));
        }
    }
    Ok(found.into_iter().collect())
}

/// Locks each candidate that no live session holds, then decides under the
/// lock: a file that exists was left by an interrupted session; a lock
/// without a file was left by one that never wrote, and only the lock goes.
fn take_over(own: Owned, candidates: Vec<PathBuf>) -> Sessions {
    let mut abandoned = Vec::new();
    let mut problems = Vec::new();
    for path in candidates {
        if path == own.store.path() {
            continue;
        }
        let inspected = Owned::claim(path.clone()).and_then(|claimed| {
            let Some(claimed) = claimed else {
                return Ok(());
            };
            if path.try_exists()? {
                abandoned.push(claimed);
                Ok(())
            } else {
                remove(&claimed.lock)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn document(text: &str) -> StoredDocument {
        StoredDocument {
            kind: "texts.text".into(),
            resource: "/source.txt".into(),
            keyed: true,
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
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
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
            let owned = Owned::claim(root.join(name)).unwrap().unwrap();
            let file = file_of(drafts);
            owned.store.save(&file).unwrap();
            (owned, file)
        });
        let blocked = files[1].0.store.path().to_owned();
        let saved = root.join("unreconciled");
        let original = blocked.clone();
        let checkpoint = saved.clone();
        files[1].0.store = StateStore::new(&blocked).before_save(move || {
            fs::rename(&original, &checkpoint).unwrap();
            fs::create_dir(&original).unwrap();
        });

        assert!(discard_superseded(&mut files).is_err());
        fs::remove_dir(&blocked).unwrap();
        fs::rename(saved, blocked).unwrap();
        drop(files);

        let mut files: Vec<_> = open(root)
            .unwrap()
            .abandoned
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
            unsaved: crate::document_session::Unsaved {
                revision,
                baseline: 0,
                text: Rope::from(text),
                saved: Rope::from("saved"),
                stale_baseline: None,
            },
        }
    }

    /// The documents of every file another session could take over now.
    fn recoverable(directory: &Path) -> Vec<StoredDocument> {
        let own = Owned::claim(directory.join("recovery-99-99.json"))
            .unwrap()
            .unwrap();
        let mut documents = Vec::new();
        for mut abandoned in take_over(own, candidates(directory).unwrap()).abandoned {
            let crate::LoadOutcome::Loaded(file) = load(&mut abandoned.store).unwrap() else {
                panic!("{} is readable", abandoned.store.path().display());
            };
            documents.extend(file.documents);
        }
        documents
    }

    #[test]
    fn a_transferred_document_leaves_its_adopted_file_once() {
        let directory = tempfile::tempdir().unwrap();
        let transferred = Arc::new(StoredDocument {
            resource: "/transferred".into(),
            ..document("restored text")
        });
        let unresolved = Arc::new(StoredDocument {
            resource: "/unresolved".into(),
            ..document("waiting text")
        });
        let previous = Owned::claim(directory.path().join("recovery-1-2.json"))
            .unwrap()
            .unwrap();
        let both = vec![(*transferred).clone(), (*unresolved).clone()];
        previous.store.save(&file_of(both)).unwrap();
        drop(previous);
        let own = Owned::claim(directory.path().join("recovery-3-4.json"))
            .unwrap()
            .unwrap();
        let mut sessions = take_over(own, candidates(directory.path()).unwrap());
        let adopted = sessions.abandoned.pop().unwrap();
        let read = vec![Arc::clone(&transferred), Arc::clone(&unresolved)];
        let mut files = Files::new(sessions.own, vec![(adopted, read)]);
        let snapshot = |revision: u64| Snapshot {
            edits: Vec::new(),
            live: vec![live("/transferred", &format!("edit {revision}"), revision)],
            adopted: vec![vec![
                (Arc::clone(&transferred), Fate::Replaced),
                (Arc::clone(&unresolved), Fate::Keep),
            ]],
        };

        files.save(&snapshot(1)).unwrap();
        let references = Arc::strong_count(&transferred);
        for revision in 2..=6 {
            files.save(&snapshot(revision)).unwrap();
            assert_eq!(
                Arc::strong_count(&transferred),
                references,
                "write {revision}"
            );
        }
        let mut adopted_file = StateStore::new(directory.path().join("recovery-1-2.json"));
        let crate::LoadOutcome::Loaded(file) = load(&mut adopted_file).unwrap() else {
            panic!("the adopted file is readable");
        };
        assert_eq!(file.documents, [(*unresolved).clone()]);

        drop(files);
        let mut documents: Vec<_> = (recoverable(directory.path()).into_iter())
            .map(|document| (document.kind, document.resource, document.text))
            .collect();
        documents.sort();
        let kind = || "texts.text".to_owned();
        assert_eq!(
            documents,
            [
                (kind(), "/transferred".to_owned(), "edit 6".to_owned()),
                (kind(), "/unresolved".to_owned(), "waiting text".to_owned()),
            ]
        );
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
        let directory = tempfile::tempdir().unwrap();
        let owner = Owned::claim(directory.path().join("recovery-1-2.json"))
            .unwrap()
            .unwrap();
        // Discovery sees only the lock of a session that has not written yet.
        let found = candidates(directory.path()).unwrap();
        assert_eq!(found, [directory.path().join("recovery-1-2.json")]);
        // That session publishes its text and ends before discovery resumes.
        owner
            .store
            .save(&file_of(vec![document("published")]))
            .unwrap();
        drop(owner);

        let own = Owned::claim(directory.path().join("recovery-3-4.json"))
            .unwrap()
            .unwrap();
        let mut sessions = take_over(own, found);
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
    fn ending_a_session_releases_its_lock_even_if_a_child_has_the_descriptor() {
        let directory = tempfile::tempdir().unwrap();
        let owner = open(directory.path()).unwrap().own;
        owner
            .store
            .save(&file_of(vec![document("unsaved")]))
            .unwrap();
        // A forked child holds the same open file description until exec.
        let inherited = owner.held.try_clone().unwrap();
        assert!(open(directory.path()).unwrap().abandoned.is_empty());

        drop(owner);
        let mut reopened = open(directory.path()).unwrap();
        let [abandoned] = &mut reopened.abandoned[..] else {
            panic!("the ended session should be discoverable while its descriptor is still open");
        };
        let crate::LoadOutcome::Loaded(file) = load(&mut abandoned.store).unwrap() else {
            panic!("the next session should read the recovery file");
        };
        assert_eq!(file.documents, [document("unsaved")]);
        drop(inherited);
    }

    #[test]
    fn only_a_lock_without_a_file_is_removed_and_live_sessions_stay() {
        let directory = tempfile::tempdir().unwrap();
        let live = Owned::claim(directory.path().join("recovery-5-6.json"))
            .unwrap()
            .unwrap();
        live.store.save(&file_of(vec![document("live")])).unwrap();
        let orphan = Owned::claim(directory.path().join("recovery-7-8.json"))
            .unwrap()
            .unwrap();
        drop(orphan);
        let own = Owned::claim(directory.path().join("recovery-9-10.json"))
            .unwrap()
            .unwrap();
        let sessions = take_over(own, candidates(directory.path()).unwrap());
        assert!(sessions.abandoned.is_empty());
        assert!(!directory.path().join("recovery-7-8.json.lock").exists());
        assert!(directory.path().join("recovery-5-6.json").is_file());
        assert!(directory.path().join("recovery-5-6.json.lock").is_file());
        drop(live);
    }

    #[test]
    fn a_written_file_never_exceeds_the_read_limit_for_its_cost() {
        let worst = "\u{1}".repeat(1000);
        let document = StoredDocument {
            kind: worst.clone(),
            resource: worst.clone(),
            keyed: true,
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
