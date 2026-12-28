//! What it takes to put the files of an edit back, kept on disk while it runs.
//!
//! An edit that breaks off, with RetroWork or with the computer, is taken back at
//! the next start. One whose writes fail is taken back at once, by the same steps.
//!
//! A journal is a folder with the texts from before the edit, a list of the
//! changes that were about to happen, and a marker once the edit is final. New
//! contents are prepared in a folder of their own beside the file, so a file
//! changes in a single step.

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use retrowork_host::files::{Files, TemporaryFile, TemporaryFolder};
use serde::{Deserialize, Serialize};

use super::{FileImage, recover::Recovered};
use crate::{
    LoadOutcome, StateStore,
    document_file::{
        self, Baseline, Digest, DocumentFile, FileError, FileIdentity, Properties, checked_parent,
    },
    recovery::{self, MAX_RECOVERY_BYTES, Owned, StoredDocument},
};

const SCHEMA: u32 = 2;
/// Starts the name of a journal.
pub(super) const PREFIX: &str = "workspace-edit-";
/// Starts the name of a journal that is being deleted.
pub(super) const RETIRED: &str = ".retired-";
/// Starts the name of a folder in which a file is prepared.
const STAGE_PREFIX: &str = ".retrowork-edit-";
const ORIGINALS: &str = "originals.json";
const PROGRESS: &str = "progress.json";
const COMMITTED: &str = "committed.json";
pub(super) const ARCHIVED: &str = "archived.json";
/// Files that one edit can change.
const MAX_FILES: usize = 1024;
/// Journals that may wait for the window to keep their unsaved texts.
const MAX_HELD: usize = 8;
/// Counted for each file beyond its path and its text.
const FILE_ALLOWANCE: usize = 256;

/// Where the edits of a place keep their journals.
pub struct EditJournals {
    directory: PathBuf,
    /// Journals of edits that have ended, by name. Holding them keeps their locks.
    held: Mutex<BTreeMap<String, Journal>>,
    /// What earlier sessions have left, until the window asks.
    recovered: Mutex<Recovered>,
}

impl EditJournals {
    /// Keeps the journals in `directory`, which is made with the first one.
    pub fn in_folder(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            held: Mutex::default(),
            recovered: Mutex::default(),
        }
    }

    pub(super) fn directory(&self) -> &Path {
        &self.directory
    }

    fn held(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Journal>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether another edit can start.
    pub(super) fn has_room(&self) -> bool {
        self.held().len() < MAX_HELD
    }

    /// Keeps a journal from being taken for that of an interrupted edit until
    /// [`Self::forget`] is called with the name that this returns.
    pub(super) fn hold(&self, journal: Journal) -> String {
        let name = journal.name();
        self.held().insert(name.clone(), journal);
        name
    }

    /// Closes a held journal, whose unsaved texts are kept elsewhere by now.
    pub(super) fn forget(&self, name: &str) -> io::Result<()> {
        let mut held = self.held();
        if let Some(journal) = held.get_mut(name) {
            journal.close()?;
            held.remove(name);
        }
        Ok(())
    }

    pub(super) fn set_recovered(&self, recovered: Recovered) {
        *(self.recovered.lock()).unwrap_or_else(PoisonError::into_inner) = recovered;
    }

    /// What earlier sessions have left. There is nothing the second time.
    pub(super) fn take_recovered(&self) -> Recovered {
        std::mem::take(&mut *(self.recovered.lock()).unwrap_or_else(PoisonError::into_inner))
    }
}

/// A file before the edit.
#[derive(Serialize, Deserialize)]
pub(super) struct Original {
    pub path: PathBuf,
    /// `None` when the edit makes the file.
    pub text: Option<Arc<str>>,
    pub properties: Option<Properties>,
}

impl Original {
    fn folder_path(&self) -> &Path {
        self.path.parent().expect("a file has a folder")
    }
}

/// The unsaved texts of the open documents that an edit changes.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct EditDrafts {
    /// The name of the recovery file of the window's session.
    pub session: String,
    /// The texts before the edit.
    pub before: Vec<StoredDocument>,
    /// The texts after it.
    pub after: Vec<StoredDocument>,
}

impl EditDrafts {
    /// Leaves out all but the documents with these numbers.
    pub fn keep(&mut self, instances: &[u64]) {
        for texts in [&mut self.before, &mut self.after] {
            texts.retain(|text| (text.instance).is_some_and(|number| instances.contains(&number)));
        }
    }
}

/// Unsaved texts from the journal of an interrupted edit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Handoff {
    /// The name of the journal.
    pub edit: String,
    /// The recovery file of the session that made the edit.
    pub session: String,
    /// The name for the recovery file that gets the texts.
    pub file: String,
    pub documents: Vec<StoredDocument>,
}

/// What does not change while an edit runs.
#[derive(Serialize, Deserialize)]
struct Manifest {
    schema: u32,
    /// The name for a recovery file with the unsaved texts.
    spill_file: String,
    drafts: EditDrafts,
    originals: Vec<Original>,
}

impl Manifest {
    fn check_size(&self) -> io::Result<()> {
        let originals = self.originals.iter().map(|original| {
            original.path.as_os_str().len()
                + original.text.as_ref().map_or(0, |text| text.len())
                + FILE_ALLOWANCE
        });
        let drafts = self.drafts.before.iter().chain(&self.drafts.after);
        let bytes = originals
            .chain(drafts.map(StoredDocument::cost))
            .fold(0usize, usize::saturating_add);
        if self.originals.len() > MAX_FILES || bytes > MAX_RECOVERY_BYTES {
            return Err(io::Error::other(
                "the edit is too large to be taken back after a crash",
            ));
        }
        Ok(())
    }

    /// The unsaved texts, to be compared with those of the last snapshot of the
    /// session and of other edits in it.
    fn handoff(&self, edit: String, is_committed: bool) -> Option<Handoff> {
        let EditDrafts {
            session,
            before,
            after,
        } = &self.drafts;
        let mut documents = if is_committed { after } else { before }.clone();
        if documents.is_empty() {
            return None;
        }
        if is_committed {
            // A path that a document left is noted as clean, so that no older text
            // for it is offered.
            for old in before {
                let is_same = |new: &&StoredDocument| {
                    (&new.kind, &new.resource) == (&old.kind, &old.resource)
                };
                if after.iter().any(|new| is_same(&new)) {
                    continue;
                }
                let moved = after.iter().find(|new| new.instance == old.instance);
                documents.push(StoredDocument {
                    clean: true,
                    text: String::new(),
                    resource_sequence: moved.and_then(|new| new.resource_sequence),
                    ..old.clone()
                });
            }
        }
        for draft in &mut documents {
            draft.origin = Some(session.clone());
        }
        Some(Handoff {
            edit,
            session: session.clone(),
            file: self.spill_file.clone(),
            documents,
        })
    }
}

/// How far an edit is.
#[derive(Serialize, Deserialize)]
struct Progress {
    schema: u32,
    /// Whether the unsaved texts are kept elsewhere.
    drafts_kept: bool,
    /// One for each original, in their order, as far as the edit has come.
    steps: Vec<Step>,
    /// Folders to remove in the end if they are empty then.
    folders: BTreeSet<PathBuf>,
}

/// The change of one file.
#[derive(Serialize, Deserialize)]
struct Step {
    /// The folder of the file.
    folder: FileIdentity,
    /// The folder beside the file in which the change is prepared.
    stage: FileIdentity,
    /// Noted right before the file changes.
    change: Option<StagedChange>,
    /// Noted once nothing more can be done for the file.
    resolution: Option<Resolution>,
}

#[derive(Serialize, Deserialize)]
enum StagedChange {
    /// This file takes the path.
    Write(Staged),
    /// The file moves into its stage, to the name of an empty file.
    Remove { file: Staged, slot: Staged },
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Resolution {
    Restored,
    Conflict,
}

/// A file in a stage.
#[derive(Serialize, Deserialize)]
struct Staged {
    name: String,
    identity: FileIdentity,
    digest: Digest,
}

impl Staged {
    fn new(file: &TemporaryFile, text: &str) -> io::Result<Self> {
        Ok(Self {
            name: name_of(file.path()),
            identity: file.file().metadata()?.identity,
            digest: document_file::digest_of(text),
        })
    }

    fn is(&self, file: &Baseline) -> bool {
        (self.identity, &self.digest) == (file.file_identity(), file.digest())
    }

    /// The file, if it is still in its stage as it was put there.
    fn open(&self, files: &Files, stage: &Path) -> Option<DocumentFile> {
        DocumentFile::workspace_snapshot(files, &stage.join(&self.name), MAX_RECOVERY_BYTES as u64)
            .ok()
            .map(|(file, _)| file)
            .filter(|file| self.is(file))
    }
}

impl Step {
    /// What is at the path now. `Err` when it is something that no edit can have
    /// left there.
    fn current(
        &self,
        files: &Files,
        path: &Path,
    ) -> Result<Result<Option<DocumentFile>, ()>, FileError> {
        if checked_parent(files, path).ok() != Some(self.folder) {
            return Ok(Err(()));
        }
        match DocumentFile::workspace_snapshot(files, path, MAX_RECOVERY_BYTES as u64) {
            Ok((file, _)) => Ok(Ok(Some(file))),
            Err(FileError::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(Ok(None)),
            Err(FileError::Io(error)) => Err(error.into()),
            Err(_) => Ok(Err(())),
        }
    }

    /// Refuses a stage when something else took its place.
    fn check_stage(
        &self,
        files: &Files,
        original: &Original,
        stage: &Path,
    ) -> Result<(), FileError> {
        if checked_parent(files, &original.path)? == self.folder
            && checked_parent(files, &stage.join("file"))? == self.stage
        {
            Ok(())
        } else {
            Err(FileError::Conflict)
        }
    }

    /// Where the removed file lies when somebody has changed it there. A program
    /// that had it open can go on writing to it.
    fn changed_removal(
        &self,
        files: &Files,
        original: &Original,
        stage: &Path,
    ) -> io::Result<Option<PathBuf>> {
        let Some(StagedChange::Remove { file, slot }) = &self.change else {
            return Ok(None);
        };
        match self.check_stage(files, original, stage) {
            Ok(()) => {}
            Err(FileError::Io(error)) if error.kind() != io::ErrorKind::NotFound => {
                return Err(error);
            }
            Err(_) => return Ok(None),
        }
        let path = stage.join(&file.name);
        if let Err(error) = files.symlink_metadata(&path) {
            return if error.kind() == io::ErrorKind::NotFound {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let is_untouched = slot.open(files, stage).is_some() || file.open(files, stage).is_some();
        Ok((!is_untouched).then_some(path))
    }

    /// Puts the file back, unless somebody else has changed it.
    fn take_back(
        &self,
        files: &Files,
        original: &Original,
        stage: &Path,
    ) -> Result<Resolution, FileError> {
        let Some(change) = &self.change else {
            return Ok(Resolution::Restored);
        };
        let Ok(found) = self.current(files, &original.path)? else {
            return Ok(Resolution::Conflict);
        };
        if found.as_ref().map(DocumentFile::text) == original.text {
            return Ok(Resolution::Restored);
        }
        match (change, found) {
            (StagedChange::Remove { file, .. }, None) => {
                self.check_stage(files, original, stage)?;
                let Some(file) = file.open(files, stage) else {
                    return Ok(Resolution::Conflict);
                };
                file.workspace_restore_removed(files, &original.path)?;
            }
            (StagedChange::Write(written), Some(file)) if written.is(&file) => {
                match &original.text {
                    Some(text) => {
                        self.check_stage(files, original, stage)?;
                        let former =
                            document_file::stage(files, stage, text, original.properties.as_ref())?;
                        file.workspace_replace(files, former)?;
                    }
                    None => file.workspace_remove(files)?,
                }
            }
            _ => return Ok(Resolution::Conflict),
        }
        files.sync_dir(original.folder_path())?;
        Ok(Resolution::Restored)
    }
}

/// A file that an edit has changed and that needs the user's attention.
#[derive(Debug, thiserror::Error)]
#[error("{message}. Its text from before the edit is in {}", .originals.display())]
pub(super) struct Unrestored {
    pub path: PathBuf,
    message: String,
    /// Has the texts from before the edit.
    originals: PathBuf,
    /// Whether the next start tries it again.
    pub is_retried: bool,
}

impl Unrestored {
    /// The edit removed the file, and another program changed it after that.
    fn changed_removal(path: &Path, kept: &Path, originals: &Path) -> Self {
        let message = format!(
            "{} was removed by an edit and then changed by another program. The changed file is at {}",
            path.display(),
            kept.display()
        );
        Self {
            path: path.to_owned(),
            message,
            originals: originals.to_owned(),
            is_retried: false,
        }
    }
}

/// One edit on disk. Its lock says that somebody takes care of it.
pub(super) struct Journal {
    files: Files,
    owned: Owned,
    manifest: Manifest,
    progress_store: StateStore,
    progress: Progress,
}

impl Journal {
    /// Keeps the originals and the unsaved texts before any file is changed. The
    /// folders go away once nothing is in them.
    pub fn create(
        files: &Files,
        directory: &Path,
        originals: Vec<Original>,
        drafts: EditDrafts,
        folders: BTreeSet<PathBuf>,
    ) -> io::Result<Self> {
        let manifest = Manifest {
            schema: SCHEMA,
            spill_file: recovery::new_recovery_name(),
            drafts,
            originals,
        };
        manifest.check_size()?;
        files.create_dir_all_synced(directory)?;
        let journal = TemporaryFolder::new(files, directory, PREFIX)?;
        let owned = Owned::claim(files, journal.path().join(ORIGINALS))?
            .ok_or_else(|| io::Error::other("the journal of a new edit is locked"))?;
        let progress_store = StateStore::new(files, journal.path().join(PROGRESS));
        let progress = Progress {
            schema: SCHEMA,
            drafts_kept: false,
            steps: Vec::new(),
            folders,
        };
        progress_store.save(&progress)?;
        owned.store.save(&manifest)?;
        files.sync_dir(directory)?;
        journal.keep();
        Ok(Self {
            files: Files::clone(files),
            owned,
            manifest,
            progress_store,
            progress,
        })
    }

    /// Takes over the journal at `directory`. `None` while another process has it,
    /// or when it is one that never came to a change and is gone now.
    pub fn open(files: &Files, directory: &Path) -> io::Result<Option<Self>> {
        let Some(mut owned) = Owned::claim(files, directory.join(ORIGINALS))? else {
            return Ok(None);
        };
        let unreadable = |what| io::Error::other(format!("cannot read {what}"));
        let mut progress_store = StateStore::new(files, directory.join(PROGRESS));
        let progress =
            progress_store.load_versioned::<Progress>(SCHEMA, recovery::MAX_FILE_BYTES)?;
        let manifest =
            (owned.store).load_versioned::<Manifest>(SCHEMA, recovery::MAX_FILE_BYTES)?;
        let (manifest, progress) = match (manifest, progress) {
            (LoadOutcome::Loaded(manifest), LoadOutcome::Loaded(progress)) => (manifest, progress),
            // The originals are written last, so no file was changed yet.
            (LoadOutcome::Fresh, progress) => {
                let has_begun = match progress {
                    LoadOutcome::Fresh => false,
                    LoadOutcome::Loaded(progress) => !progress.steps.is_empty(),
                    _ => true,
                };
                if has_begun || has_damaged_files(files, directory)? {
                    return Err(unreadable(ORIGINALS));
                }
                retire_directory(files, directory)?;
                return Ok(None);
            }
            (LoadOutcome::Loaded(_), _) => return Err(unreadable(PROGRESS)),
            _ => return Err(unreadable(ORIGINALS)),
        };
        manifest.check_size()?;
        if progress.steps.len() > manifest.originals.len() {
            return Err(io::Error::other("it has more changes than files"));
        }
        Ok(Some(Self {
            files: Files::clone(files),
            owned,
            manifest,
            progress_store,
            progress,
        }))
    }

    fn directory(&self) -> &Path {
        let originals = self.owned.store.path();
        originals.parent().expect("a journal is a folder")
    }

    /// Names the journal in [`recovery::RecoveryFile::finished_edits`].
    fn name(&self) -> String {
        name_of(self.directory())
    }

    /// The folder in which the change of the file with this position is prepared. Its
    /// name follows from that of the journal, so it is found again after a crash.
    fn stage(&self, index: usize) -> PathBuf {
        let name = self.name();
        let letters = name.strip_prefix(PREFIX).unwrap_or(&name);
        let folder = self.manifest.originals[index].folder_path();
        folder.join(format!("{STAGE_PREFIX}{letters}-{index}"))
    }

    /// Whether an edit came as far as changing a file.
    pub fn has_begun(&self) -> bool {
        !self.progress.steps.is_empty()
    }

    /// Whether the edit has unsaved texts of open documents.
    pub fn has_drafts(&self) -> bool {
        !self.manifest.drafts.after.is_empty()
    }

    fn stages(&self) -> Vec<PathBuf> {
        let count = self.manifest.originals.len();
        (0..count).map(|index| self.stage(index)).collect()
    }

    fn save_progress(&self) -> io::Result<()> {
        self.progress_store.save(&self.progress).map(drop)
    }

    /// Changes the file of the next original, which is `now` in this folder, or
    /// makes it.
    ///
    /// After an error the file is as before, or [`Self::take_back`] puts it back.
    pub fn change_next(
        &mut self,
        in_folder: FileIdentity,
        now: Option<&(DocumentFile, Properties)>,
        to: Option<&FileImage>,
    ) -> Result<(), FileError> {
        let files = Files::clone(&self.files);
        let index = self.progress.steps.len();
        let original = &self.manifest.originals[index];
        let (path, folder) = (original.path.clone(), original.folder_path().to_owned());
        if checked_parent(&files, &path)? != in_folder {
            return Err(FileError::Conflict);
        }
        let stage = TemporaryFolder::at(&files, &self.stage(index))?;
        files.sync_dir(&folder)?;
        // Noted before anything is in it, so nothing ever stays behind.
        self.progress.steps.push(Step {
            folder: in_folder,
            stage: files.metadata(stage.path())?.identity,
            change: None,
            resolution: None,
        });
        self.save_progress()?;
        let stage = stage.keep();
        match (to, now) {
            (Some(image), now) => {
                let properties = now.map(|(_, properties)| properties);
                let properties = properties.or(image.properties.as_ref());
                let written = document_file::stage(&files, &stage, &image.text, properties)?;
                let change = StagedChange::Write(Staged::new(&written, &image.text)?);
                self.note(index, change)?;
                match now {
                    Some((file, _)) => file.workspace_replace(&files, written)?,
                    None => document_file::publish_new(&files, &path, written)?,
                }
                files.sync_dir(&folder)?;
            }
            (None, Some((file, _))) => {
                let slot = TemporaryFile::new(&files, &stage, "removed-")?;
                let removed = Staged {
                    name: name_of(slot.path()),
                    identity: file.file_identity(),
                    digest: *file.digest(),
                };
                let slot_now = Staged::new(&slot, "")?;
                self.note(
                    index,
                    StagedChange::Remove {
                        file: removed,
                        slot: slot_now,
                    },
                )?;
                file.workspace_move_out(&files, &slot.keep().0)?;
                // It is somewhere at any time, even if the computer goes out.
                files.sync_dir(&stage)?;
                files.sync_dir(&folder)?;
            }
            (None, None) => {}
        }
        Ok(())
    }

    fn note(&mut self, index: usize, change: StagedChange) -> io::Result<()> {
        self.progress.steps[index].change = Some(change);
        self.save_progress()
    }

    /// Refuses the change of the file with this position when it was a removal and
    /// another program has changed the file since.
    pub fn check_removal(&self, index: usize) -> Result<(), FileError> {
        let (step, original) = (&self.progress.steps[index], &self.manifest.originals[index]);
        match step.changed_removal(&self.files, original, &self.stage(index))? {
            Some(_) => Err(FileError::Conflict),
            None => Ok(()),
        }
    }

    /// Makes the edit final. It is never taken back after this.
    pub fn commit(&self) -> io::Result<()> {
        let is_marked = std::cell::Cell::new(false);
        let saved = StateStore::new(&self.files, self.directory().join(COMMITTED))
            .save_observed(&true, || is_marked.set(true));
        // The marker counts once it has its name, whatever fails after that.
        match saved {
            Err(error) if !is_marked.get() => Err(error),
            _ => Ok(()),
        }
    }

    pub fn is_committed(&self) -> bool {
        self.files.is_file(&self.directory().join(COMMITTED))
    }

    /// Puts all files back, the last one first. Files that somebody else has
    /// changed stay as they are. Each file is noted, so repeating this after a
    /// failure does and tells nothing about those that are done.
    pub fn take_back(&mut self) -> Vec<Unrestored> {
        let mut unrestored = Vec::new();
        let stages = self.stages();
        let originals = self.owned.store.path();
        for (index, step) in self.progress.steps.iter_mut().enumerate().rev() {
            if step.resolution.is_some() {
                continue;
            }
            let (original, stage) = (&self.manifest.originals[index], &stages[index]);
            let path = &original.path;
            let result = match step.changed_removal(&self.files, original, stage) {
                Ok(Some(changed)) => match put_back(&self.files, &changed, path) {
                    Ok(true) => Ok(Resolution::Conflict),
                    Ok(false) => {
                        step.resolution = Some(Resolution::Conflict);
                        unrestored.push(Unrestored::changed_removal(path, &changed, originals));
                        continue;
                    }
                    Err(error) => Err(error.into()),
                },
                Ok(None) => step.take_back(&self.files, original, stage),
                Err(error) => Err(error.into()),
            };
            step.resolution = result.as_ref().ok().copied();
            let shown = path.display();
            let message = match &result {
                Ok(Resolution::Restored) => continue,
                Ok(Resolution::Conflict) => {
                    format!("{shown} stays as it is, as it was changed during the edit")
                }
                Err(error) => {
                    format!("Cannot restore {shown}: {error}. The next start tries it again")
                }
            };
            unrestored.push(Unrestored {
                path: path.clone(),
                message,
                originals: originals.to_owned(),
                is_retried: result.is_err(),
            });
        }
        // Only a repetition reads it, which finds nothing to do for a file that is back.
        let _ = self.save_progress();
        unrestored
    }

    /// Whether the file with this position was changed and put back.
    pub fn is_restored(&self, index: usize) -> bool {
        (self.progress.steps.get(index)).is_some_and(|step| {
            step.change.is_some() && step.resolution == Some(Resolution::Restored)
        })
    }

    /// The files that a final edit has removed and other programs have changed since.
    /// The journal then stays for the user.
    pub fn changed_removals(&mut self) -> io::Result<Vec<Unrestored>> {
        let mut changed = Vec::new();
        let stages = self.stages();
        let originals = self.owned.store.path();
        let files = self.manifest.originals.iter().zip(&stages);
        for (step, (original, stage)) in self.progress.steps.iter_mut().zip(files) {
            if let Some(kept) = step.changed_removal(&self.files, original, stage)? {
                step.resolution = Some(Resolution::Conflict);
                let path = &original.path;
                changed.push(Unrestored::changed_removal(path, &kept, originals));
            }
        }
        Ok(changed)
    }

    /// Removes what is left beside the edited files, except for removed files that
    /// were changed since. Returns whether there are any of those.
    pub fn clean_up(&self) -> io::Result<bool> {
        let mut has_changed = false;
        let stages = self.stages();
        for ((step, original), stage) in
            (self.progress.steps.iter().zip(&self.manifest.originals)).zip(&stages)
        {
            if step
                .changed_removal(&self.files, original, stage)?
                .is_some()
            {
                has_changed = true;
                continue;
            }
            match step.check_stage(&self.files, original, stage) {
                Ok(()) => self.files.remove_dir_all(stage).or_else(missing)?,
                Err(FileError::Io(error)) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(error);
                }
                Err(_) => {}
            }
        }
        if let Some(unused) = stages.get(self.progress.steps.len()) {
            // The edit may have ended before this one was noted. It is empty then.
            let _ = self.files.remove_dir(unused);
        }
        remove_empty(&self.files, &self.progress.folders);
        Ok(has_changed)
    }

    /// The unsaved texts, unless they are kept elsewhere already.
    pub fn handoff(&self) -> Option<Handoff> {
        if self.progress.drafts_kept {
            return None;
        }
        (self.manifest).handoff(self.name(), self.is_committed())
    }

    /// Ends the care for an edit whose unsaved texts nobody needs any more. The journal
    /// is deleted, unless the next start has something left to do or to tell, or the
    /// user was told about a file that is not as they expect. In that case it stays for
    /// good, and nothing reads it again.
    pub fn close(&mut self) -> io::Result<()> {
        self.progress.drafts_kept = true;
        self.save_progress()?;
        let has =
            |resolution| (self.progress.steps.iter()).any(|step| step.resolution == resolution);
        if has(None) && !self.is_committed() {
            return Ok(());
        }
        let has_changed = self.clean_up()?;
        if has(Some(Resolution::Conflict)) {
            let archived = StateStore::new(&self.files, self.directory().join(ARCHIVED));
            archived.save(&true)?;
        } else if !has_changed {
            retire_directory(&self.files, self.directory())?;
        }
        Ok(())
    }
}

/// Moves a removed file back to its `path`. Returns false when that is taken.
fn put_back(files: &Files, removed: &Path, path: &Path) -> io::Result<bool> {
    match files.rename_new(removed, path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        renamed => renamed?,
    }
    files.sync_dir(path.parent().expect("a file is in a folder"))?;
    Ok(true)
}

/// The last part of a path that RetroWork has made up itself.
fn name_of(path: &Path) -> String {
    let name = path.file_name().expect("it has a name");
    name.to_string_lossy().into_owned()
}

/// Whether a file of the journal at `directory` was set aside as unreadable.
fn has_damaged_files(files: &Files, directory: &Path) -> io::Result<bool> {
    for entry in files.read_dir(directory)? {
        let name = entry?.name;
        let name = name.to_string_lossy();
        if name == COMMITTED || name.contains(".corrupt-") {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Removes the folders that have nothing in them, the inner ones first. It does
/// not matter when one stays.
pub(super) fn remove_empty(files: &Files, folders: &BTreeSet<PathBuf>) {
    for folder in folders.iter().rev() {
        let _ = files.remove_dir(folder);
    }
}

/// Gives the journal a name under which nothing is recovered from it, then deletes it.
fn retire_directory(files: &Files, directory: &Path) -> io::Result<()> {
    let name = directory.file_name().expect("a journal has a name");
    let retired = directory.with_file_name(format!("{RETIRED}{}", name.to_string_lossy()));
    files.rename(directory, &retired).or_else(missing)?;
    files.sync_dir(directory.parent().expect("journals are in a folder"))?;
    files.remove_dir_all(&retired).or_else(missing)
}

/// Deletes a retired journal, unless another process is about to.
pub(super) fn delete_retired(files: &Files, directory: &Path) -> io::Result<()> {
    match Owned::claim(files, directory.join(ORIGINALS))? {
        Some(_lock) => files.remove_dir_all(directory).or_else(missing),
        None => Ok(()),
    }
}

/// Accepts that something is gone already.
fn missing(error: io::Error) -> io::Result<()> {
    if error.kind() == io::ErrorKind::NotFound {
        Ok(())
    } else {
        Err(error)
    }
}
