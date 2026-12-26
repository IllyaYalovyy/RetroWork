//! Durable rollback for workspace edits with disk changes.

use std::{
    collections::BTreeSet,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use serde::{Deserialize, Serialize};

use crate::{
    DocumentId, LoadOutcome, StateStore,
    document_file::{DocumentFile, FileError, FileIdentity},
    recovery::{self, MAX_RECOVERY_BYTES, Owned, StoredDocument},
};

const SCHEMA: u32 = 1;
const PREFIX: &str = "workspace-edit-";
const RETIRED: &str = ".retired-";
const STAGE_PREFIX: &str = ".retrowork-edit-";
const RANDOM_NAME_LEN: usize = 6;
pub(crate) const MAX_PATHS: usize = 1024;

/// The state directory and the live draft file that belong to this session.
#[derive(Clone)]
pub(crate) struct Location {
    pub directory: PathBuf,
    pub drafts: PathBuf,
}

/// The saved contents and parent of one checked disk target.
#[derive(Serialize, Deserialize)]
pub(crate) struct Original {
    pub path: PathBuf,
    pub parent: Option<FileIdentity>,
    pub text: Option<String>,
    pub mode: Option<u32>,
}

/// Identifies a flushed temporary file before its name is published.
#[derive(Serialize, Deserialize)]
struct Staged {
    path: PathBuf,
    identity: Option<FileIdentity>,
    modified: Option<SystemTime>,
}

impl Staged {
    fn new(file: &tempfile::NamedTempFile) -> io::Result<Self> {
        Self::at(file.path(), file.as_file())
    }

    fn at(path: &Path, file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            path: path.to_owned(),
            identity: FileIdentity::from_file(file, &metadata),
            modified: metadata.modified().ok(),
        })
    }

    fn matches(&self, file: &File) -> io::Result<bool> {
        let metadata = file.metadata()?;
        Ok(self.identity.is_some()
            && self.identity == FileIdentity::from_file(file, &metadata)
            && self.modified == metadata.modified().ok())
    }

    fn open(&self, directory: &Path) -> io::Result<Option<(DocumentFile, Arc<File>)>> {
        if self.path.parent() != Some(directory) {
            return Ok(None);
        }
        match DocumentFile::workspace_snapshot(&self.path, MAX_RECOVERY_BYTES as u64) {
            Ok((document, file)) if self.matches(&file)? => Ok(Some((document, file))),
            Ok(_) | Err(_) => Ok(None),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    schema: u32,
    drafts_file: String,
    spill_file: String,
    drafts: Vec<StoredDocument>,
    committed_drafts: Vec<StoredDocument>,
    originals: Vec<Original>,
}

#[derive(Serialize, Deserialize)]
struct Step {
    backup: Option<Staged>,
    removed: Option<Staged>,
    #[serde(default)]
    removal_placeholder: Option<Staged>,
    #[serde(default)]
    removed_digest: Option<String>,
    output: Option<Staged>,
    output_digest: Option<String>,
    resolution: Option<Resolution>,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
enum Resolution {
    Restored,
    Conflict,
}

/// An intent exists only for paths whose publication was about to start.
/// Keeping progress separate avoids rewriting the original text for every file.
#[derive(Serialize, Deserialize)]
struct Progress {
    schema: u32,
    drafts_kept: bool,
    steps: Vec<Step>,
    staging: Vec<StageDirectory>,
    /// Folders to remove in the end if they are empty then.
    #[serde(default)]
    folders: BTreeSet<PathBuf>,
}

/// Holds the journal lock from preparation until publication or rollback ends.
pub(crate) struct Journal {
    owned: Owned,
    progress_store: StateStore,
    progress: Progress,
}

impl Step {
    fn checked_removal(&self, directory: &Path) -> io::Result<Option<DocumentFile>> {
        let Some(removed) = &self.removed else {
            return Ok(None);
        };
        let Some((document, _)) = removed.open(directory)? else {
            return Ok(None);
        };
        Ok(self
            .removed_digest
            .as_ref()
            .is_none_or(|expected| digest(&document.text()) == *expected)
            .then_some(document))
    }

    fn changed_removal(&self, directory: &Path) -> io::Result<Option<&Path>> {
        let Some(removed) = &self.removed else {
            return Ok(None);
        };
        if removed.path.parent() != Some(directory) {
            return Err(io::Error::other(
                "staged removal is outside its staging directory",
            ));
        }
        match fs::symlink_metadata(&removed.path) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        if let Some(placeholder) = &self.removal_placeholder
            && let Some((document, _)) = placeholder.open(directory)?
            && document.text().is_empty()
        {
            return Ok(None);
        }
        Ok(self
            .checked_removal(directory)?
            .is_none()
            .then_some(removed.path.as_path()))
    }
}

/// A private staging directory on the same filesystem as the target.
#[derive(Serialize, Deserialize)]
struct StageDirectory {
    path: PathBuf,
    target: PathBuf,
    parent: Option<FileIdentity>,
    identity: Option<FileIdentity>,
}

impl StageDirectory {
    fn checked_path(&self) -> Result<&Path, FileError> {
        if self.path.parent() != self.target.parent()
            || !self
                .path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(STAGE_PREFIX))
            || DocumentFile::workspace_parent(&self.target)? != self.parent
            || DocumentFile::workspace_parent(&self.path.join("staged"))? != self.identity
        {
            return Err(FileError::Conflict);
        }
        Ok(&self.path)
    }

    fn clean(&self) -> io::Result<()> {
        match self.checked_path() {
            Ok(path) => fs::remove_dir_all(path).or_else(missing),
            Err(FileError::Io(error)) if error.kind() != io::ErrorKind::NotFound => Err(error),
            Err(_) => Ok(()),
        }
    }
}

impl Journal {
    /// Saves all originals and affected open drafts before any workspace write.
    pub fn create(
        location: &Location,
        originals: Vec<Original>,
        drafts: Vec<StoredDocument>,
        committed_drafts: Vec<StoredDocument>,
    ) -> io::Result<Self> {
        let manifest = Manifest {
            schema: SCHEMA,
            drafts_file: location
                .drafts
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| io::Error::other("invalid session draft name"))?
                .to_owned(),
            spill_file: recovery::new_recovery_name(),
            drafts,
            committed_drafts,
            originals,
        };
        manifest.check_size()?;
        let directory = private_tempdir(&location.directory, PREFIX)?;
        let owned = Owned::claim(directory.path().join("originals.json"))?
            .ok_or_else(|| io::Error::other("workspace edit journal is locked"))?;
        let progress_store = StateStore::new(directory.path().join("progress.json"));
        let progress = Progress {
            schema: SCHEMA,
            drafts_kept: false,
            steps: Vec::new(),
            staging: Vec::new(),
            folders: BTreeSet::new(),
        };
        progress_store.save(&progress)?;
        owned.store.save(&manifest)?;
        crate::state::sync_directory(&location.directory)?;
        let _ = directory.keep();
        Ok(Self {
            owned,
            progress_store,
            progress,
        })
    }

    /// Notes the folders that the edit may empty. The staging directories in
    /// them have to go first.
    pub fn empties(&mut self, folders: &BTreeSet<PathBuf>) -> io::Result<()> {
        if folders.is_empty() {
            return Ok(());
        }
        self.progress.folders.clone_from(folders);
        self.progress_store.save(&self.progress).map(drop)
    }

    /// Registers a private location before writing any backup or output.
    pub fn stage_directory(
        &mut self,
        target: &Path,
        parent: Option<FileIdentity>,
    ) -> io::Result<PathBuf> {
        let parent_path = target.parent().expect("target has a parent");
        let directory = private_tempdir(parent_path, STAGE_PREFIX)?;
        crate::state::sync_directory(parent_path)?;
        let path = directory.path().to_owned();
        let identity =
            DocumentFile::workspace_parent(&path.join("staged")).map_err(io::Error::other)?;
        self.progress.staging.push(StageDirectory {
            path,
            target: target.to_owned(),
            parent,
            identity,
        });
        self.progress_store.save(&self.progress)?;
        Ok(directory.keep())
    }

    /// Flushes the staging directory after publication across directories.
    pub fn sync_stage(&self, index: usize) -> io::Result<()> {
        let stage = &self.progress.staging[index];
        crate::state::sync_directory(stage.checked_path().map_err(io::Error::other)?)
    }

    fn changed_removals(&self) -> io::Result<Vec<(usize, PathBuf)>> {
        let mut changed = Vec::new();
        for (index, (step, stage)) in self
            .progress
            .steps
            .iter()
            .zip(&self.progress.staging)
            .enumerate()
        {
            match stage.checked_path() {
                Ok(directory) => {
                    if let Some(path) = step.changed_removal(directory)? {
                        changed.push((index, path.to_owned()));
                    }
                }
                Err(FileError::Io(error)) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(error);
                }
                Err(_) => {}
            }
        }
        Ok(changed)
    }

    fn clean_staging(&self, preserved: &[(usize, PathBuf)]) -> io::Result<()> {
        for (index, directory) in self.progress.staging.iter().enumerate() {
            if !preserved.iter().any(|(keep, _)| *keep == index) {
                directory.clean()?;
            }
        }
        remove_empty(&self.progress.folders);
        Ok(())
    }

    fn archive(&self, preserved: &[(usize, PathBuf)]) -> io::Result<()> {
        self.clean_staging(preserved)?;
        StateStore::new(self.directory().join("archived.json")).save(&true)?;
        Ok(())
    }

    /// Records the exact output before publishing it, including a deletion.
    pub fn intent(
        &mut self,
        backup: Option<&tempfile::NamedTempFile>,
        output: Option<(&tempfile::NamedTempFile, &str)>,
        removed: Option<(&tempfile::NamedTempFile, &File, Arc<str>)>,
    ) -> io::Result<()> {
        let (output, output_digest) = match output {
            Some((file, text)) => (Some(Staged::new(file)?), Some(digest(text))),
            None => (None, None),
        };
        let (removed, removal_placeholder, removed_digest) = match removed {
            Some((slot, file, text)) => (
                Some(Staged::at(slot.path(), file)?),
                Some(Staged::new(slot)?),
                Some(digest(&text)),
            ),
            None => (None, None, None),
        };
        self.progress.steps.push(Step {
            backup: backup.map(Staged::new).transpose()?,
            removed,
            removal_placeholder,
            removed_digest,
            output,
            output_digest,
            resolution: None,
        });
        self.progress_store.save(&self.progress)?;
        Ok(())
    }

    /// The marker published only after the live buffers are checked.
    pub fn commit_path(&self) -> PathBuf {
        self.directory().join("committed.json")
    }

    /// Makes the outcome of a runtime rollback durable before cleanup.
    pub fn restored(&mut self, index: usize) -> io::Result<()> {
        self.progress.steps[index].resolution = Some(Resolution::Restored);
        self.progress_store.save(&self.progress)?;
        Ok(())
    }

    fn keep_drafts(
        &mut self,
        manifest: &Manifest,
        directory: &Path,
        committed: bool,
    ) -> io::Result<()> {
        if !self.progress.drafts_kept {
            manifest.keep_drafts(directory, self.directory(), committed)?;
            self.mark_drafts_kept()?;
        }
        Ok(())
    }

    fn mark_drafts_kept(&mut self) -> io::Result<()> {
        self.progress.drafts_kept = true;
        self.progress_store.save(&self.progress)?;
        Ok(())
    }

    fn directory(&self) -> &Path {
        self.owned
            .store
            .path()
            .parent()
            .expect("journal has a directory")
    }

    /// Moves the resolved journal out of the active namespace before deleting it.
    fn retire(&mut self) -> io::Result<()> {
        if self.commit_path().is_file() {
            crate::state::sync_directory(self.directory())?;
        }
        if !self.changed_removals()?.is_empty() {
            // The caller already handed off the drafts. Startup still needs
            // the journal to report and archive the staged file.
            return self.mark_drafts_kept();
        }
        self.clean_staging(&[])?;
        retire_directory(self.directory())
    }
}

/// Removes the folders that have nothing in them, the inner ones first. It does
/// not matter to anything when one stays.
pub(crate) fn remove_empty(folders: &BTreeSet<PathBuf>) {
    for folder in folders.iter().rev() {
        let _ = fs::remove_dir(folder);
    }
}

fn retire_directory(directory: &Path) -> io::Result<()> {
    let parent = directory
        .parent()
        .expect("journal is inside the state directory");
    let retired = retired_path(directory);
    fs::rename(directory, &retired).or_else(missing)?;
    crate::state::sync_directory(parent)?;
    fs::remove_dir_all(retired).or_else(missing)
}

fn retired_path(directory: &Path) -> PathBuf {
    let name = directory
        .file_name()
        .expect("journal has a name")
        .to_string_lossy();
    directory.with_file_name(format!("{RETIRED}{name}"))
}

/// A completed journal that the recovery writer retires after saving live drafts.
#[derive(Clone)]
pub(crate) struct Pending {
    journal: Arc<Mutex<Option<Journal>>>,
    pub id: String,
    drafts: Arc<[DocumentId]>,
}

impl Pending {
    /// Queues the journal with the next durable snapshot.
    pub fn new(journal: Journal, drafts: Vec<DocumentId>) -> Self {
        let id = journal
            .directory()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        Self {
            journal: Arc::new(Mutex::new(Some(journal))),
            id,
            drafts: drafts.into(),
        }
    }

    /// Whether the snapshot protects the documents this journal changed.
    pub fn covered(&self, omitted: &std::collections::HashSet<DocumentId>) -> bool {
        self.drafts.iter().all(|id| !omitted.contains(id))
    }

    /// Whether the writer has finished deleting the journal.
    pub fn done(&self) -> bool {
        self.journal
            .try_lock()
            .is_ok_and(|pending| pending.is_none())
    }

    /// Deletes the journal once the covering snapshot is on disk.
    pub fn retire(&self) -> io::Result<()> {
        let mut pending = self.journal.lock().unwrap();
        if let Some(journal) = pending.as_mut() {
            journal.retire()?;
            *pending = None;
        }
        Ok(())
    }
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Completed workspace edit")
    }
}

impl PartialEq for Pending {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.journal, &other.journal)
    }
}

fn private_tempdir(parent: &Path, prefix: &str) -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix).rand_bytes(RANDOM_NAME_LEN);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(parent)
}

fn missing(error: io::Error) -> io::Result<()> {
    if error.kind() == io::ErrorKind::NotFound {
        Ok(())
    } else {
        Err(error)
    }
}

impl Manifest {
    fn check_size(&self) -> io::Result<()> {
        let originals = self.originals.iter().map(|original| {
            original.path.as_os_str().len() + original.text.as_ref().map_or(0, |s| s.len()) + 256
        });
        let bytes = originals
            .chain(
                self.drafts
                    .iter()
                    .chain(&self.committed_drafts)
                    .map(StoredDocument::cost),
            )
            .fold(0usize, usize::saturating_add);
        if self.originals.len() > MAX_PATHS || bytes > MAX_RECOVERY_BYTES {
            return Err(io::Error::other(
                "workspace edit exceeds the crash recovery limit",
            ));
        }
        Ok(())
    }

    /// Publishes affected drafts for reconciliation with the session snapshot
    /// and any other handoffs from that session.
    fn keep_drafts(&self, directory: &Path, journal: &Path, committed: bool) -> io::Result<()> {
        let drafts = if committed {
            &self.committed_drafts
        } else {
            &self.drafts
        };
        if drafts.is_empty() {
            return Ok(());
        }
        if [&self.drafts_file, &self.spill_file]
            .iter()
            .any(|name| !name.starts_with("recovery-") || !recovery::is_recovery_name(name))
        {
            return Err(io::Error::other("invalid session draft name"));
        }
        let Some(mut session) = Owned::claim(directory.join(&self.drafts_file))? else {
            return Err(io::Error::other("session draft file is still in use"));
        };
        let file = match recovery::load(&mut session.store)? {
            LoadOutcome::Loaded(file) => file,
            LoadOutcome::Fresh | LoadOutcome::Quarantined { .. } => recovery::file_of(Vec::new()),
            LoadOutcome::NewerSchema { .. } => {
                return Err(io::Error::other("session drafts use a newer format"));
            }
        };
        if file
            .finished_edits
            .iter()
            .any(|id| Some(id.as_str()) == journal.file_name().and_then(|name| name.to_str()))
        {
            return Ok(());
        }
        // Keep the journal's versions together until startup can reconcile
        // them with the ordinary snapshot and all other journal handoffs.
        let mut handoff = drafts.to_vec();
        if committed {
            for old in &self.drafts {
                if !drafts
                    .iter()
                    .any(|new| new.kind == old.kind && new.resource == old.resource)
                {
                    let mut former = old.clone();
                    former.clean = true;
                    former.resource_sequence = drafts
                        .iter()
                        .find(|new| new.instance == old.instance)
                        .and_then(|new| new.resource_sequence);
                    former.text.clear();
                    handoff.push(former);
                }
            }
        }
        for draft in &mut handoff {
            draft.origin = Some(self.drafts_file.clone());
        }
        let spill = Owned::claim(directory.join(&self.spill_file))?
            .ok_or_else(|| io::Error::other("workspace edit draft handoff is locked"))?;
        spill.store.save(&recovery::file_of(handoff))?;
        Ok(())
    }
}

/// Reports a recovered edit or a path that still needs attention.
pub(crate) struct Notice {
    pub message: String,
    pub warning: bool,
}

/// Recovers abandoned edits before any documents are opened.
pub(crate) fn recover(directory: &Path) -> io::Result<Vec<Notice>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut notices = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let path = entry.path();
        if name.strip_prefix(RETIRED).is_some_and(is_journal_name) {
            check_private_directory(&path)?;
            if let Some(_lock) = Owned::claim(path.join("originals.json"))? {
                fs::remove_dir_all(&path).or_else(missing)?;
            }
            continue;
        }
        if !is_journal_name(&name) {
            continue;
        }
        if path.join("archived.json").exists() {
            continue;
        }
        match recover_one(directory, &path) {
            Ok(mut recovered) => notices.append(&mut recovered),
            Err(error) => notices.push(Notice {
                message: format!(
                    "Cannot finish workspace edit recovery: {error}. Originals kept in {}",
                    path.display()
                ),
                warning: true,
            }),
        }
    }
    Ok(notices)
}

fn is_journal_name(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|suffix| {
        suffix.len() == RANDOM_NAME_LEN && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

fn check_private_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir()
            || metadata.uid() != rustix::process::geteuid().as_raw()
            || metadata.mode() & 0o077 != 0
        {
            return Err(io::Error::other(
                "workspace edit recovery directory is not private",
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn recover_one(directory: &Path, path: &Path) -> io::Result<Vec<Notice>> {
    check_private_directory(path)?;
    let Some(mut owned) = Owned::claim(path.join("originals.json"))? else {
        return Ok(Vec::new());
    };
    let manifest = match owned
        .store
        .load_versioned::<Manifest>(SCHEMA, recovery::MAX_FILE_BYTES)?
    {
        LoadOutcome::Loaded(manifest) => manifest,
        LoadOutcome::Fresh => {
            let quarantined = fs::read_dir(path)?.any(|entry| {
                entry.is_ok_and(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("originals.json.corrupt-")
                        || entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with("progress.json.corrupt-")
                })
            });
            let progress = StateStore::new(path.join("progress.json"))
                .load_versioned::<Progress>(SCHEMA, recovery::MAX_FILE_BYTES)?;
            let unpublished = match progress {
                LoadOutcome::Fresh => true,
                LoadOutcome::Loaded(progress) => {
                    progress.steps.is_empty() && progress.staging.is_empty()
                }
                _ => false,
            };
            if unpublished && !quarantined && !path.join("committed.json").try_exists()? {
                retire_directory(path)?;
                return Ok(Vec::new());
            }
            return Err(io::Error::other("cannot read workspace edit originals"));
        }
        _ => return Err(io::Error::other("cannot read workspace edit originals")),
    };
    manifest.check_size()?;
    let mut progress_store = StateStore::new(path.join("progress.json"));
    let progress =
        match progress_store.load_versioned::<Progress>(SCHEMA, recovery::MAX_FILE_BYTES)? {
            LoadOutcome::Loaded(progress) => progress,
            _ => return Err(io::Error::other("cannot read workspace edit progress")),
        };
    if progress.steps.len() > progress.staging.len()
        || progress.staging.len() > manifest.originals.len()
        || !progress
            .staging
            .iter()
            .zip(&manifest.originals)
            .all(|(stage, original)| {
                stage.target == original.path && stage.parent == original.parent
            })
    {
        return Err(io::Error::other(
            "workspace edit progress names too many files",
        ));
    }
    let mut journal = Journal {
        owned,
        progress_store,
        progress,
    };
    if journal.commit_path().is_file() {
        journal.keep_drafts(&manifest, directory, true)?;
        let preserved = journal.changed_removals()?;
        if preserved.is_empty() {
            journal.retire()?;
            return Ok(Vec::new());
        }
        journal.archive(&preserved)?;
        return Ok(removal_notices(&manifest, &journal, preserved.iter()).collect());
    }
    let mut notices = Vec::new();
    let mut failed = false;
    let before = journal.changed_removals()?;
    for index in (0..journal.progress.steps.len()).rev() {
        let original = &manifest.originals[index];
        let step = &mut journal.progress.steps[index];
        let stage = &journal.progress.staging[index];
        let staged = before
            .iter()
            .find(|(changed, _)| *changed == index)
            .map(|(_, path)| path.as_path());
        let result = if staged.is_some() {
            Ok(Resolution::Conflict)
        } else {
            step.resolution
                .map_or_else(|| restore(original, step, stage), Ok)
        };
        match result {
            Ok(resolution) => {
                step.resolution = Some(resolution);
                journal.progress_store.save(&journal.progress)?;
                if resolution == Resolution::Conflict {
                    notices.push(conflict_notice(original, &journal, staged));
                }
            }
            Err(error) => {
                failed = true;
                notices.push(Notice {
                    message: format!("Could not restore {}: {error}. Original kept in {}; recovery will retry on restart",
                        original.path.display(), journal.owned.store.path().display()),
                    warning: true,
                });
            }
        }
    }
    for original in &manifest.originals[journal.progress.steps.len()..] {
        match unchanged(original) {
            Ok(true) => {}
            Ok(false) => notices.push(conflict_notice(original, &journal, None)),
            Err(error) => {
                failed = true;
                notices.push(Notice {
                    message: format!(
                        "Cannot inspect {}: {error}. Original kept in {}",
                        original.path.display(),
                        journal.owned.store.path().display()
                    ),
                    warning: true,
                });
            }
        }
    }
    journal.keep_drafts(&manifest, directory, false)?;
    let preserved = journal.changed_removals()?;
    notices.extend(removal_notices(
        &manifest,
        &journal,
        preserved.iter().filter(|entry| !before.contains(entry)),
    ));
    if failed {
        return Ok(notices);
    }
    if notices.is_empty() {
        let paths = journal.progress.steps.len();
        journal.retire()?;
        if paths > 0 {
            notices.push(Notice {
                message: "Recovered interrupted workspace edit".to_owned(),
                warning: false,
            });
        }
    } else {
        // An archived edit is available for manual recovery and never writes
        // to the workspace again. Keep the original path shown in the notice.
        journal.archive(&preserved)?;
    }
    Ok(notices)
}

fn removal_notices<'a>(
    manifest: &'a Manifest,
    journal: &'a Journal,
    preserved: impl Iterator<Item = &'a (usize, PathBuf)> + 'a,
) -> impl Iterator<Item = Notice> + 'a {
    preserved.map(|(index, path)| conflict_notice(&manifest.originals[*index], journal, Some(path)))
}

fn conflict_notice(original: &Original, journal: &Journal, staged: Option<&Path>) -> Notice {
    let name = original
        .path
        .file_name()
        .unwrap_or(original.path.as_os_str());
    let saved = journal.owned.store.path();
    let location = saved
        .strip_prefix(journal.directory().parent().unwrap_or(journal.directory()))
        .unwrap_or(saved);
    let detail = staged.map_or_else(
        || format!("Affected path {}", original.path.display()),
        |path| format!("Newer staged file kept at {}", path.display()),
    );
    Notice {
        message: format!(
            "Workspace edit recovery conflict in {}. Original kept in the state directory at {}. {detail}",
            name.to_string_lossy(),
            location.display(),
        ),
        warning: true,
    }
}

fn unchanged(original: &Original) -> Result<bool, FileError> {
    if DocumentFile::workspace_parent(&original.path).ok() != Some(original.parent) {
        return Ok(false);
    }
    let text = match DocumentFile::workspace_snapshot(&original.path, MAX_RECOVERY_BYTES as u64) {
        Ok((current, _)) => Some(current.text()),
        Err(FileError::Io(error)) if error.kind() == io::ErrorKind::NotFound => None,
        Err(FileError::Io(error)) => return Err(error.into()),
        Err(_) => return Ok(false),
    };
    Ok(text.as_deref() == original.text.as_deref())
}

fn restore(
    original: &Original,
    step: &Step,
    stage: &StageDirectory,
) -> Result<Resolution, FileError> {
    if DocumentFile::workspace_parent(&original.path).ok() != Some(original.parent) {
        return Ok(Resolution::Conflict);
    }
    let (current, file) =
        match DocumentFile::workspace_snapshot(&original.path, MAX_RECOVERY_BYTES as u64) {
            Ok((current, file)) => (Some(current), Some(file)),
            Err(FileError::Io(error)) if error.kind() == io::ErrorKind::NotFound => (None, None),
            Err(FileError::Io(error)) => return Err(error.into()),
            Err(_) => return Ok(Resolution::Conflict),
        };
    if current.as_ref().map(DocumentFile::text).as_deref() == original.text.as_deref() {
        return Ok(Resolution::Restored);
    }
    if current.is_none() && step.removed.is_some() {
        let Some(file) = step.checked_removal(stage.checked_path()?)? else {
            return Ok(Resolution::Conflict);
        };
        file.workspace_restore_removed(&original.path)?;
        crate::state::sync_directory(stage.checked_path()?)?;
        crate::state::sync_directory(original.path.parent().ok_or(FileError::NotRegular)?)?;
        return Ok(Resolution::Restored);
    }
    let is_output = match (
        &step.output,
        &step.output_digest,
        file.as_ref(),
        current.as_ref(),
    ) {
        (Some(output), Some(expected), Some(file), Some(current)) => {
            output.matches(file)? && digest(&current.text()) == *expected
        }
        _ => false,
    };
    if !is_output {
        return Ok(Resolution::Conflict);
    }
    match &original.text {
        Some(text) => {
            let directory = stage.checked_path()?;
            let backup = step
                .backup
                .as_ref()
                .map(|staged| staged.open(directory))
                .transpose()?
                .flatten();
            let source = backup
                .as_ref()
                .map(|(_, file)| file.as_ref())
                .or(file.as_deref());
            let temporary = DocumentFile::workspace_stage_in(directory, text, source)?;
            #[cfg(unix)]
            if let Some(mode) = original.mode {
                use std::os::unix::fs::PermissionsExt as _;
                temporary
                    .as_file()
                    .set_permissions(fs::Permissions::from_mode(mode))?;
                temporary.as_file().sync_all()?;
            }
            DocumentFile::workspace_publish(
                &original.path,
                Arc::from(text.as_str()),
                MAX_RECOVERY_BYTES as u64,
                current.as_ref(),
                temporary,
            )?;
        }
        None => current
            .expect("a created file was published")
            .workspace_remove()?,
    }
    crate::state::sync_directory(original.path.parent().ok_or(FileError::NotRegular)?)?;
    Ok(Resolution::Restored)
}

fn digest(text: &str) -> String {
    crate::document_file::digest(&ropey::Rope::from(text))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    struct Edit {
        _directory: tempfile::TempDir,
        location: Location,
        paths: Vec<PathBuf>,
    }

    impl Edit {
        fn new(names: &[&str]) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            Self {
                _directory: directory,
                location: Location {
                    drafts: root.join("recovery-1-1.json"),
                    directory: root.clone(),
                },
                paths: names.iter().map(|name| root.join(name)).collect(),
            }
        }

        fn journal(&self, drafts: Vec<StoredDocument>) -> Journal {
            let originals = self
                .paths
                .iter()
                .map(|path| Original {
                    path: path.clone(),
                    parent: DocumentFile::workspace_parent(path).unwrap(),
                    text: fs::read_to_string(path).ok(),
                    mode: None,
                })
                .collect();
            Journal::create(&self.location, originals, drafts.clone(), drafts).unwrap()
        }

        fn recover(&self) -> Vec<Notice> {
            recover(&self.location.directory).unwrap()
        }
    }

    fn replace(journal: &mut Journal, path: &Path, text: &str) {
        let current = DocumentFile::workspace_snapshot(path, 1024).ok();
        let directory = journal
            .stage_directory(path, DocumentFile::workspace_parent(path).unwrap())
            .unwrap();
        let temporary = DocumentFile::workspace_stage_in(
            &directory,
            text,
            current.as_ref().map(|(_, source)| source.as_ref()),
        )
        .unwrap();
        journal
            .intent(None, Some((&temporary, text)), None)
            .unwrap();
        DocumentFile::workspace_publish(
            path,
            Arc::from(text),
            1024,
            current.as_ref().map(|(file, _)| file),
            temporary,
        )
        .unwrap();
    }

    #[test]
    fn cleans_unpublished_creation_and_interrupted_retirement() {
        let edit = Edit::new(&["source"]);
        let path = &edit.paths[0];
        fs::write(path, "original").unwrap();

        let unpublished = private_tempdir(&edit.location.directory, PREFIX)
            .unwrap()
            .keep();
        StateStore::new(unpublished.join("progress.json"))
            .save(&Progress {
                schema: SCHEMA,
                drafts_kept: false,
                steps: Vec::new(),
                staging: Vec::new(),
                folders: BTreeSet::new(),
            })
            .unwrap();
        assert!(edit.recover().is_empty());
        assert!(!unpublished.exists());

        let journal = edit.journal(Vec::new());
        let directory = journal.directory().to_owned();
        let retired = retired_path(&directory);
        fs::rename(directory, &retired).unwrap();
        fs::remove_file(retired.join("originals.json")).unwrap();
        drop(journal);
        fs::write(path, "newer work").unwrap();

        assert!(edit.recover().is_empty());
        assert!(!retired.exists());
        assert_eq!(fs::read_to_string(path).unwrap(), "newer work");
        assert!(edit.recover().is_empty());
    }

    #[test]
    fn cleans_source_copies_left_before_publication_intent() {
        let edit = Edit::new(&["source"]);
        let path = &edit.paths[0];
        fs::write(path, "original").unwrap();
        let mut journal = edit.journal(Vec::new());
        let stage = journal
            .stage_directory(path, DocumentFile::workspace_parent(path).unwrap())
            .unwrap();
        DocumentFile::workspace_stage_in(&stage, "original", None)
            .unwrap()
            .keep()
            .unwrap();
        DocumentFile::workspace_stage_in(&stage, "planned output", None)
            .unwrap()
            .keep()
            .unwrap();
        drop(journal);

        assert!(edit.recover().is_empty());
        assert_eq!(fs::read_to_string(path).unwrap(), "original");
        assert!(!stage.exists());
    }

    #[test]
    fn retries_rollback_and_cleans_a_copy_left_while_staging_the_restore() {
        let edit = Edit::new(&["source"]);
        let path = &edit.paths[0];
        fs::write(path, "original").unwrap();
        let mut journal = edit.journal(Vec::new());
        replace(&mut journal, path, "published");
        let stage = journal.progress.staging[0].path.clone();
        DocumentFile::workspace_stage_in(&stage, "original", None)
            .unwrap()
            .keep()
            .unwrap();
        drop(journal);

        assert_eq!(edit.recover().len(), 1);
        assert_eq!(fs::read_to_string(path).unwrap(), "original");
        assert!(!stage.exists());
        assert!(edit.recover().is_empty());
    }

    #[test]
    fn recovers_created_renamed_and_deleted_paths_once() {
        let edit = Edit::new(&["created", "destination", "source", "deleted"]);
        let [created, destination, source, deleted] = edit.paths.as_slice() else {
            unreachable!()
        };
        fs::write(source, "rename source").unwrap();
        fs::write(deleted, "deleted source").unwrap();
        let mut journal = edit.journal(Vec::new());
        replace(&mut journal, created, "new file");
        replace(&mut journal, destination, "rename source");
        for path in [source, deleted] {
            let (file, original) = DocumentFile::workspace_snapshot(path, 1024).unwrap();
            let stage = journal
                .stage_directory(path, DocumentFile::workspace_parent(path).unwrap())
                .unwrap();
            let slot = tempfile::NamedTempFile::new_in(stage).unwrap();
            journal
                .intent(None, None, Some((&slot, &original, file.text())))
                .unwrap();
            file.workspace_move_out(slot.path()).unwrap();
            slot.into_temp_path().keep().unwrap();
        }
        drop(journal);

        assert_eq!(edit.recover().len(), 1);
        assert!(!created.exists());
        assert!(!destination.exists());
        assert_eq!(fs::read_to_string(source).unwrap(), "rename source");
        assert_eq!(fs::read_to_string(deleted).unwrap(), "deleted source");
        fs::write(created, "created after recovery").unwrap();
        assert!(edit.recover().is_empty());
        assert_eq!(
            fs::read_to_string(created).unwrap(),
            "created after recovery"
        );
    }

    #[test]
    fn recovery_removes_the_folders_that_it_empties() {
        let edit = Edit::new(&["made/deep/file"]);
        let path = &edit.paths[0];
        let root = &edit.location.directory;
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut journal = edit.journal(Vec::new());
        let folders = ["made", "made/deep"].map(|name| root.join(name));
        journal.empties(&folders.into()).unwrap();
        replace(&mut journal, path, "new file");
        drop(journal);

        assert_eq!(edit.recover().len(), 1);
        assert!(!root.join("made").exists());
    }

    #[test]
    fn descriptor_writes_survive_interrupted_and_committed_deletions() {
        use std::io::Write as _;

        for committed in [false, true] {
            let edit = Edit::new(&["source"]);
            let path = &edit.paths[0];
            fs::write(path, "original").unwrap();
            let mut writer = fs::OpenOptions::new().write(true).open(path).unwrap();
            let (file, source) = DocumentFile::workspace_snapshot(path, 1024).unwrap();
            let mut journal = edit.journal(Vec::new());
            let originals = journal.owned.store.path().to_owned();
            let stage = journal
                .stage_directory(path, DocumentFile::workspace_parent(path).unwrap())
                .unwrap();
            let slot = tempfile::NamedTempFile::new_in(stage).unwrap();
            journal
                .intent(None, None, Some((&slot, &source, file.text())))
                .unwrap();
            let staged = slot.into_temp_path().keep().unwrap();
            file.workspace_move_out(&staged).unwrap();
            if committed {
                StateStore::new(journal.commit_path()).save(&true).unwrap();
            }
            drop(journal);

            let modified = writer.metadata().unwrap().modified().unwrap();
            writer.write_all(b"external").unwrap();
            writer
                .set_times(fs::FileTimes::new().set_modified(modified))
                .unwrap();
            writer.sync_all().unwrap();
            drop(writer);
            let notices = edit.recover();
            assert!(notices.iter().any(|notice| {
                notice.warning
                    && notice.message.contains("originals.json")
                    && notice.message.contains(staged.to_str().unwrap())
            }));
            assert_eq!(fs::read_to_string(&staged).unwrap(), "external");
            assert!(fs::read_to_string(originals).unwrap().contains("original"));
            assert!(!path.exists());
            assert!(edit.recover().is_empty());
            assert_eq!(fs::read_to_string(staged).unwrap(), "external");
        }
    }

    #[test]
    fn unstarted_delete_does_not_recreate_an_externally_removed_file() {
        let edit = Edit::new(&["source"]);
        let path = &edit.paths[0];
        fs::write(path, "original").unwrap();
        let mut journal = edit.journal(Vec::new());
        let (document, file) = DocumentFile::workspace_snapshot(path, 1024).unwrap();
        let stage = journal
            .stage_directory(path, DocumentFile::workspace_parent(path).unwrap())
            .unwrap();
        let slot = tempfile::NamedTempFile::new_in(stage).unwrap();
        journal
            .intent(None, None, Some((&slot, &file, document.text())))
            .unwrap();
        fs::remove_file(path).unwrap();
        drop(journal);

        assert!(edit.recover()[0].message.contains("conflict"));
        assert!(!path.exists());
    }

    #[test]
    fn failed_rollback_keeps_original_and_retries_without_revisiting_conflicts() {
        use std::os::unix::fs::PermissionsExt as _;

        let edit = Edit::new(&["retry/file", "conflict"]);
        let retry = &edit.paths[0];
        let conflict = &edit.paths[1];
        let directory = retry.parent().unwrap();
        fs::create_dir(directory).unwrap();
        fs::write(retry, "retry original").unwrap();
        fs::write(conflict, "conflict original").unwrap();
        let mut journal = edit.journal(Vec::new());
        replace(&mut journal, retry, "published first");
        replace(&mut journal, conflict, "published second");
        let originals = journal.owned.store.path().to_owned();
        drop(journal);

        let link = retry.with_extension("hard-link");
        let privileged = rustix::process::geteuid().as_raw() == 0;
        if privileged {
            fs::hard_link(retry, &link).unwrap();
        } else {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o555)).unwrap();
        }
        fs::write(conflict, "newer external text").unwrap();
        let notices = edit.recover();
        assert_eq!(notices.len(), 2);
        assert!(notices[0].message.contains("conflict"));
        assert!(notices[1].message.contains("retry on restart"));
        if !privileged {
            assert!(notices[1].message.contains("Permission denied"));
        }
        assert_eq!(fs::read_to_string(retry).unwrap(), "published first");
        assert!(
            fs::read_to_string(&originals)
                .unwrap()
                .contains("retry original")
        );

        if privileged {
            fs::remove_file(link).unwrap();
        } else {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(edit.recover().len(), 1);
        assert_eq!(fs::read_to_string(retry).unwrap(), "retry original");
        assert_eq!(fs::read_to_string(conflict).unwrap(), "newer external text");
        assert!(
            fs::read_to_string(originals)
                .unwrap()
                .contains("conflict original")
        );
        assert!(edit.recover().is_empty());
    }

    #[test]
    fn committed_draft_handoff_keeps_each_recovery_file_bounded() {
        let edit = Edit::new(&["source"]);
        let draft = |resource: &str| StoredDocument {
            kind: "projects.source".into(),
            resource: resource.into(),
            keyed: true,
            opened_paths: Vec::new(),
            baseline: digest("original"),
            text: "x".repeat(MAX_RECOVERY_BYTES / 2),
            clean: false,
            superseded: false,
            instance: Some(1),
            resource_sequence: None,
            origin: None,
            revision: Some(1),
        };
        StateStore::new(&edit.location.drafts)
            .save(&recovery::file_of(vec![draft("unrelated")]))
            .unwrap();
        let journal = Journal::create(
            &edit.location,
            Vec::new(),
            Vec::new(),
            vec![draft("refactor")],
        )
        .unwrap();
        StateStore::new(journal.commit_path()).save(&true).unwrap();
        drop(journal);
        assert!(edit.recover().is_empty());

        let sessions = recovery::open(&edit.location.directory).unwrap();
        let mut resources = Vec::new();
        for mut session in sessions.abandoned {
            let LoadOutcome::Loaded(file) = recovery::load(&mut session.store).unwrap() else {
                panic!("expected a bounded recovery file");
            };
            assert_eq!(file.documents.len(), 1);
            resources.push(file.documents[0].resource.clone());
        }
        resources.sort();
        assert_eq!(resources, ["refactor", "unrelated"]);
    }

    #[test]
    fn completed_edit_is_never_rolled_back_and_saved_drafts_take_precedence() {
        let edit = Edit::new(&["changed"]);
        let path = &edit.paths[0];
        fs::write(path, "original").unwrap();
        let draft = StoredDocument {
            kind: "projects.source".into(),
            resource: path.display().to_string(),
            keyed: true,
            opened_paths: Vec::new(),
            baseline: digest("original"),
            text: "old draft".into(),
            clean: false,
            superseded: false,
            instance: Some(1),
            resource_sequence: None,
            origin: None,
            revision: Some(1),
        };
        let mut journal = edit.journal(vec![draft]);
        assert!(edit.recover().is_empty());
        replace(&mut journal, path, "published");
        StateStore::new(journal.commit_path()).save(&true).unwrap();
        let id = journal
            .directory()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let mut file = recovery::file_of(Vec::new());
        file.finished_edits.push(id);
        StateStore::new(&edit.location.drafts).save(&file).unwrap();
        drop(journal);

        assert!(edit.recover().is_empty());
        assert_eq!(fs::read_to_string(path).unwrap(), "published");
        let LoadOutcome::Loaded(file) =
            recovery::load(&mut StateStore::new(&edit.location.drafts)).unwrap()
        else {
            panic!("expected the durable draft snapshot");
        };
        assert!(file.documents.is_empty());
        assert!(edit.recover().is_empty());
    }
}
