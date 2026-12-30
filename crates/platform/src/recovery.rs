//! Crash recovery of unsaved document text.
//!
//! While documents have unsaved edits, a background writer keeps their text in
//! a recovery file that belongs to this session. The file is replaced
//! atomically, readable only by its owner, never touches the documents' own
//! files and holds at most [`MAX_RECOVERY_BYTES`]. Each session holds a lock
//! while it owns the recovery file. Once another session can take the lock,
//! it can offer the stored text for restoring or discarding.

use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

use retrowork_host::{
    files::{File, Files, Open},
    place::Place,
    work::{Lost, Question},
};
use serde::{Deserialize, Serialize};

use crate::{StateStore, workspace_edit::Handoff};

#[cfg(feature = "window")]
mod session;

#[cfg(feature = "window")]
pub(crate) use session::*;
#[cfg(feature = "window")]
pub use session::{RecoveredText, Unsaved};

/// Version of the recovery file's layout.
pub const RECOVERY_SCHEMA_VERSION: u32 = 1;

/// Most bytes one recovery file holds, counting each document's text, names
/// and digest plus a fixed allowance. Documents that do not fit are
/// left out and reported; a stored file over the limit is set aside.
pub const MAX_RECOVERY_BYTES: usize = 32 * 1024 * 1024;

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
#[cfg_attr(
    not(feature = "window"),
    expect(dead_code, reason = "only a session with a window writes it again")
)]
struct AdoptedFile {
    #[cfg_attr(
        not(feature = "window"),
        expect(dead_code, reason = "sessions with a window save")
    )]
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

/// Names a recovery file for a new session or a journal's draft handoff.
pub(crate) fn new_recovery_name() -> String {
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("recovery-{}-{started}.json", std::process::id())
}

/// Counts the text and delimiters of remembered aliases.
pub(crate) fn aliases_cost(paths: &[String]) -> usize {
    paths.iter().map(|path| path.len() + 3).sum()
}
