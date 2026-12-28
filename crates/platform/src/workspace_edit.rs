//! Checked changes of texts and files, shared by the tools that edit.
//!
//! A [`WorkspaceEdit`] changes all of its files and open documents, or none of
//! them. The window plans it, checks the open documents and replaces their texts.
//! What happens to files runs beside them.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
};

use ropey::Rope;
use serde::{Deserialize, Serialize};

use crate::{
    DocumentId, NativeValue, Shell, ViewEvent,
    document_file::{Baseline, FileError, FileIdentity, Properties, SearchFileVersion, moved_path},
    document_session::{Blank, DocumentSession},
    recovery::Live,
    shell::ShellRequest,
};

mod capture;
mod carry;
mod disk;
mod journal;
mod recover;

pub use capture::{CaptureFiles, Captured, ScannedFile};
pub use carry::{Check, Finished, How};
pub use journal::EditJournals;

use capture::Found;
pub(crate) use disk::EditFiles;
use disk::{DiskChange, FoundFiles, SearchedFile};
use journal::EditDrafts;
pub(crate) use journal::Handoff;
pub(crate) use recover::{ForgetEdit, RecoveredEdits, recover};

/// The file and reason for a refused edit, including any failed restoration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{path}: {reason}", path = .path.display())]
pub struct EditError {
    path: PathBuf,
    reason: String,
}

impl EditError {
    /// Reports why an edit could not proceed at this path.
    pub fn at(path: &Path, reason: impl std::fmt::Display) -> Self {
        Self {
            path: path.to_owned(),
            reason: reason.to_string(),
        }
    }

    /// Adds what else went wrong.
    fn add(&mut self, more: impl std::fmt::Display) {
        let _ = write!(self.reason, "\n{more}");
    }
}

/// An open document whose text is changed.
struct Open {
    document: DocumentId,
    session: DocumentSession,
    revision: u64,
    saved: u64,
    /// What was found at its path, for an edit that also changes the file.
    captured: Option<Result<(Found, Option<FileImage>), EditError>>,
    /// Its file, if the edit removes or moves that.
    file: Option<OpenFile>,
    searched: Option<SearchedFile>,
}

struct OpenFile {
    found: Found,
    original: FileImage,
}

/// The text of a file, with the properties of one that is replaced or moved.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileImage {
    text: Arc<str>,
    properties: Option<Properties>,
}

impl FileImage {
    /// The exact text, with line endings preserved.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Changes the text and keeps the properties of the file.
    pub fn with_text(&self, text: Arc<str>) -> Self {
        Self {
            text,
            properties: self.properties.clone(),
        }
    }

    /// The contents of a new file.
    pub fn new(text: Arc<str>) -> Self {
        Self {
            text,
            properties: None,
        }
    }
}

/// What a change starts from.
enum Source {
    /// The text in the window.
    Open(Box<Open>),
    /// What was found on the disk.
    Disk(Box<Found>),
}

/// An open document, a closed file or a path without one, checked before a change
/// of it is planned.
pub struct Target {
    path: PathBuf,
    limit: u64,
    source: Source,
    image: Option<FileImage>,
}

impl Target {
    /// Takes the open document at the captured path, or else what was found there.
    pub fn new(shell: &Shell, captured: Captured) -> Result<Self, EditError> {
        let Captured { path, limit, found } = captured;
        if let Some(mut target) = Self::of_open_document(shell, &path, limit)? {
            if let Source::Open(open) = &mut target.source {
                open.captured = Some(found);
            }
            return Ok(target);
        }
        check_dependency_source(shell, &path)?;
        let (found, image) = found?;
        check_closed(shell, &path, found.file.as_ref(), None)?;
        Ok(Self {
            path,
            limit,
            source: Source::Disk(Box::new(found)),
            image,
        })
    }

    /// Takes the open document at `path`, if there is one. As nobody looks at its file,
    /// it can only get another text.
    pub fn of_open_document(
        shell: &Shell,
        path: &Path,
        limit: u64,
    ) -> Result<Option<Self>, EditError> {
        check_dependency_source(shell, path)?;
        Ok(session_at(shell, path).map(|(document, session)| Self {
            path: path.to_owned(),
            limit,
            source: Source::Open(Box::new(Open::new(document, session))),
            image: None,
        }))
    }

    /// Takes a closed file as a search has read it.
    pub fn scanned_file(
        shell: &Shell,
        scanned: &ScannedFile,
        limit: u64,
    ) -> Result<Self, EditError> {
        let file = scanned.file.baseline();
        let path = file.path();
        check_dependency_source(shell, path)?;
        check_closed(shell, path, Some(file), None)?;
        Ok(Self {
            path: path.to_owned(),
            limit,
            source: Source::Disk(Box::new(Found {
                file: Some(file.clone()),
                folder: Some(scanned.folder),
            })),
            image: Some(FileImage {
                text: scanned.text(),
                properties: Some(scanned.properties.clone()),
            }),
        })
    }

    /// Takes the open document whose text was searched. Refuses one that was closed or
    /// edited since, is being saved or is read-only. The expected values are
    /// its number, its revision and that of its saved text.
    pub fn scanned_session(
        shell: &Shell,
        path: PathBuf,
        limit: u64,
        expected: (DocumentId, u64, u64),
        version: SearchFileVersion,
    ) -> Result<Self, EditError> {
        check_dependency_source(shell, &path)?;
        let (document, session) = session_at(shell, &path)
            .ok_or_else(|| EditError::at(&path, "the searched document closed"))?;
        let mut open = Open::new(document, session);
        if (document, open.revision, open.saved) != expected {
            return Err(EditError::at(
                &path,
                "the document changed since the search",
            ));
        }
        let saved = open.session.rename_baseline();
        open.searched = Some(SearchedFile {
            saved: saved.map_err(|error| EditError::at(&path, error))?,
            version,
        });
        open.check_writable(&path)?;
        Ok(Self {
            path,
            limit,
            source: Source::Open(Box::new(open)),
            image: None,
        })
    }

    /// The session and revision captured for an open document.
    pub fn open(&self) -> Option<(DocumentId, &DocumentSession, u64)> {
        match &self.source {
            Source::Open(open) => Some((open.document, &open.session, open.revision)),
            Source::Disk(_) => None,
        }
    }

    /// The closed file at the path, with its text.
    pub fn closed(&self) -> Option<(&Baseline, &FileImage)> {
        match &self.source {
            Source::Disk(found) => found.file.as_ref().zip(self.image.as_ref()),
            Source::Open(_) => None,
        }
    }

    /// Plans removing the file at this path. For a move, the destination must be a
    /// separate creation in the same edit. An open document follows that path, and
    /// its unsaved text stays apart from the saved one.
    pub fn remove(
        mut self,
        destination: Option<PathBuf>,
        label: String,
    ) -> Result<Change, EditError> {
        if let Source::Open(open) = &mut self.source {
            let at = |reason: &str| EditError::at(&self.path, reason);
            let captured = open.captured.take();
            let (found, original) = captured.ok_or_else(|| at("nobody looked at its file"))??;
            let original = original.ok_or_else(|| at("the file is gone"))?;
            let is_saved = |file: &Baseline| open.session.matches_saved_file(file);
            if !found.file.as_ref().is_some_and(is_saved) {
                return Err(at("the saved file changed"));
            }
            open.file = Some(OpenFile { found, original });
        }
        let mut change = self.change(None, Vec::new(), Some(label))?;
        change.destination = destination;
        Ok(change)
    }

    /// Plans a text replacement or, for a closed path, a creation or deletion.
    /// The editor of an open file then lets the user fill in `blanks`. A caller can
    /// supply a label describing a resource operation in the preview.
    pub fn change(
        self,
        after: Option<FileImage>,
        blanks: Vec<Blank>,
        label: Option<String>,
    ) -> Result<Change, EditError> {
        let length = after.as_ref().map_or(0, |image| image.text.len());
        if length as u64 > self.limit {
            return Err(EditError::at(&self.path, FileError::TooLarge(self.limit)));
        }
        if matches!(&self.source, Source::Open(open) if open.file.is_none()) && after.is_none() {
            return Err(EditError::at(
                &self.path,
                "use a resource removal to delete or move an open document",
            ));
        }
        let before = self
            .open()
            .map(|(_, session, _)| FileImage::new(Arc::from(session.text().to_string())))
            .or(self.image);
        Ok(Change {
            path: self.path,
            limit: self.limit,
            source: self.source,
            before,
            after,
            blanks,
            label,
            destination: None,
            disk_after: None,
        })
    }
}

/// A planned change of one path, with what it expects there.
pub struct Change {
    path: PathBuf,
    limit: u64,
    source: Source,
    before: Option<FileImage>,
    after: Option<FileImage>,
    blanks: Vec<Blank>,
    label: Option<String>,
    /// The path that the file has after the edit, if it moves.
    destination: Option<PathBuf>,
    /// The text of the file after the edit, when an open document that moves here has
    /// an unsaved one.
    disk_after: Option<FileImage>,
}

impl Change {
    /// The saved file of an open document that is removed or moved, for callers that
    /// know themselves what it should be.
    pub fn removed_file(&self) -> Option<&Baseline> {
        self.open()?.file.as_ref()?.found.file.as_ref()
    }

    fn open(&self) -> Option<&Open> {
        match &self.source {
            Source::Open(open) => Some(open),
            Source::Disk(_) => None,
        }
    }

    /// Where the file is before the edit, or before its undo.
    fn place(&self, forward: bool) -> &Path {
        let moved = self.destination.as_deref().filter(|_| !forward);
        moved.unwrap_or(&self.path)
    }

    fn changes_text(&self) -> bool {
        self.before.as_ref().map(FileImage::text) != self.after.as_ref().map(FileImage::text)
    }

    /// Checks that the window still is as the edit expects it. The document `own`
    /// belongs to the edit.
    fn check_window(
        &self,
        shell: &Shell,
        forward: bool,
        own: Option<DocumentId>,
    ) -> Result<(), EditError> {
        check_dependency_source(shell, &self.path)?;
        let open = match &self.source {
            Source::Open(open) => open,
            Source::Disk(found) => {
                return check_closed(shell, &self.path, found.file.as_ref(), own);
            }
        };
        let path = self.place(forward);
        open.check_writable(path)?;
        let is_detached = !forward && open.file.is_some() && self.destination.is_none();
        // A save leaves the text as it is. It only matters to an edit of
        // the file itself, or one that was planned from the saved text.
        let reads_file = open.file.is_some() || open.searched.is_some();
        let is_unchanged = shell
            .document(open.document)
            .and_then(|document| document.provider.session())
            .is_some_and(|session| {
                !session.status().saving
                    && session.path() == path
                    && session.removed_by_edit() == is_detached
                    && session == open.session
                    && session.revision() == open.revision
                    && (!reads_file || session.baseline() == open.saved)
            });
        if is_unchanged {
            Ok(())
        } else {
            Err(EditError::at(path, "the document changed"))
        }
    }

    /// The open document of the file that this change created, if any. Undoing
    /// closes it, which is refused once it holds more than the edit wrote.
    fn created_document(&self, shell: &Shell) -> Result<Option<DocumentId>, EditError> {
        let (None, Some(written)) = (&self.before, &self.after) else {
            return Ok(None);
        };
        let Some(index) = (shell.documents().iter())
            .position(|document| document.backing_file() == Some(self.path.as_path()))
        else {
            return Ok(None);
        };
        let document = &shell.documents()[index];
        if shell.document_can_close(index).is_err()
            || (document.provider.session()).is_some_and(|source| source.text() != *written.text)
        {
            return Err(EditError::at(&self.path, "the document changed"));
        }
        Ok(Some(document.id))
    }

    /// What the edit expects on the disk, if it changes that.
    fn found(&self) -> Option<&Found> {
        match &self.source {
            Source::Disk(found) => Some(found),
            Source::Open(open) => open.file.as_ref().map(|file| &file.found),
        }
    }

    fn found_mut(&mut self) -> Option<&mut Found> {
        match &mut self.source {
            Source::Disk(found) => Some(found),
            Source::Open(open) => open.file.as_mut().map(|file| &mut file.found),
        }
    }

    /// What the file at the path has after the edit, or after its undo.
    fn on_disk(&self, forward: bool) -> Option<&FileImage> {
        match &self.source {
            _ if forward => self.disk_after.as_ref().or(self.after.as_ref()),
            Source::Open(open) => open.file.as_ref().map(|file| &file.original),
            Source::Disk(_) => self.before.as_ref(),
        }
    }
}

fn open_text<'a>(
    before: Option<&'a FileImage>,
    after: Option<&'a FileImage>,
    forward: bool,
    moved: Option<&'a FileImage>,
) -> &'a str {
    let image = if forward {
        after.or(moved).or(before)
    } else {
        before
    };
    image.expect("open documents retain their text").text()
}

impl Open {
    fn new(document: DocumentId, session: DocumentSession) -> Self {
        Self {
            document,
            revision: session.revision(),
            saved: session.baseline(),
            session,
            captured: None,
            file: None,
            searched: None,
        }
    }

    fn check_writable(&self, path: &Path) -> Result<(), EditError> {
        if self.session.is_read_only() {
            return Err(EditError::at(path, "the document is read-only"));
        }
        if self.session.edits_protected() {
            return Err(EditError::at(path, "a file update is in progress"));
        }
        if self.searched.is_some() {
            let saved = self.session.rename_baseline();
            saved.map_err(|error| EditError::at(path, error))?;
        }
        Ok(())
    }
}

/// One file to display in a workspace edit preview. Missing text means an
/// absent path. Empty text means an existing empty file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewFile {
    /// The file's path.
    pub path: PathBuf,
    /// The path before the edit, if the file moves to this one.
    pub moved_from: Option<PathBuf>,
    /// The name to show instead of the path; `None` shows the path.
    pub label: Option<String>,
    /// The text before the edit; `None` when the file does not exist.
    pub before: Option<Arc<str>>,
    /// The text after the edit; `None` when the file will not exist.
    pub after: Option<Arc<str>>,
}

/// The decision sent to the provider of a workspace edit preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewDecision {
    /// Confirms the pending edit.
    Apply,
    /// Discards the pending edit.
    Cancel,
}

impl From<PreviewDecision> for ViewEvent {
    fn from(decision: PreviewDecision) -> Self {
        Self::Native(NativeValue::new(decision))
    }
}

/// A checked, reversible edit of several files and open documents.
///
/// Files are written before texts in the window change. When one cannot be written,
/// those before it get their former contents again. The default changes nothing.
#[derive(Default)]
pub struct WorkspaceEdit {
    changes: Vec<Change>,
    /// The folders that go away when this edit or its undo empties them.
    folders: BTreeSet<PathBuf>,
    /// The folders that move with everything in them, by their old and new paths.
    moved_folders: Vec<(PathBuf, PathBuf)>,
    preview: bool,
    applied: bool,
    /// Why nobody can say any more what the files are.
    broken: Option<EditError>,
}

impl WorkspaceEdit {
    /// Builds an edit with at most one change per path.
    pub fn new(mut changes: Vec<Change>) -> Result<Self, EditError> {
        let mut paths = HashSet::new();
        for change in &changes {
            if !paths.insert(&change.path) {
                return Err(EditError::at(&change.path, "the edit names the file twice"));
            }
        }
        let moves: Vec<_> = changes
            .iter()
            .filter_map(|change| {
                let file = change.open()?.file.as_ref()?;
                Some((change.destination.clone()?, file.original.clone()))
            })
            .collect();
        for (destination, saved) in moves {
            let target = changes
                .iter_mut()
                .find(|change| {
                    change.path == destination && change.before.is_none() && change.after.is_some()
                })
                .ok_or_else(|| {
                    EditError::at(&destination, "an open move needs a vacant destination")
                })?;
            if target.disk_after.replace(saved).is_some() {
                return Err(EditError::at(
                    &destination,
                    "multiple documents move to this path",
                ));
            }
        }
        let preview = changes.len() > 1 || changes.iter().any(|change| change.found().is_some());
        changes.retain(Change::changes_text);
        Ok(Self {
            changes,
            preview,
            ..Self::default()
        })
    }

    /// Says that the edit moves every file of these folders, each from its first to
    /// its second path. The empty folders that this leaves go away.
    pub fn moving(mut self, folders: Vec<(PathBuf, PathBuf)>) -> Self {
        self.folders
            .extend(folders.iter().map(|(from, _)| from.clone()));
        self.moved_folders = folders;
        self
    }

    /// Whether this edit needs confirmation before it is applied.
    pub fn needs_preview(&self) -> bool {
        self.preview && !self.changes.is_empty()
    }

    /// The path and before/after text of each change in display order.
    pub fn preview(&self) -> Vec<PreviewFile> {
        let text = |image: &Option<FileImage>| image.as_ref().map(|image| image.text.clone());
        let moved = self.moved();
        (self.changes.iter())
            .filter(|change| {
                let destination = change.destination.as_deref();
                destination.is_none_or(|path| !moved.contains_key(path))
            })
            .map(|change| {
                let source = moved.get(&*change.path);
                PreviewFile {
                    path: change.path.clone(),
                    moved_from: source.map(|source| source.path.clone()),
                    label: change.label.clone().filter(|_| source.is_none()),
                    before: text(&source.unwrap_or(&change).before),
                    after: text(&change.after),
                }
            })
            .collect()
    }

    /// The files that move to a path where there is none before the edit, by that path.
    fn moved(&self) -> HashMap<&Path, &Change> {
        let vacant: HashSet<_> = (self.changes.iter())
            .filter(|change| change.before.is_none())
            .map(|change| &*change.path)
            .collect();
        (self.changes.iter())
            .filter_map(|change| Some((change.destination.as_deref()?, change)))
            .filter(|(path, _)| vacant.contains(path))
            .collect()
    }

    /// The number of files in the [preview](Self::preview).
    pub fn len(&self) -> usize {
        self.changes.len() - self.moved().len()
    }

    /// Whether the requested edit would leave every path unchanged.
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// Whether this edit writes, creates or removes files on disk.
    pub fn has_disk_changes(&self) -> bool {
        self.changes.iter().any(|change| change.found().is_some())
    }

    /// Whether carrying out the edit reads or changes files.
    fn needs_files(&self) -> bool {
        self.has_disk_changes() || self.searched_files().next().is_some()
    }

    /// Makes an edit that changes nothing but open documents, at once and in all of
    /// them. Returns how many it changed, which is none when it was made before.
    pub fn apply(&mut self, shell: &mut Shell) -> Result<usize, EditError> {
        self.change_documents(shell, true)
    }

    /// Takes back an edit of [`Self::apply`].
    pub fn undo(&mut self, shell: &mut Shell) -> Result<usize, EditError> {
        self.change_documents(shell, false)
    }

    fn change_documents(&mut self, shell: &mut Shell, forward: bool) -> Result<usize, EditError> {
        if self.applied == forward {
            return Ok(0);
        }
        self.check_usable()?;
        self.check_window(shell, forward)?;
        if self.needs_files() {
            return Err(self.refusal("it also changes files"));
        }
        let sequence = shell.next_resource_sequence();
        self.replace_texts(shell, forward, sequence);
        self.applied = forward;
        Ok(self.len())
    }

    /// Refuses all of the edit for a reason that is not about one of its files.
    fn refusal(&self, reason: impl std::fmt::Display) -> EditError {
        let first = self.changes.first();
        EditError::at(
            first.map_or(Path::new("the edit"), |change| &change.path),
            reason,
        )
    }

    fn check_usable(&self) -> Result<(), EditError> {
        self.broken.clone().map_or(Ok(()), Err)
    }

    /// Checks that the edit can be made, or taken back, in the window as it is now.
    fn check_window(&self, shell: &Shell, forward: bool) -> Result<(), EditError> {
        for change in &self.changes {
            let own = if forward {
                None
            } else if let Some(moved) = self.moved_here(change) {
                Some(moved)
            } else {
                change.created_document(shell)?
            };
            if let Some(open) = change.open()
                && let Some(file) = &open.file
            {
                let found = file.found.file.as_ref();
                check_closed(shell, &change.path, found, Some(open.document))?;
            }
            change.check_window(shell, forward, own)?;
        }
        Ok(())
    }

    /// Checks the open documents again, whose files have changed by now.
    fn check_documents(&self, shell: &Shell, forward: bool) -> Result<(), EditError> {
        for change in &self.changes {
            check_dependency_source(shell, &change.path)?;
            if change.open().is_some() {
                change.check_window(shell, forward, None)?;
            }
            if !forward && self.moved_here(change).is_none() {
                change.created_document(shell)?;
            }
        }
        Ok(())
    }

    /// Why files cannot be changed as far as the window knows, before they are reserved.
    fn refused(&self, shell: &Shell) -> Vec<EditError> {
        let checked = (self.changes.iter()).map(|change| change.check_window(shell, true, None));
        checked.filter_map(Result::err).collect()
    }

    /// Why the texts of open documents cannot be changed any more. Nobody else can
    /// open the closed files, which are reserved by now.
    fn refused_documents(&self, shell: &Shell) -> Vec<EditError> {
        let checked = self.changes.iter().map(|change| match change.source {
            Source::Open(_) => change.check_window(shell, true, None),
            Source::Disk(_) => check_dependency_source(shell, &change.path),
        });
        checked.filter_map(Result::err).collect()
    }

    /// Leaves the files of these errors as they are.
    fn leave_out(&mut self, refused: &[EditError]) {
        (self.changes).retain(|change| !refused.iter().any(|error| error.path == change.path));
    }

    /// Gives the open documents their new or their former texts and files. One that was
    /// edited since the edit keeps its text.
    fn replace_texts(&mut self, shell: &mut Shell, forward: bool, sequence: u64) {
        let files: HashMap<_, _> = (self.changes.iter())
            .filter_map(|change| Some((change.path.clone(), change.found()?.file.clone())))
            .collect();
        let moved_texts: Vec<_> = (self.changes.iter())
            .map(|change| self.moved_text(change).cloned())
            .collect();
        for (change, moved) in self.changes.iter_mut().zip(moved_texts) {
            let path = change.place(!forward).to_owned();
            let is_removed = forward && change.destination.is_none();
            let Source::Open(open) = &mut change.source else {
                continue;
            };
            if open.session.revision() == open.revision {
                let (before, after) = (change.before.as_ref(), change.after.as_ref());
                let text = open_text(before, after, forward, moved.as_ref());
                let blanks = change.blanks.clone();
                let blanks = if forward { blanks } else { Vec::new() };
                open.session
                    .replace_with_blanks(open.revision, Rope::from_str(text), blanks)
                    .expect("its revision was just compared");
                open.revision = open.session.revision();
            }
            if open.file.is_some()
                && let Some(file) = files.get(&path)
                && file.is_none() == is_removed
            {
                let is_unchanged = open.session.revision() == open.revision;
                open.session.workspace_resource(file.clone());
                shell.publish_document_resource(open.document, &path, !is_removed, sequence);
                open.saved = open.session.baseline();
                if is_unchanged {
                    open.revision = open.session.revision();
                }
            }
        }
    }

    /// Tells everything that is kept by path what the edit, or its undo, did to files.
    fn tell(&self, shell: &mut Shell, forward: bool) {
        shell.files_replaced(self.replaced(forward));
        let moves = self.moves(forward);
        if !moves.is_empty() {
            shell.files_moved(moves);
        }
        let changed = (self.changes.iter()).filter(|change| change.found().is_some());
        let changed: Vec<_> = changed.map(|change| change.path.clone()).collect();
        if !changed.is_empty() {
            (shell.requests).push_back(ShellRequest::WorkspaceFilesEdited(changed));
        }
    }

    /// Closes the documents of files that the edit had created, unless they have
    /// another text by now.
    fn close_created(&self, shell: &mut Shell) {
        for change in &self.changes {
            if self.moved_here(change).is_none()
                && let Ok(Some(document)) = change.created_document(shell)
                && let Some(index) = shell.document_index(document)
            {
                shell.remove_document(index);
            }
        }
    }

    /// Takes over what the files are now.
    fn take_found(&mut self, mut files: FoundFiles) {
        for change in &mut self.changes {
            if let Some(now) = files.remove(&change.path)
                && let Some(found) = change.found_mut()
            {
                *found = now;
            }
        }
    }

    fn moved_text(&self, change: &Change) -> Option<&FileImage> {
        change.open()?;
        let destination = change.destination.as_ref()?;
        self.changes
            .iter()
            .find(|target| &target.path == destination)?
            .after
            .as_ref()
    }

    /// The closed files whose texts this edit, or its undo, replaces or removes, and
    /// these texts. A text that another file gets, because its file moves, is not lost.
    fn replaced(&self, forward: bool) -> Vec<(PathBuf, Arc<str>)> {
        let files = || (self.changes.iter()).filter(|change| change.found().is_some());
        let new: HashSet<_> = files()
            .filter_map(|change| Some(change.on_disk(forward)?.text()))
            .collect();
        let closed = files().filter(|change| change.open().is_none());
        closed
            .filter_map(|change| Some((change, change.on_disk(!forward)?)))
            .filter(|(_, former)| !new.contains(former.text()))
            .map(|(change, former)| (change.path.clone(), Arc::clone(&former.text)))
            .collect()
    }

    /// What this edit, or its undo, moves from where to where. A folder stands for
    /// the files that move with it.
    fn moves(&self, forward: bool) -> Vec<(PathBuf, PathBuf)> {
        let is_along = |from: &Path, to: &Path| {
            (self.moved_folders.iter())
                .any(|(old, new)| moved_path(from, old, new).as_deref() == Some(to))
        };
        let files = (self.changes.iter())
            .filter_map(|change| Some((change.path.clone(), change.destination.clone()?)))
            .filter(|(from, to)| !is_along(from, to));
        let moves = self.moved_folders.iter().cloned().chain(files);
        if forward {
            moves.collect()
        } else {
            moves.map(|(from, to)| (to, from)).collect()
        }
    }

    /// The unsaved texts before and after the edit, or its undo, for a journal.
    fn drafts(&self, shell: &Shell, forward: bool, resource_sequence: u64) -> EditDrafts {
        let mut drafts = EditDrafts::default();
        let Some(session) = &shell.edit_recovery else {
            return drafts;
        };
        drafts.session.clone_from(session);
        for change in &self.changes {
            let Some(open) = change.open() else { continue };
            let document = shell
                .document(open.document)
                .expect("checked document is open");
            let live = |resource, opened_paths, unsaved, clean, resource_sequence| Live {
                document: document.id,
                resource_sequence,
                kind: document.kind.as_str().to_owned(),
                resource,
                opened_paths,
                unsaved,
                clean,
            };
            let paths = || {
                document
                    .opened_paths()
                    .filter_map(|path| path.to_str().map(str::to_owned))
                    .collect()
            };
            let prior = open.session.workspace_draft(open.session.text(), false);
            let clean = !open.session.removed_by_edit() && prior.text == prior.saved;
            let before = live(
                document.resource.clone(),
                paths(),
                prior,
                clean,
                document.resource_sequence,
            );
            drafts.before.push(before.stored());
            let exists = !forward || change.destination.is_some();
            let is_moved = open.file.is_some();
            let (resource, aliases) = if is_moved {
                let path = change.place(!forward);
                let is_same = exists && Some(path) == document.backing_file();
                let aliases = if is_same { paths() } else { Vec::new() };
                (
                    Shell::workspace_resource_key(document.id, path, exists),
                    aliases,
                )
            } else {
                (document.resource.clone(), paths())
            };
            let text = open_text(
                change.before.as_ref(),
                change.after.as_ref(),
                forward,
                self.moved_text(change),
            );
            let projected = open.session.workspace_draft(Rope::from_str(text), is_moved);
            let backed = if is_moved {
                exists
            } else {
                !open.session.removed_by_edit()
            };
            let clean = backed && projected.text == projected.saved;
            let sequence = if is_moved {
                resource_sequence
            } else {
                document.resource_sequence
            };
            let after = live(resource, aliases, projected, clean, sequence);
            drafts.after.push(after.stored());
        }
        drafts
    }

    fn disk_changes(&self, forward: bool) -> Vec<DiskChange> {
        let changes = self.changes.iter();
        changes
            .filter_map(|change| {
                Some(DiskChange {
                    path: change.path.clone(),
                    limit: change.limit,
                    from: change.found()?.clone(),
                    to: change.on_disk(forward).cloned(),
                })
            })
            .collect()
    }

    fn open_documents(&self) -> impl Iterator<Item = DocumentId> {
        let documents = self.changes.iter().filter_map(|change| change.open());
        documents.map(|open| open.document)
    }

    fn searched_files(&self) -> impl Iterator<Item = &SearchedFile> {
        (self.changes.iter()).filter_map(|change| change.open()?.searched.as_ref())
    }

    /// The open document that this edit moves to the path of `change`.
    fn moved_here(&self, change: &Change) -> Option<DocumentId> {
        self.changes.iter().find_map(|source| {
            let open = source.open()?;
            (source.destination.as_ref()? == &change.path).then_some(open.document)
        })
    }
}

fn session_at(shell: &Shell, path: &Path) -> Option<(DocumentId, DocumentSession)> {
    shell.documents().iter().find_map(|document| {
        let session = document.provider.session()?;
        (session.backing_path().as_deref() == Some(path)).then_some((document.id, session))
    })
}

fn check_dependency_source(shell: &Shell, path: &Path) -> Result<(), EditError> {
    if shell.is_read_only_source(path) {
        return Err(EditError::at(path, "dependency source is read-only"));
    }
    Ok(())
}

fn check_closed(
    shell: &Shell,
    path: &Path,
    file: Option<&Baseline>,
    own: Option<DocumentId>,
) -> Result<(), EditError> {
    let identity: Option<FileIdentity> = file.map(Baseline::file_identity);
    if shell.file_reserved(path, identity)
        || shell.documents().iter().any(|doc| {
            Some(doc.id) != own
                && (doc.backing_file() == Some(path)
                    || (identity.is_some() && doc.provider.file_identity() == identity)
                    || doc
                        .provider
                        .session()
                        .is_some_and(|session| session.backing_path().as_deref() == Some(path)))
        })
    {
        Err(EditError::at(
            path,
            "the file is open or reserved by a save",
        ))
    } else {
        Ok(())
    }
}
