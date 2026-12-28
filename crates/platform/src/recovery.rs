//! Crash recovery of unsaved document text.
//!
//! While documents have unsaved edits, a background writer keeps their text in
//! a recovery file that belongs to this session. The file is replaced
//! atomically, readable only by its owner, never touches the documents' own
//! files and holds at most [`MAX_RECOVERY_BYTES`]. Each session holds a lock
//! while it owns the recovery file. Once another session can take the lock,
//! it can offer the stored text for restoring or discarding.

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use retrowork_host::{
    files::{File, Files, Open},
    place::Place,
    work::{Lost, Question},
};
use ropey::Rope;
use serde::{Deserialize, Serialize};

use crate::{
    DocumentId, StateStore, document_file::digest, state::UNFINISHED, workspace_edit::Handoff,
};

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
    /// The journals of edits whose texts this file has as well.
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
    files: Files,
    lock: PathBuf,
    /// Keeps the lock.
    _held: File,
}

impl Owned {
    /// Takes the lock of the recovery file at `path` without waiting.
    /// Returns `None` while a live process holds it.
    pub(crate) fn claim(files: &Files, path: PathBuf) -> io::Result<Option<Self>> {
        let mut lock = path.clone().into_os_string();
        lock.push(".lock");
        let lock = PathBuf::from(lock);
        let held = files.open_with(&lock, Open::change().or_create().with_mode(0o600))?;
        if !held.try_lock()? {
            return Ok(None);
        }
        Ok(Some(Self {
            store: StateStore::new(files, path),
            files: Files::clone(files),
            lock,
            _held: held,
        }))
    }

    /// Keeps the texts of a journal in a recovery file beside this one. `None` when
    /// another session has taken them already.
    fn keep_beside(&self, handoff: Handoff) -> io::Result<Option<(Self, RecoveryFile)>> {
        if !is_recovery_name(&handoff.file) {
            return Err(io::Error::other("its journal names no recovery file"));
        }
        let path = self.store.path().with_file_name(&handoff.file);
        let Some(owned) = Self::claim(&self.files, path)? else {
            return Ok(None);
        };
        let file = file_of(handoff.documents);
        owned.store.save(&file)?;
        Ok(Some((owned, file)))
    }

    /// Deletes the file, then its lock. Call it only once no text exists
    /// solely in this file.
    pub fn retire(&self) -> io::Result<()> {
        remove(&self.files, self.store.path())?;
        remove(&self.files, &self.lock)
    }
}

/// Removes `path`, accepting that it is already gone.
fn remove(files: &Files, path: &Path) -> io::Result<()> {
    match files.remove_file(path) {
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

/// Something to tell the user about what earlier sessions have left.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Notice {
    pub message: String,
    pub is_warning: bool,
}

impl Notice {
    pub fn warning(message: impl ToString) -> Self {
        Self {
            message: message.to_string(),
            is_warning: true,
        }
    }
}

/// The file of an ended session, and the documents that it still holds.
struct AdoptedFile {
    owned: Owned,
    /// In the order in which they were read. A document leaves the file once and
    /// never returns, whatever later snapshots say.
    documents: Vec<Option<Arc<StoredDocument>>>,
}

/// This session's recovery file and those of ended sessions that it took over. An
/// adopted file keeps its text until each document is resolved, so adopting never
/// moves text into a file that could exceed the limit. Dropping this releases
/// every lock.
pub(crate) struct SessionFiles {
    own: Owned,
    /// Files that nobody has read yet.
    abandoned: Vec<Owned>,
    adopted: Vec<Option<AdoptedFile>>,
}

/// Shares the files with the writer. `None` once the locks are released.
pub(crate) type SharedFiles = Arc<Mutex<Option<SessionFiles>>>;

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

    /// Takes over what ended sessions have left, and the texts from the journals of
    /// interrupted edits, which get files of their own first.
    fn adopt(&mut self, handoffs: Vec<Handoff>) -> Adopted {
        let mut adopted = Adopted::default();
        let mut loaded: Vec<_> = (std::mem::take(&mut self.abandoned).into_iter())
            .filter_map(|owned| read_abandoned(owned, &mut adopted.notices))
            .collect();
        for handoff in handoffs {
            let edit = handoff.edit.clone();
            let is_known = (loaded.iter()).any(|(owned, file)| {
                file.finished_edits.contains(&edit)
                    || owned.store.path().file_name() == Some(handoff.file.as_ref())
            });
            if !is_known {
                match self.own.keep_beside(handoff) {
                    Ok(kept) => loaded.extend(kept),
                    Err(error) => {
                        adopted.notices.push(Notice::warning(format!(
                            "Cannot keep the unsaved changes of an interrupted edit: {error}. The next start tries it again"
                        )));
                        continue;
                    }
                }
            }
            adopted.kept.push(edit);
        }
        if let Err(error) = discard_superseded(&mut loaded) {
            adopted.notices.push(Notice::warning(format!(
                "Cannot prepare the unsaved changes of earlier sessions: {error}. They stay on the disk"
            )));
            return adopted;
        }
        for (owned, file) in loaded {
            // Such a file stays until this session's file names the edits.
            let names_edits = (file.finished_edits.iter()).any(|edit| adopted.kept.contains(edit));
            if file.documents.is_empty() && !names_edits {
                retire(&owned, &mut adopted.notices);
                continue;
            }
            let documents: Vec<_> = file.documents.into_iter().map(Arc::new).collect();
            let position = self.adopted.len();
            (adopted.documents)
                .extend((documents.iter()).map(|document| (position, Arc::clone(document))));
            self.adopted.push(Some(AdoptedFile {
                owned,
                documents: documents.into_iter().map(Some).collect(),
            }));
        }
        adopted.files = self.adopted.len();
        adopted
    }
}

fn retire(owned: &Owned, notices: &mut Vec<Notice>) {
    if let Err(error) = owned.retire() {
        let path = owned.store.path().display();
        notices.push(Notice::warning(format!("Cannot remove {path}: {error}")));
    }
}

/// Reads the file of an ended session. One that cannot be read safely stays as it is.
fn read_abandoned(mut owned: Owned, notices: &mut Vec<Notice>) -> Option<(Owned, RecoveryFile)> {
    use crate::LoadOutcome;

    let path = owned.store.path().display().to_string();
    let message = match load(&mut owned.store) {
        Ok(LoadOutcome::Loaded(file)) => return Some((owned, file)),
        Ok(LoadOutcome::Fresh) => {
            retire(&owned, notices);
            return None;
        }
        Ok(LoadOutcome::Quarantined { moved_to, reason }) => {
            retire(&owned, notices);
            format!(
                "Unsaved changes at {path} could not be read ({reason}). They were kept as {} and nothing was restored.",
                moved_to.display()
            )
        }
        Ok(LoadOutcome::NewerSchema { found }) => format!(
            "Unsaved changes at {path} were written by a newer version (schema {found}). They were left untouched."
        ),
        Err(error) => {
            format!("Could not read unsaved changes at {path}: {error}. They were left untouched.")
        }
    };
    notices.push(Notice::warning(message));
    None
}

/// Takes over the unsaved texts that ended sessions have left.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct AdoptDrafts {
    /// Texts from the journals of interrupted edits.
    pub handoffs: Vec<Handoff>,
}

/// The unsaved texts that ended sessions have left.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Adopted {
    /// How many files have them.
    pub files: usize,
    /// The documents file by file, each with the position of its file.
    pub documents: Vec<(usize, Arc<StoredDocument>)>,
    pub notices: Vec<Notice>,
    /// The journals whose texts are kept now.
    pub kept: Vec<String>,
}

impl Question for AdoptDrafts {
    const NAME: &'static str = "adopt drafts";
    type Answer = Adopted;

    fn answer(self, place: &Place) -> Adopted {
        let Some(files) = place.shared::<SharedFiles>().next() else {
            return Adopted::default();
        };
        let mut files = files.lock().unwrap_or_else(PoisonError::into_inner);
        // Without files the window is closing.
        (files.as_mut()).map_or_else(Adopted::default, |files| files.adopt(self.handoffs))
    }

    fn lost(lost: Lost) -> Adopted {
        let message = format!("Cannot read the unsaved changes of earlier sessions: {lost}");
        Adopted {
            notices: vec![Notice::warning(message)],
            ..Adopted::default()
        }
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

#[cfg(test)]
mod tests {
    use retrowork_host::files::{Access, Guarded, Memory};

    use super::*;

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
