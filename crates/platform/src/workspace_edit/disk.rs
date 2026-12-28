//! The part of an edit that runs beside the files.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use retrowork_host::{
    files::Files,
    place::Place,
    work::{Link, Lost, Work},
};
use serde::{Deserialize, Serialize};

use super::{
    EditError, FileImage,
    capture::{Found, check_vacant, has_folder},
    journal::{EditDrafts, EditJournals, Journal, Original, remove_empty},
};
use crate::document_file::{
    Baseline, DocumentFile, FileError, FileIdentity, Properties, SearchFileVersion, checked_parent,
};

/// Changes files as one edit: all of them, or none.
///
/// The window has the last word, as it has the open documents. It is asked when all
/// files are written, and replaces its texts in the turn in which it agrees.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct EditFiles {
    pub changes: Vec<DiskChange>,
    /// The files of open documents that only change in the window.
    pub searched: Vec<SearchedFile>,
    /// Folders to remove once nothing is in them.
    pub folders: BTreeSet<PathBuf>,
    /// Goes on without the files that cannot be changed, if the window agrees.
    pub leaves_out: bool,
    pub drafts: EditDrafts,
}

/// The change of one file.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct DiskChange {
    pub path: PathBuf,
    /// The bytes that its text may have.
    pub limit: u64,
    pub from: Found,
    /// `None` removes the file.
    pub to: Option<FileImage>,
}

/// The file of an open document as it was when it was searched.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SearchedFile {
    pub saved: Baseline,
    pub version: SearchFileVersion,
}

impl SearchedFile {
    fn check(&self, files: &Files) -> Result<(), FileError> {
        self.version.check(files, self.saved.path())?;
        self.saved.check_workspace_baseline(files)?;
        self.version.check(files, self.saved.path())
    }
}

/// What files are now, by their paths.
pub(crate) type FoundFiles = BTreeMap<PathBuf, Found>;

/// How far an edit is. It then waits for a [`Decision`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Progress {
    /// Nothing was changed yet. These files cannot be.
    Checked(Vec<EditError>),
    /// All files have their new contents.
    Written(FoundFiles),
}

/// What the window says to an edit.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Decision {
    /// Goes on with what is left.
    GoOn {
        /// The files that stay as they are.
        skipped: Vec<PathBuf>,
        /// The open documents that still change, by their numbers.
        documents: Vec<u64>,
    },
    /// The edit is final.
    Commit,
    /// The files are to be as they were, for this reason.
    TakeBack(EditError),
}

/// What became of the files of an edit.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Outcome {
    pub result: Result<(), EditError>,
    /// The files that were changed and put back again.
    pub restored: FoundFiles,
    /// The folders to remove once nothing is in them, with those the edit has made.
    pub folders: BTreeSet<PathBuf>,
    /// Why the edit can neither be made again nor taken back.
    pub broken: Option<EditError>,
    /// The journal that has the unsaved texts of open documents until the window
    /// has kept them.
    pub journal: Option<String>,
}

impl Outcome {
    fn new(result: Result<(), EditError>, folders: BTreeSet<PathBuf>) -> Self {
        Self {
            result,
            restored: FoundFiles::new(),
            folders,
            broken: None,
            journal: None,
        }
    }
}

/// An error that is not about one of the files.
fn general(reason: impl std::fmt::Display) -> EditError {
    EditError::at(Path::new("workspace edit"), reason)
}

impl Work for EditFiles {
    const NAME: &'static str = "edit files";
    type Request = Decision;
    type Event = Progress;
    type Answer = Outcome;

    fn run(self, place: &Place, link: &Link<Decision, Progress>) -> Outcome {
        // A place that keeps nothing has them among the temporary files, where nobody
        // looks for interrupted edits.
        let temporary = EditJournals::in_folder(std::env::temp_dir());
        let own = place.shared::<EditJournals>().next();
        self.run_with(own.unwrap_or(&temporary), place.files(), link)
    }

    fn lost(lost: Lost) -> Outcome {
        let error = general(lost);
        Outcome {
            broken: Some(error.clone()),
            ..Outcome::new(Err(error), BTreeSet::new())
        }
    }
}

impl EditFiles {
    fn run_with(
        self,
        journals: &EditJournals,
        files: &Files,
        link: &Link<Decision, Progress>,
    ) -> Outcome {
        if !journals.has_room() {
            let error = general("too many earlier edits wait for their unsaved texts to be kept");
            return Outcome::new(Err(error), self.folders);
        }
        let mut editing = Editing {
            files,
            link,
            targets: Vec::new(),
            searched: self.searched,
            folders: self.folders,
            journal: None,
        };
        let mut drafts = self.drafts;
        let made = editing
            .check(self.changes, self.leaves_out, &mut drafts)
            .and_then(|()| editing.write(journals, drafts));
        editing.end(journals, made)
    }
}

struct Editing<'a> {
    files: &'a Files,
    link: &'a Link<Decision, Progress>,
    targets: Vec<Target>,
    searched: Vec<SearchedFile>,
    folders: BTreeSet<PathBuf>,
    /// There is one from the first change on.
    journal: Option<Journal>,
}

/// A file that is changed.
struct Target {
    path: PathBuf,
    limit: u64,
    /// `None` when the edit makes it.
    folder: Option<FileIdentity>,
    from: Option<(DocumentFile, Properties)>,
    to: Option<FileImage>,
}

impl Target {
    /// Reads the file, which must still be as the window knows it.
    fn check(files: &Files, change: DiskChange, leaves_out: bool) -> Result<Self, EditError> {
        let DiskChange {
            path,
            limit,
            from,
            to,
        } = change;
        let is_in_folder = from.file.is_some() || has_folder(files, &path);
        let checked = (|| {
            if is_in_folder && Some(checked_parent(files, &path)?) != from.folder {
                return Ok(None);
            }
            let Some(file) = &from.file else {
                check_vacant(files, &path)?;
                return Ok(Some(None));
            };
            if leaves_out {
                file.check_replacement_parent(files)?;
            }
            Ok(Some(Some(file.workspace_reopen(files)?)))
        })();
        let checked = checked.map_err(|error: FileError| EditError::at(&path, error))?;
        let from_now = checked.ok_or_else(|| EditError::at(&path, "its folder was replaced"))?;
        Ok(Self {
            path,
            limit,
            // One that went away since is made again.
            folder: from.folder.filter(|_| is_in_folder),
            from: from_now,
            to,
        })
    }

    fn at(&self, error: impl std::fmt::Display) -> EditError {
        EditError::at(&self.path, error)
    }

    /// Looks at the file, which must have this text now.
    fn look(&self, files: &Files, text: Option<&str>) -> Result<Found, FileError> {
        let file = match DocumentFile::workspace_snapshot(files, &self.path, self.limit) {
            Ok((file, _)) => Some(file),
            Err(FileError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        if file.as_ref().map(DocumentFile::text).as_deref() != text {
            return Err(FileError::Conflict);
        }
        Ok(Found {
            file: file.map(DocumentFile::into_baseline),
            folder: checked_parent(files, &self.path).ok(),
        })
    }
}

impl Editing<'_> {
    /// Tells the window how far the edit is, and returns what it decides.
    fn ask(&self, progress: Progress) -> Result<Decision, EditError> {
        let decision = (self.link.tell(progress))
            .then(|| self.link.requests().recv().ok())
            .flatten();
        match decision {
            Some(Decision::TakeBack(error)) => Err(error),
            Some(decision) => Ok(decision),
            None => Err(general("the window closed during the edit")),
        }
    }

    /// Checks all files before the first change.
    fn check(
        &mut self,
        changes: Vec<DiskChange>,
        leaves_out: bool,
        drafts: &mut EditDrafts,
    ) -> Result<(), EditError> {
        let mut refused = Vec::new();
        for change in changes {
            match Target::check(self.files, change, leaves_out) {
                Ok(target) => self.targets.push(target),
                Err(error) => refused.push(error),
            }
        }
        for file in &self.searched {
            if let Err(error) = file.check(self.files) {
                refused.push(EditError::at(file.saved.path(), error));
            }
        }
        if !leaves_out {
            return refused.into_iter().next().map_or(Ok(()), Err);
        }
        let Decision::GoOn { skipped, documents } = self.ask(Progress::Checked(refused))? else {
            return Err(general("it was made final before it was written"));
        };
        let is_skipped = |path: &Path| skipped.iter().any(|skipped| skipped == path);
        self.targets.retain(|target| !is_skipped(&target.path));
        self.searched.retain(|file| !is_skipped(file.saved.path()));
        drafts.keep(&documents);
        Ok(())
    }

    /// Changes the files, and makes the edit final when the window agrees.
    fn write(&mut self, journals: &EditJournals, drafts: EditDrafts) -> Result<(), EditError> {
        let mut written = FoundFiles::new();
        if let Some(first) = self.targets.first() {
            let missing = self.missing_folders();
            self.folders.extend(missing.iter().cloned());
            let originals = self.targets.iter().map(|target| Original {
                path: target.path.clone(),
                text: target.from.as_ref().map(|(file, _)| file.text()),
                properties: (target.from.as_ref()).map(|(_, properties)| properties.clone()),
            });
            let journal = Journal::create(
                self.files,
                journals.directory(),
                originals.collect(),
                drafts,
                self.folders.clone(),
            )
            .map_err(|error| first.at(error))?;
            let journal = self.journal.insert(journal);
            for folder in &missing {
                (self.files.create_dir_all_synced(folder))
                    .map_err(|error| EditError::at(folder, error))?;
            }
            for target in &self.targets {
                let folder =
                    (target.folder).map_or_else(|| checked_parent(self.files, &target.path), Ok);
                folder
                    .and_then(|folder| {
                        journal.change_next(folder, target.from.as_ref(), target.to.as_ref())
                    })
                    .map_err(|error| target.at(error))?;
            }
            for (index, target) in self.targets.iter().enumerate() {
                let text = target.to.as_ref().map(FileImage::text);
                let found = (journal.check_removal(index))
                    .and_then(|()| target.look(self.files, text))
                    .map_err(|error| target.at(error))?;
                written.insert(target.path.clone(), found);
            }
        }
        for file in &self.searched {
            let path = file.saved.path();
            (file.version.check(self.files, path)).map_err(|error| EditError::at(path, error))?;
        }
        let Decision::Commit = self.ask(Progress::Written(written))? else {
            return Err(general("nobody made it final"));
        };
        (self.journal.as_ref()).map_or(Ok(()), |journal| journal.commit().map_err(general))
    }

    /// The folders to make for new files, the outer ones first.
    fn missing_folders(&self) -> BTreeSet<PathBuf> {
        let targets = (self.targets.iter()).filter(|target| target.folder.is_none());
        targets
            .flat_map(|target| {
                let folders = target.path.ancestors().skip(1);
                folders.take_while(|folder| !self.files.exists(folder))
            })
            .map(Path::to_owned)
            .collect()
    }

    /// Cleans up after the edit, or takes it back when it was not made.
    fn end(mut self, journals: &EditJournals, made: Result<(), EditError>) -> Outcome {
        let mut outcome = Outcome::new(made, self.folders);
        let Some(mut journal) = self.journal.take() else {
            remove_empty(self.files, &outcome.folders);
            return outcome;
        };
        let Err(error) = &mut outcome.result else {
            // What cannot be deleted now is by the next start.
            if journal.has_drafts() {
                let _ = journal.clean_up();
                outcome.journal = Some(journals.hold(journal));
            } else {
                let _ = journal.close();
            }
            return outcome;
        };
        let unrestored = journal.take_back();
        for file in &unrestored {
            error.add(file);
        }
        outcome.broken = (unrestored.first()).map(|file| EditError::at(&file.path, file));
        let restored: Vec<_> = (self.targets.iter().enumerate())
            .filter(|(index, _)| journal.is_restored(*index))
            .map(|(_, target)| target)
            .collect();
        // The window still has the unsaved texts.
        let _ = journal.close();
        if unrestored.iter().any(|file| file.is_retried) {
            // Nobody else is to try it while this window knows how the files should be.
            journals.hold(journal);
        }
        for target in restored {
            let text = target.from.as_ref().map(|(file, _)| file.text());
            // A file that has changed again is refused when the edit is tried again.
            if let Ok(found) = target.look(self.files, text.as_deref()) {
                outcome.restored.insert(target.path.clone(), found);
            }
        }
        outcome
    }
}
