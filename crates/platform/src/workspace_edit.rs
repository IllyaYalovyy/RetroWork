//! Checked text and file changes shared by editor tools.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

use ropey::Rope;

use crate::{
    CommandContext, DocumentId, Inbox, NativeValue, Shell, ViewEvent,
    document_file::{DocumentFile, FileError, FileIdentity, SearchFileVersion, moved_path},
    document_session::{Blank, DocumentSession},
    recovery::{self, Live},
    workspace_recovery::{Journal, Location, MAX_PATHS, Original, Pending, remove_empty},
};

/// The file and reason for a refused edit, including any failed restoration.
#[derive(Debug, thiserror::Error)]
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
}

struct Open {
    document: DocumentId,
    session: DocumentSession,
    revision: u64,
    saved: u64,
    resource: Option<OpenResource>,
    searched_disk: Option<Arc<OpenDiskCheck>>,
}

struct OpenDiskCheck {
    document: DocumentId,
    saved: DocumentFile,
    version: SearchFileVersion,
}

struct OpenResource {
    disk: Disk,
    original: FileImage,
}

/// Immutable text, with metadata for recreating a closed file when available.
#[derive(Clone, Debug)]
pub struct FileImage {
    text: Arc<str>,
    source: Option<Arc<File>>,
}

impl FileImage {
    /// The exact text, with line endings preserved.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Changes the text while retaining the metadata of the original file.
    pub fn with_text(&self, text: Arc<str>) -> Self {
        Self {
            text,
            source: self.source.clone(),
        }
    }

    /// The contents of a new file.
    pub fn new(text: Arc<str>) -> Self {
        Self { text, source: None }
    }
}

/// What was present when a target was captured.
enum Baseline {
    Open(Open),
    Disk(Disk),
}

#[derive(Clone)]
struct Disk {
    file: Option<(DocumentFile, Arc<File>)>,
    /// There is none as long as the folder is missing.
    parent: Option<FileIdentity>,
}

/// A closed file read during replacement search, with its original metadata.
#[derive(Clone, Debug)]
pub struct ScannedFile {
    file: DocumentFile,
    source: Arc<File>,
    parent: Option<FileIdentity>,
}

impl ScannedFile {
    /// Reads the UTF-8 text and captures the identities needed for publication.
    pub fn read(path: &Path, limit: u64) -> Result<Self, FileError> {
        let parent = DocumentFile::workspace_parent(path)?;
        let (file, source) = DocumentFile::replacement_snapshot(path, limit)?;
        Ok(Self {
            file,
            source,
            parent,
        })
    }

    /// Returns the text read by the search.
    pub fn text(&self) -> Arc<str> {
        self.file.text()
    }
}

/// An open session, closed file, or vacant path checked before planning an edit.
pub struct Target {
    path: PathBuf,
    limit: u64,
    baseline: Baseline,
    image: Option<FileImage>,
}

impl Target {
    /// Captures the session or disk state. The caller supplies the absolute
    /// path with a canonical parent. A closed file must be regular UTF-8. The
    /// folder of a vacant path can be missing. Creating the file makes it.
    pub fn capture(shell: &Shell, path: PathBuf, limit: u64) -> Result<Self, EditError> {
        check_dependency_source(shell, &path)?;
        let (baseline, image) = if let Some((document, session)) = session_at(shell, &path) {
            let revision = session.revision();
            let saved = session.baseline().load(Ordering::Acquire);
            (
                Baseline::Open(Open {
                    document,
                    session,
                    revision,
                    saved,
                    resource: None,
                    searched_disk: None,
                }),
                None,
            )
        } else {
            let parent = (has_folder(&path))
                .then(|| DocumentFile::workspace_parent(&path))
                .transpose()
                .map_err(|error| EditError::at(&path, error))?
                .flatten();
            match DocumentFile::workspace_snapshot(&path, limit) {
                Ok((file, source)) => {
                    let image = FileImage {
                        text: file.text(),
                        source: Some(source.clone()),
                    };
                    (
                        Baseline::Disk(Disk {
                            file: Some((file, source)),
                            parent,
                        }),
                        Some(image),
                    )
                }
                Err(FileError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                    check_missing(&path).map_err(|error| EditError::at(&path, error))?;
                    (Baseline::Disk(Disk { file: None, parent }), None)
                }
                Err(error) => return Err(EditError::at(&path, error)),
            }
        };
        if let Baseline::Disk(Disk { file, .. }) = &baseline {
            check_closed(shell, &path, file.as_ref().map(|(file, _)| file), None)?;
        }
        Ok(Self {
            path,
            limit,
            baseline,
            image,
        })
    }

    /// Checks ownership of a scanned closed file. The worker checks its disk state.
    pub fn scanned_file(
        shell: &Shell,
        scanned: &ScannedFile,
        limit: u64,
    ) -> Result<Self, EditError> {
        let path = scanned.file.path();
        check_dependency_source(shell, path)?;
        check_closed(shell, path, Some(&scanned.file), None)?;
        Ok(Self {
            path: path.to_owned(),
            limit,
            baseline: Baseline::Disk(Disk {
                file: Some((scanned.file.clone(), scanned.source.clone())),
                parent: scanned.parent,
            }),
            image: Some(FileImage {
                text: scanned.text(),
                source: Some(scanned.source.clone()),
            }),
        })
    }

    /// Captures the session that supplied the search text. Refuses a closed,
    /// edited, saving or read-only document. The worker checks the saved file.
    /// The expected values are the document ID, revision and save baseline.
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
        let (id, revision, saved) = expected;
        if document != id
            || session.revision() != revision
            || session.baseline().load(Ordering::Acquire) != saved
        {
            return Err(EditError::at(
                &path,
                "the document changed since the search",
            ));
        }
        let file = session
            .rename_baseline()
            .map_err(|error| EditError::at(&path, error))?;
        let open = Open {
            document,
            session,
            revision,
            saved,
            resource: None,
            searched_disk: Some(Arc::new(OpenDiskCheck {
                document,
                saved: file,
                version,
            })),
        };
        open.check_writable(&path)?;
        Ok(Self {
            path,
            limit,
            baseline: Baseline::Open(open),
            image: None,
        })
    }

    /// The session and revision captured for an open document.
    pub fn open(&self) -> Option<(DocumentId, &DocumentSession, u64)> {
        match &self.baseline {
            Baseline::Open(open) => Some((open.document, &open.session, open.revision)),
            Baseline::Disk(_) => None,
        }
    }

    /// The closed file and the disk identity used for conflict detection.
    pub fn closed(&self) -> Option<(&DocumentFile, &FileImage)> {
        match &self.baseline {
            Baseline::Disk(Disk {
                file: Some((file, _)),
                ..
            }) => Some((file, self.image.as_ref().expect("closed file has an image"))),
            _ => None,
        }
    }

    /// Plans removing this path on disk. For a move, the destination must be a
    /// separate creation in the same edit. An open session follows that path,
    /// keeping its live text separate from its saved contents.
    pub fn remove(
        mut self,
        destination: Option<PathBuf>,
        label: String,
    ) -> Result<Change, EditError> {
        if let Baseline::Open(open) = &mut self.baseline {
            let parent = DocumentFile::workspace_parent(&self.path)
                .map_err(|error| EditError::at(&self.path, error))?;
            let (file, source) = DocumentFile::workspace_snapshot(&self.path, self.limit)
                .map_err(|error| EditError::at(&self.path, error))?;
            if !open.session.matches_saved_file(&file) {
                return Err(EditError::at(&self.path, "the saved file changed"));
            }
            open.resource = Some(OpenResource {
                original: FileImage {
                    text: file.text(),
                    source: Some(source.clone()),
                },
                disk: Disk {
                    file: Some((file, source)),
                    parent,
                },
            });
        }
        let mut change = self.change(None, Vec::new(), Some(label))?;
        change.0.destination = destination;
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
        if after
            .as_ref()
            .is_some_and(|image| image.text.len() as u64 > self.limit)
        {
            return Err(EditError::at(&self.path, FileError::TooLarge(self.limit)));
        }
        if matches!(&self.baseline, Baseline::Open(open) if open.resource.is_none())
            && after.is_none()
        {
            return Err(EditError::at(
                &self.path,
                "use a resource removal to delete or move an open document",
            ));
        }
        let before = self
            .open()
            .map(|(_, session, _)| FileImage::new(Arc::from(session.text().to_string())))
            .or(self.image);
        Ok(Change(FileChange {
            path: self.path,
            limit: self.limit,
            baseline: self.baseline,
            before,
            after,
            blanks,
            label,
            destination: None,
            disk_after: None,
        }))
    }
}

/// A planned replacement of one path, including its expected baseline.
pub struct Change(FileChange<Baseline>);

impl Change {
    /// The saved file of an open resource removal, for callers with an independent baseline.
    pub fn removed_file(&self) -> Option<&DocumentFile> {
        let Baseline::Open(open) = &self.0.baseline else {
            return None;
        };
        open.resource
            .as_ref()?
            .disk
            .file
            .as_ref()
            .map(|(file, _)| file)
    }
}

struct FileChange<B> {
    path: PathBuf,
    limit: u64,
    baseline: B,
    before: Option<FileImage>,
    after: Option<FileImage>,
    blanks: Vec<Blank>,
    label: Option<String>,
    /// The path that the file has after the edit, if it moves.
    destination: Option<PathBuf>,
    disk_after: Option<FileImage>,
}

impl FileChange<Baseline> {
    /// Where the file is before the edit, or before its undo.
    fn place(&self, forward: bool) -> &Path {
        let moved = self.destination.as_deref().filter(|_| !forward);
        moved.unwrap_or(&self.path)
    }

    fn changed(&self) -> bool {
        self.before.as_ref().map(FileImage::text) != self.after.as_ref().map(FileImage::text)
    }

    fn check_shell(
        &self,
        shell: &Shell,
        forward: bool,
        own: Option<DocumentId>,
    ) -> Result<(), EditError> {
        check_dependency_source(shell, &self.path)?;
        match &self.baseline {
            Baseline::Open(open) => {
                let path = self.place(forward);
                open.check_writable(path)?;
                let detached = !forward && open.resource.is_some() && self.destination.is_none();
                // A save leaves the text as it is. It only matters to an edit of
                // the file itself, or one that was planned from the saved text.
                let reads_file = open.resource.is_some() || open.searched_disk.is_some();
                let unchanged = shell
                    .document(open.document)
                    .and_then(|document| document.provider.session())
                    .is_some_and(|session| {
                        !session.status().saving
                            && session.path() == path
                            && session.removed_by_edit() == detached
                            && session == open.session
                            && session.revision() == open.revision
                            && (!reads_file
                                || session.baseline().load(Ordering::Acquire) == open.saved)
                    });
                if unchanged {
                    Ok(())
                } else {
                    Err(EditError::at(path, "the document changed"))
                }
            }
            Baseline::Disk(disk) => check_closed(
                shell,
                &self.path,
                disk.file.as_ref().map(|(file, _)| file),
                own,
            ),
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

    fn disk(&self) -> Option<&Disk> {
        match &self.baseline {
            Baseline::Disk(disk) => Some(disk),
            Baseline::Open(open) => open.resource.as_ref().map(|resource| &resource.disk),
        }
    }

    fn take_disk(&mut self, disk: Disk) {
        match &mut self.baseline {
            Baseline::Disk(current) => *current = disk,
            Baseline::Open(open) => {
                open.resource
                    .as_mut()
                    .expect("disk change has a resource")
                    .disk = disk
            }
        }
    }

    fn disk_change(&self) -> Option<FileChange<Disk>> {
        let disk = self.disk()?;
        let before = match &self.baseline {
            Baseline::Open(open) => Some(open.resource.as_ref()?.original.clone()),
            Baseline::Disk(_) => self.before.clone(),
        };
        Some(FileChange {
            path: self.path.clone(),
            limit: self.limit,
            baseline: disk.clone(),
            before,
            after: self.disk_after.clone().or_else(|| self.after.clone()),
            blanks: Vec::new(),
            label: None,
            destination: None,
            disk_after: None,
        })
    }

    fn replace_open(
        &mut self,
        forward: bool,
        moved_text: Option<&FileImage>,
        published: &PublishedFiles,
        shell: &mut Shell,
    ) {
        let path = self.place(!forward).to_owned();
        if let Baseline::Open(open) = &mut self.baseline {
            let text = open_text(
                self.before.as_ref(),
                self.after.as_ref(),
                forward,
                moved_text,
            );
            let blanks = if forward {
                self.blanks.clone()
            } else {
                Vec::new()
            };
            open.session
                .replace_with_blanks(open.revision, Rope::from_str(text), blanks)
                .expect("the checked session cannot change within this turn");
            if open.resource.is_some() {
                let file = published
                    .files
                    .iter()
                    .find(|(target, _)| *target == path)
                    .expect("open resource has a disk change")
                    .1
                    .clone();
                open.session.workspace_resource(file);
                shell.publish_document_resource(
                    open.document,
                    &path,
                    !(forward && self.destination.is_none()),
                    published.resource_sequence,
                );
                open.saved = open.session.baseline().load(Ordering::Acquire);
            }
            open.revision = open.session.revision();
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
    fn check_writable(&self, path: &Path) -> Result<(), EditError> {
        if self.session.is_read_only() {
            return Err(EditError::at(path, "the document is read-only"));
        }
        if self.session.edits_protected() {
            return Err(EditError::at(path, "a file update is in progress"));
        }
        if self.searched_disk.is_some() {
            self.session
                .rename_baseline()
                .map_err(|error| EditError::at(path, error))?;
        }
        Ok(())
    }
}

impl FileChange<Disk> {
    fn check_disk(&self) -> Result<(), EditError> {
        if self.baseline.file.is_some() || has_folder(&self.path) {
            check_parent(&self.path, self.baseline.parent)?;
        }
        match &self.baseline.file {
            Some((file, _)) => file.check_workspace_baseline(),
            None => check_missing(&self.path),
        }
        .map_err(|error| EditError::at(&self.path, error))
    }

    fn original(&self, remaining: &mut usize) -> Result<Original, EditError> {
        let text = self.baseline.file.as_ref().map(|(file, _)| file.text());
        let cost = self.path.as_os_str().len() + text.as_ref().map_or(0, |text| text.len()) + 256;
        *remaining = remaining.checked_sub(cost).ok_or_else(|| {
            EditError::at(
                &self.path,
                "workspace edit exceeds the crash recovery limit",
            )
        })?;
        #[cfg(unix)]
        let mode = self
            .baseline
            .file
            .as_ref()
            .map(|(_, file)| {
                use std::os::unix::fs::PermissionsExt as _;
                file.metadata()
                    .map(|metadata| metadata.permissions().mode())
            })
            .transpose()
            .map_err(|error| EditError::at(&self.path, error))?;
        #[cfg(not(unix))]
        let mode = None;
        Ok(Original {
            path: self.path.clone(),
            parent: self.baseline.parent,
            text: text.map(|text| text.to_string()),
            mode,
        })
    }

    fn write(
        &mut self,
        forward: bool,
        mut journal: Option<&mut Journal>,
    ) -> Result<Option<tempfile::NamedTempFile>, EditError> {
        let Disk {
            file: current,
            parent,
        } = &mut self.baseline;
        check_parent(&self.path, *parent)?;
        let stage = journal
            .as_mut()
            .map(|journal| journal.stage_directory(&self.path, *parent))
            .transpose()
            .map_err(|error| EditError::at(&self.path, error))?;
        let original = current
            .as_ref()
            .map(|(file, _)| match &stage {
                Some(directory) => file.workspace_backup_in(directory),
                None => file.workspace_backup(),
            })
            .transpose()
            .map_err(|error| EditError::at(&self.path, error))?;
        let to = if forward { &self.after } else { &self.before };
        if let Some((journal, stage)) = journal.zip(stage) {
            let temporary = to
                .as_ref()
                .map(|image| {
                    if image.text.len() > recovery::MAX_RECOVERY_BYTES {
                        return Err(FileError::TooLarge(recovery::MAX_RECOVERY_BYTES as u64));
                    }
                    let source = current
                        .as_ref()
                        .map(|(_, file)| file.as_ref())
                        .or(image.source.as_deref());
                    DocumentFile::workspace_stage_in(&stage, image.text(), source)
                })
                .transpose()
                .map_err(|error| EditError::at(&self.path, error))?;
            let slot = if to.is_none() && current.is_some() {
                Some(
                    tempfile::NamedTempFile::new_in(&stage)
                        .map_err(|error| EditError::at(&self.path, error))?,
                )
            } else {
                None
            };
            journal
                .intent(
                    original.as_ref(),
                    temporary
                        .as_ref()
                        .zip(to.as_ref())
                        .map(|(file, image)| (file, image.text())),
                    slot.as_ref()
                        .zip(current.as_ref())
                        .map(|(path, (document, file))| (path, file.as_ref(), document.text())),
                )
                .map_err(|error| EditError::at(&self.path, error))?;
            if let Some((temporary, image)) = temporary.zip(to.as_ref()) {
                let (file, held) = DocumentFile::workspace_publish(
                    &self.path,
                    image.text.clone(),
                    self.limit,
                    current.as_ref().map(|(file, _)| file),
                    temporary,
                )
                .map_err(|error| EditError::at(&self.path, error))?;
                *current = Some((file, held));
            } else if let Some((slot, (file, _))) = slot.zip(current.as_ref()) {
                let slot = slot
                    .into_temp_path()
                    .keep()
                    .map_err(|error| EditError::at(&self.path, error))?;
                file.workspace_move_out(&slot)
                    .map_err(|error| EditError::at(&self.path, error))?;
                *current = None;
            }
            return Ok(original);
        }
        match (current.as_mut(), to) {
            (Some((file, held)), Some(image)) => file
                .workspace_save(image.text.clone())
                .map(|published| *held = published),
            (None, Some(image)) => DocumentFile::workspace_create(
                &self.path,
                image.text.clone(),
                self.limit,
                image.source.as_deref(),
            )
            .map(|created| *current = Some(created)),
            (Some((file, _)), None) => file.workspace_remove().map(|()| *current = None),
            (None, None) => Ok(()),
        }
        .map_err(|error| EditError::at(&self.path, error))?;
        Ok(original)
    }

    fn sync_parent(&self) -> Result<(), EditError> {
        crate::state::sync_directory(self.path.parent().expect("workspace path has a parent"))
            .map_err(|error| EditError::at(&self.path, error))
    }

    fn restore(
        &mut self,
        forward: bool,
        backup: Option<tempfile::NamedTempFile>,
    ) -> Result<(), EditError> {
        let Disk {
            file: current,
            parent,
        } = &mut self.baseline;
        check_parent(&self.path, *parent)?;
        let result = if let Some(backup) = backup {
            let image = if forward { &self.before } else { &self.after };
            let text = image
                .as_ref()
                .expect("backed up file has original text")
                .text
                .clone();
            DocumentFile::workspace_publish(
                &self.path,
                text,
                self.limit,
                current.as_ref().map(|(file, _)| file),
                backup,
            )
            .map(|restored| *current = Some(restored))
        } else {
            let (file, _) = current.as_ref().expect("a new file was published");
            file.workspace_remove().map(|()| *current = None)
        };
        result.map_err(|error| EditError::at(&self.path, error))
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

/// A checked, reversible edit. Disk writes complete before open buffers are
/// changed. On a write failure, completed writes are restored in reverse order.
pub struct WorkspaceEdit {
    changes: Vec<FileChange<Baseline>>,
    /// The folders that go away when this edit or its undo empties them.
    folders: BTreeSet<PathBuf>,
    /// The folders that move with everything in them, by their old and new paths.
    moved_folders: Vec<(PathBuf, PathBuf)>,
    preview: bool,
    applied: bool,
    restoration_failure: Option<(PathBuf, String)>,
}

impl WorkspaceEdit {
    /// Builds a transaction with at most one change per path.
    pub fn new(changes: Vec<Change>) -> Result<Self, EditError> {
        let mut changes: Vec<_> = changes.into_iter().map(|change| change.0).collect();
        let mut paths = HashSet::new();
        for change in &changes {
            if !paths.insert(&change.path) {
                return Err(EditError::at(&change.path, "the edit names the file twice"));
            }
        }
        let moves: Vec<_> = changes
            .iter()
            .filter_map(|change| {
                let Baseline::Open(open) = &change.baseline else {
                    return None;
                };
                let resource = open.resource.as_ref()?;
                Some((change.destination.clone()?, resource.original.clone()))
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
        let preview = changes.len() > 1 || changes.iter().any(|change| change.disk().is_some());
        changes.retain(FileChange::changed);
        Ok(Self {
            changes,
            folders: BTreeSet::new(),
            moved_folders: Vec::new(),
            preview,
            applied: false,
            restoration_failure: None,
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
    fn moved(&self) -> HashMap<&Path, &FileChange<Baseline>> {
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

    /// Checks and applies the entire edit. An already applied edit is unchanged.
    pub fn apply(&mut self, shell: &mut Shell) -> Result<usize, EditError> {
        self.transition(shell, true)
    }

    /// Checks and restores the entire edit. An unapplied edit is unchanged.
    pub fn undo(&mut self, shell: &mut Shell) -> Result<usize, EditError> {
        self.transition(shell, false)
    }

    fn transition(&mut self, shell: &mut Shell, forward: bool) -> Result<usize, EditError> {
        self.transition_with(shell, forward, |_| Ok(()))
    }

    fn transition_with(
        &mut self,
        shell: &mut Shell,
        forward: bool,
        before_write: impl FnMut(&Path) -> Result<(), EditError>,
    ) -> Result<usize, EditError> {
        self.check_execution()?;
        if self.applied == forward {
            return Ok(0);
        }
        self.check_shell(shell, forward)?;
        self.check_recovery_capacity(shell)?;
        let resource_sequence = shell.next_resource_sequence();
        let job = DiskJob {
            changes: self.disk_changes(),
            folders: self.folders.clone(),
            open_checks: self.open_disk_checks(),
            forward,
            lease: Arc::new(()),
            resource_sequence,
            recovery: self.recovery(shell, forward, resource_sequence),
            before_write: None,
            before_check: None,
        };
        let completed = job.run(before_write, None, |published| {
            self.commit_buffers(shell, forward, &published)
        });
        self.finish(completed, shell)
    }

    /// Whether this edit writes, creates or removes files on disk.
    pub fn has_disk_changes(&self) -> bool {
        self.changes.iter().any(|change| change.disk().is_some())
    }

    /// Checks session ownership and reserves disk files for one worker.
    pub fn prepare(&self, shell: &mut Shell, forward: bool) -> Result<DiskJob, EditError> {
        self.check_execution()?;
        self.check_shell(shell, forward)?;
        self.check_recovery_capacity(shell)?;
        let changes = self.disk_changes();
        let path = changes
            .first()
            .map_or(Path::new("workspace edit"), |change| change.path.as_path());
        if self.applied == forward {
            return Err(EditError::at(
                path,
                "the edit is already in the requested state",
            ));
        }
        let targets = changes
            .iter()
            .map(|change| {
                (
                    change.path.clone(),
                    change
                        .baseline
                        .file
                        .as_ref()
                        .and_then(|(file, _)| file.file_identity()),
                )
            })
            .collect();
        let lease = shell
            .reserve_edit(targets)
            .ok_or_else(|| EditError::at(path, "another workspace edit is running"))?;
        let resource_sequence = shell.next_resource_sequence();
        Ok(DiskJob {
            changes,
            folders: self.folders.clone(),
            open_checks: self.open_disk_checks(),
            forward,
            lease,
            resource_sequence,
            recovery: self.recovery(shell, forward, resource_sequence),
            before_write: shell.edit_write_hook.clone(),
            before_check: shell.edit_check_hook.clone(),
        })
    }

    /// Removes targets rejected by replacement preflight and rechecks session
    /// ownership before the worker can write any remaining file.
    pub fn accept_replacement_preflight(
        &mut self,
        shell: &Shell,
        forward: bool,
        mut skipped: Vec<EditError>,
    ) -> Result<Vec<EditError>, EditError> {
        for change in &self.changes {
            if skipped.iter().any(|error| error.path == change.path) {
                continue;
            }
            let checked = match change.baseline {
                Baseline::Open(_) => change.check_shell(shell, forward, None),
                // Closed targets are already reserved by this worker.
                Baseline::Disk(_) => check_dependency_source(shell, &change.path),
            };
            if let Err(error) = checked {
                if !forward {
                    return Err(error);
                }
                skipped.push(error);
            }
        }
        self.changes
            .retain(|change| !skipped.iter().any(|error| error.path == change.path));
        Ok(skipped)
    }

    /// Rechecks every open session, then commits all buffer and resource changes in one UI turn.
    /// Undoing the creation of a file closes its tab in that turn too.
    pub fn commit_buffers(
        &mut self,
        shell: &mut Shell,
        forward: bool,
        published: &PublishedFiles,
    ) -> Result<(), EditError> {
        let mut closing = Vec::new();
        for change in &self.changes {
            check_dependency_source(shell, &change.path)?;
            if matches!(change.baseline, Baseline::Open(_)) {
                change.check_shell(shell, forward, None)?;
            }
            if !forward && self.moved_here(change).is_none() {
                closing.extend(change.created_document(shell)?);
            }
        }
        let moved_text: Vec<_> = self
            .changes
            .iter()
            .map(|change| self.moved_text(change).cloned())
            .collect();
        let commit = published
            .commit
            .as_ref()
            .map_or(Ok(()), |commit| commit.save());
        if commit.is_ok() || published.commit.as_ref().is_some_and(Commit::published) {
            for (change, image) in self.changes.iter_mut().zip(moved_text) {
                change.replace_open(forward, image.as_ref(), published, shell);
            }
            for document in closing {
                let index = shell.document_index(document);
                shell.remove_document(index.expect("the checked document is open"));
            }
            shell.files_replaced(self.replaced(forward));
            let moves = self.moves(forward);
            if !moves.is_empty() {
                shell.files_moved(moves);
            }
            if !published.files.is_empty() {
                shell
                    .requests
                    .push_back(crate::shell::ShellRequest::WorkspaceFilesEdited(
                        published
                            .files
                            .iter()
                            .map(|(path, _)| path.clone())
                            .collect(),
                    ));
            }
        }
        commit
    }

    fn moved_text(&self, change: &FileChange<Baseline>) -> Option<&FileImage> {
        if !matches!(change.baseline, Baseline::Open(_)) {
            return None;
        }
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
        let text = |change: &FileChange<Baseline>, is_new: bool| {
            let image = if is_new == forward {
                &change.after
            } else {
                &change.before
            };
            image.as_ref().map(|image| Arc::clone(&image.text))
        };
        let new: HashSet<_> = (self.changes.iter())
            .filter_map(|change| text(change, true))
            .collect();
        let closed =
            (self.changes.iter()).filter(|change| matches!(change.baseline, Baseline::Disk(_)));
        let lost = closed.filter_map(|change| {
            let text = text(change, false).filter(|text| !new.contains(text))?;
            Some((change.place(forward).to_owned(), text))
        });
        lost.collect()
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

    /// Takes back the worker's baselines and releases the reservation.
    pub fn finish(
        &mut self,
        result: DiskCompletion,
        shell: &mut Shell,
    ) -> Result<usize, EditError> {
        if let Some(journal) = result.journal {
            if result.unresolved {
                shell.unresolved_edits.push(journal);
            } else {
                shell
                    .recovered_edits
                    .push(Pending::new(journal, result.drafts));
            }
        }
        let targets = self
            .changes
            .iter_mut()
            .filter(|change| change.disk().is_some());
        for (target, written) in targets.zip(result.changes) {
            target.take_disk(written.baseline);
        }
        self.folders = result.folders;
        self.restoration_failure = result.restoration_failure;
        result.result?;
        self.applied = result.forward;
        Ok(self.len())
    }

    fn check_recovery_capacity(&self, shell: &Shell) -> Result<(), EditError> {
        if !self.has_disk_changes() {
            return Ok(());
        }
        let label = Path::new("workspace edit");
        if let Some(error) = &shell.edit_recovery_error {
            return Err(EditError::at(
                label,
                format!("crash recovery is unavailable: {error}"),
            ));
        }
        if shell
            .recovered_edits
            .iter()
            .filter(|edit| !edit.done())
            .count()
            + shell.unresolved_edits.len()
            >= 8
        {
            return Err(EditError::at(label, "too many outstanding recovery writes"));
        }
        Ok(())
    }

    fn recovery(&self, shell: &Shell, forward: bool, resource_sequence: u64) -> Option<EditDrafts> {
        let location = shell.edit_recovery.clone()?;
        let mut before = Vec::new();
        let mut after = Vec::new();
        for change in &self.changes {
            let Baseline::Open(open) = &change.baseline else {
                continue;
            };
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
            before.push(live(
                document.resource.clone(),
                paths(),
                prior,
                clean,
                document.resource_sequence,
            ));
            let exists = !forward || change.destination.is_some();
            let target = open.resource.is_some().then(|| {
                let path = change.place(!forward);
                (
                    Shell::workspace_resource_key(document.id, path, exists),
                    exists.then_some(path),
                )
            });
            let (resource, aliases) = target.map_or_else(
                || (document.resource.clone(), paths()),
                |(key, path)| {
                    let aliases = if path == document.backing_file() {
                        paths()
                    } else {
                        Vec::new()
                    };
                    (key, aliases)
                },
            );
            let text = open_text(
                change.before.as_ref(),
                change.after.as_ref(),
                forward,
                self.moved_text(change),
            );
            let projected = open
                .session
                .workspace_draft(Rope::from_str(text), open.resource.is_some());
            let backed = match &open.resource {
                Some(_) => exists,
                None => !open.session.removed_by_edit(),
            };
            let clean = backed && projected.text == projected.saved;
            let sequence = if open.resource.is_some() {
                resource_sequence
            } else {
                document.resource_sequence
            };
            after.push(live(resource, aliases, projected, clean, sequence));
        }
        Some(EditDrafts {
            location,
            before,
            after,
        })
    }

    fn disk_changes(&self) -> Vec<FileChange<Disk>> {
        self.changes
            .iter()
            .filter_map(FileChange::disk_change)
            .collect()
    }

    fn open_disk_checks(&self) -> Vec<Arc<OpenDiskCheck>> {
        self.changes
            .iter()
            .filter_map(|change| match &change.baseline {
                Baseline::Open(open) => open.searched_disk.clone(),
                Baseline::Disk(_) => None,
            })
            .collect()
    }

    fn check_shell(&self, shell: &Shell, forward: bool) -> Result<(), EditError> {
        for change in &self.changes {
            let own = if forward {
                None
            } else if let Some(moved) = self.moved_here(change) {
                Some(moved)
            } else {
                change.created_document(shell)?
            };
            if let Baseline::Open(open) = &change.baseline
                && let Some(resource) = &open.resource
            {
                check_closed(
                    shell,
                    &change.path,
                    resource.disk.file.as_ref().map(|(file, _)| file),
                    Some(open.document),
                )?;
            }
            change.check_shell(shell, forward, own)?;
        }
        Ok(())
    }

    /// The open document that this edit moves to the path of `change`.
    fn moved_here(&self, change: &FileChange<Baseline>) -> Option<DocumentId> {
        self.changes.iter().find_map(|source| {
            let Baseline::Open(open) = &source.baseline else {
                return None;
            };
            (source.destination.as_ref()? == &change.path).then_some(open.document)
        })
    }

    fn check_execution(&self) -> Result<(), EditError> {
        match &self.restoration_failure {
            Some((path, reason)) => Err(EditError::at(path, reason)),
            None => Ok(()),
        }
    }
}

pub(crate) type WriteHook = Arc<dyn Fn(&Path) -> std::io::Result<()> + Send + Sync>;

impl Shell {
    /// Installs a test gate before the worker validates workspace files.
    pub fn before_workspace_check(
        &mut self,
        hook: impl Fn(&Path) -> std::io::Result<()> + Send + Sync + 'static,
    ) {
        self.edit_check_hook = Some(Arc::new(hook));
    }

    /// Installs a deterministic gate before each workspace disk write in tests.
    pub fn before_workspace_write(
        &mut self,
        hook: impl Fn(&Path) -> std::io::Result<()> + Send + Sync + 'static,
    ) {
        self.edit_write_hook = Some(Arc::new(hook));
    }
}

/// The disk half of a transaction, which owns the reservation until delivery.
pub struct DiskJob {
    changes: Vec<FileChange<Disk>>,
    /// Those to remove once they are empty.
    folders: BTreeSet<PathBuf>,
    open_checks: Vec<Arc<OpenDiskCheck>>,
    forward: bool,
    lease: Arc<()>,
    resource_sequence: u64,
    recovery: Option<EditDrafts>,
    before_write: Option<WriteHook>,
    before_check: Option<WriteHook>,
}

type Preflight = Box<dyn FnOnce(Vec<EditError>) -> Result<Vec<EditError>, EditError>>;
type PreflightDelivery = Box<
    dyn FnOnce(Vec<EditError>, &mut CommandContext<'_>) -> Option<Result<Vec<EditError>, EditError>>
        + Send,
>;

/// The final published files handed to the UI after the worker checks them.
pub struct PublishedFiles {
    files: Vec<(PathBuf, Option<DocumentFile>)>,
    resource_sequence: u64,
    commit: Option<Commit>,
}

struct EditDrafts {
    location: Location,
    before: Vec<Live>,
    after: Vec<Live>,
}

// Only the marker is written in the UI turn. The worker already flushed the
// projected buffers, and no editor event can run between the check and replace.
struct Commit {
    path: PathBuf,
    published: Arc<AtomicBool>,
}

impl Commit {
    fn save(&self) -> Result<(), EditError> {
        crate::StateStore::new(&self.path)
            .save_observed(&true, || self.published.store(true, Ordering::Release))
            .map_err(|error| EditError::at(&self.path, error))?;
        Ok(())
    }

    fn published(&self) -> bool {
        self.published.load(Ordering::Acquire)
    }
}

/// Result of a disk job, including the baselines after commit or rollback.
pub struct DiskCompletion {
    changes: Vec<FileChange<Disk>>,
    folders: BTreeSet<PathBuf>,
    forward: bool,
    _lease: Arc<()>,
    result: Result<(), EditError>,
    restoration_failure: Option<(PathBuf, String)>,
    drafts: Vec<DocumentId>,
    unresolved: bool,
    journal: Option<Journal>,
}

impl DiskJob {
    /// Runs disk I/O on a worker. The UI callback commits buffers or returns a
    /// conflict. If the inbox closes before that decision, the worker rolls back.
    pub fn spawn(
        self,
        inbox: Inbox,
        ready: impl FnOnce(&mut CommandContext<'_>, &PublishedFiles) -> Option<Result<(), EditError>>
        + Send
        + 'static,
        finished: impl FnOnce(DiskCompletion, &mut CommandContext<'_>) + Send + 'static,
    ) -> std::io::Result<thread::JoinHandle<()>> {
        self.spawn_inner(inbox, None, ready, finished)
    }

    /// Validates all replacement baselines on the worker, reporting refused
    /// files to the UI before publication. Undo aborts on any refusal.
    pub fn spawn_replacement(
        self,
        inbox: Inbox,
        preflight: impl FnOnce(
            Vec<EditError>,
            &mut CommandContext<'_>,
        ) -> Option<Result<Vec<EditError>, EditError>>
        + Send
        + 'static,
        ready: impl FnOnce(&mut CommandContext<'_>, &PublishedFiles) -> Option<Result<(), EditError>>
        + Send
        + 'static,
        finished: impl FnOnce(DiskCompletion, &mut CommandContext<'_>) + Send + 'static,
    ) -> std::io::Result<thread::JoinHandle<()>> {
        self.spawn_inner(inbox, Some(Box::new(preflight)), ready, finished)
    }

    fn spawn_inner(
        self,
        inbox: Inbox,
        preflight: Option<PreflightDelivery>,
        ready: impl FnOnce(&mut CommandContext<'_>, &PublishedFiles) -> Option<Result<(), EditError>>
        + Send
        + 'static,
        finished: impl FnOnce(DiskCompletion, &mut CommandContext<'_>) + Send + 'static,
    ) -> std::io::Result<thread::JoinHandle<()>> {
        thread::Builder::new()
            .name("workspace-edit".into())
            .spawn(move || {
                let before_write = self.before_write.clone();
                let preflight: Option<Preflight> = preflight.map(|preflight| {
                    let inbox = inbox.clone();
                    Box::new(move |skipped| ask_workbench(&inbox, move |cx| preflight(skipped, cx)))
                        as Preflight
                });
                let completed = self.run(
                    |_path| {
                        if let Some(hook) = &before_write {
                            hook(_path).map_err(|error| EditError::at(_path, error))?;
                        }
                        Ok(())
                    },
                    preflight,
                    |published| ask_workbench(&inbox, move |cx| ready(cx, &published)),
                );
                let _ = inbox.post_blocking(Box::new(move |cx| finished(completed, cx)));
            })
    }

    fn check_baselines(&mut self, preflight: Option<Preflight>) -> Result<(), EditError> {
        if let Some(hook) = &self.before_check
            && let Some(path) = self
                .changes
                .first()
                .map(|change| change.path.as_path())
                .or_else(|| self.open_checks.first().map(|check| check.saved.path()))
        {
            hook(path).map_err(|error| EditError::at(path, error))?;
        }
        let mut skipped = Vec::new();
        let mut check = |result| match result {
            Err(error) if self.forward && preflight.is_some() => {
                skipped.push(error);
                Ok(())
            }
            result => result,
        };
        for change in &self.changes {
            check(change.check_disk().and_then(|()| {
                if preflight.is_some()
                    && let Some((file, _)) = &change.baseline.file
                {
                    file.check_replacement_parent()
                        .map_err(|error| EditError::at(&change.path, error))?;
                }
                Ok(())
            }))?;
        }
        for open in &self.open_checks {
            let path = open.saved.path();
            check(
                open.version
                    .check(path)
                    .and_then(|()| open.saved.check_workspace_baseline())
                    .and_then(|()| open.version.check(path))
                    .map_err(|error| EditError::at(path, error)),
            )?;
        }
        if let Some(preflight) = preflight {
            let skipped = preflight(skipped)?;
            let refused = |path: &Path| skipped.iter().any(|error| error.path == path);
            let skipped_documents: HashSet<_> = self
                .open_checks
                .iter()
                .filter(|open| refused(open.saved.path()))
                .map(|open| open.document)
                .collect();
            if let Some(drafts) = &mut self.recovery {
                drafts
                    .before
                    .retain(|draft| !skipped_documents.contains(&draft.document));
                drafts
                    .after
                    .retain(|draft| !skipped_documents.contains(&draft.document));
            }
            self.open_checks.retain(|open| !refused(open.saved.path()));
            self.changes.retain(|change| !refused(&change.path));
        }
        Ok(())
    }

    /// Makes the missing folders of the files that are about to be created.
    fn make_folders(&mut self) -> Result<(), EditError> {
        let mut made = BTreeSet::new();
        for change in &mut self.changes {
            let to = if self.forward {
                &change.after
            } else {
                &change.before
            };
            if to.is_none() || change.baseline.file.is_some() {
                continue;
            }
            let folder = change.path.parent().expect("a resolved file has a parent");
            let missing = folder.ancestors().take_while(|folder| !folder.exists());
            let missing: Vec<_> = missing.map(Path::to_owned).collect();
            self.folders.extend(missing.iter().cloned());
            let failed = |error: std::io::Error| EditError::at(folder, error);
            fs::create_dir_all(folder).map_err(failed)?;
            for folder in &missing {
                let above = folder.parent().expect("a missing folder has a parent");
                crate::state::sync_directory(above).map_err(failed)?;
            }
            made.extend(missing);
            if made.contains(folder) {
                change.baseline.parent = DocumentFile::workspace_parent(&change.path)
                    .map_err(|error| EditError::at(&change.path, error))?;
            }
        }
        Ok(())
    }

    fn run(
        mut self,
        mut before_write: impl FnMut(&Path) -> Result<(), EditError>,
        preflight: Option<Preflight>,
        ready: impl FnOnce(PublishedFiles) -> Result<(), EditError>,
    ) -> DiskCompletion {
        let mut backups = Vec::with_capacity(self.changes.len());
        let mut journal = None;
        let mut draft_ids = Vec::new();
        let committed = Arc::new(AtomicBool::new(false));
        let result = (|| {
            self.check_baselines(preflight)?;
            self.make_folders()?;
            if let Some(EditDrafts {
                location,
                before,
                after,
            }) = self.recovery.take()
                && let Some(first) = self.changes.first()
            {
                let draft_bytes = before
                    .iter()
                    .chain(&after)
                    .map(|draft| {
                        recovery::live_cost(
                            &draft.kind,
                            &draft.resource,
                            if draft.clean {
                                0
                            } else {
                                draft.unsaved.text.len()
                            },
                        ) + recovery::aliases_cost(&draft.opened_paths)
                    })
                    .fold(0usize, usize::saturating_add);
                let mut remaining = recovery::MAX_RECOVERY_BYTES
                    .checked_sub(draft_bytes)
                    .filter(|_| self.changes.len() <= MAX_PATHS)
                    .ok_or_else(|| {
                        EditError::at(
                            &first.path,
                            "workspace edit exceeds the crash recovery limit",
                        )
                    })?;
                let originals = self
                    .changes
                    .iter()
                    .map(|change| change.original(&mut remaining))
                    .collect::<Result<_, _>>()?;
                draft_ids.extend(after.iter().map(|draft| draft.document));
                let created = Journal::create(
                    &location,
                    originals,
                    before.iter().map(Live::stored).collect(),
                    after.iter().map(Live::stored).collect(),
                )
                .map_err(|error| EditError::at(&first.path, error))?;
                (journal.insert(created))
                    .empties(&self.folders)
                    .map_err(|error| EditError::at(&first.path, error))?;
            }
            for (index, change) in self.changes.iter_mut().enumerate() {
                before_write(&change.path)?;
                backups.push(change.write(self.forward, journal.as_mut())?);
                if let Some(journal) = &journal {
                    change.sync_parent()?;
                    journal
                        .sync_stage(index)
                        .map_err(|error| EditError::at(&change.path, error))?;
                }
            }
            for change in &self.changes {
                change.check_disk()?;
            }
            for open in &self.open_checks {
                let path = open.saved.path();
                open.version
                    .check(path)
                    .map_err(|error| EditError::at(path, error))?;
            }
            let published = self
                .changes
                .iter()
                .map(|change| {
                    (
                        change.path.clone(),
                        change.baseline.file.as_ref().map(|(file, _)| file.clone()),
                    )
                })
                .collect();
            ready(PublishedFiles {
                files: published,
                resource_sequence: self.resource_sequence,
                commit: journal.as_ref().map(|journal| Commit {
                    path: journal.commit_path(),
                    published: Arc::clone(&committed),
                }),
            })?;
            if journal.is_some() && !committed.load(Ordering::Acquire) {
                return Err(EditError::at(
                    Path::new("workspace edit"),
                    "the commit was not recorded",
                ));
            }
            Ok(())
        })();
        let mut restoration_failure = None;
        let result = result.map_err(|mut error| {
            if committed.load(Ordering::Acquire) {
                restoration_failure = Some((error.path.clone(), error.reason.clone()));
                return error;
            }
            let written = backups.len();
            for (index, (done, original)) in self.changes[..written]
                .iter_mut()
                .zip(backups.drain(..))
                .enumerate()
                .rev()
            {
                let restored = done.restore(self.forward, original).and_then(|()| {
                    if let Some(journal) = journal.as_mut() {
                        done.sync_parent()?;
                        journal
                            .sync_stage(index)
                            .map_err(|error| EditError::at(&done.path, error))?;
                        journal
                            .restored(index)
                            .map_err(|error| EditError::at(&done.path, error))?;
                    }
                    Ok(())
                });
                if let Err(restore) = restored {
                    error
                        .reason
                        .push_str(&format!("\nCould not restore {restore}"));
                    restoration_failure = Some((restore.path, restore.reason));
                }
            }
            error
        });
        let unresolved = restoration_failure.is_some() && !committed.load(Ordering::Acquire);
        if journal.is_none() {
            // The copies of the files before the edit lie beside them.
            drop(backups);
            remove_empty(&self.folders);
        }
        DiskCompletion {
            changes: self.changes,
            folders: self.folders,
            forward: self.forward,
            _lease: self.lease,
            result,
            restoration_failure,
            drafts: draft_ids,
            unresolved,
            journal,
        }
    }
}

fn ask_workbench<T: Send + 'static>(
    inbox: &Inbox,
    decide: impl FnOnce(&mut CommandContext<'_>) -> Option<Result<T, EditError>> + Send + 'static,
) -> Result<T, EditError> {
    let (decision, answer) = mpsc::sync_channel(1);
    let _ = inbox.post_blocking(Box::new(move |cx| {
        let _ = decision.send(decide(cx));
    }));
    answer.recv().ok().flatten().unwrap_or_else(|| {
        Err(EditError::at(
            Path::new("workspace edit"),
            "the workbench closed during the edit",
        ))
    })
}

/// Checks that nothing is at `path`, or that not even its folder exists.
fn check_missing(path: &Path) -> Result<(), FileError> {
    let folders = path.ancestors().skip(1);
    let path = (folders.take_while(|folder| !folder.exists()).last()).unwrap_or(path);
    if DocumentFile::new_path(path)? == path {
        Ok(())
    } else {
        Err(FileError::Conflict)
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
    file: Option<&DocumentFile>,
    own: Option<DocumentId>,
) -> Result<(), EditError> {
    let identity = file.and_then(DocumentFile::file_identity);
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

fn has_folder(path: &Path) -> bool {
    path.parent().is_some_and(Path::exists)
}

fn check_parent(path: &Path, expected: Option<FileIdentity>) -> Result<(), EditError> {
    let current =
        DocumentFile::workspace_parent(path).map_err(|error| EditError::at(path, error))?;
    if current == expected {
        Ok(())
    } else {
        Err(EditError::at(path, "the parent directory was replaced"))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn replace(shell: &Shell, path: &Path, text: &str) -> Change {
        Target::capture(shell, path.to_owned(), 1024)
            .unwrap()
            .change(Some(FileImage::new(Arc::from(text))), Vec::new(), None)
            .unwrap()
    }

    #[test]
    fn a_prepared_language_edit_cannot_write_a_dependency_identified_after_preview() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let checkout = root.join("checkout");
        fs::create_dir(&checkout).unwrap();
        let file = checkout.join("lib.rs");
        fs::write(&file, "original").unwrap();
        let mut shell = Shell::default();
        let mut edit = WorkspaceEdit::new(vec![replace(&shell, &file, "from the server")]).unwrap();
        shell.set_dependency_workspaces([(checkout, vec![root])].into());
        for _ in 0..2 {
            let error = edit.apply(&mut shell).unwrap_err();
            assert!(error.to_string().contains("dependency source is read-only"));
            assert_eq!(fs::read_to_string(&file).unwrap(), "original");
        }
    }

    #[test]
    fn a_reload_from_before_a_deletion_cannot_replace_the_unsaved_buffer() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap().join("source.rs");
        fs::write(&path, "saved text").unwrap();
        let (file, _) = DocumentFile::workspace_snapshot(&path, 1024).unwrap();
        let session = DocumentSession::new(file.clone());
        session.edit(Rope::from_str("unsaved text"));
        let reload_revision = session.revision();

        file.workspace_remove().unwrap();
        session.workspace_resource(None);
        assert!(session.reload(file, reload_revision).is_err());
        assert_eq!(session.text(), "unsaved text");
        assert!(session.status().dirty);
        assert!(session.save().is_err());
    }

    #[test]
    fn a_failed_write_rolls_back_apply_and_undo_and_both_can_retry() {
        let directory = tempfile::tempdir().unwrap();
        let directory = directory.path().canonicalize().unwrap();
        let first = directory.join("a");
        let second = directory.join("b");
        fs::write(&first, "old").unwrap();
        fs::write(&second, "old").unwrap();
        let mut shell = Shell::default();
        let mut edit = WorkspaceEdit::new(vec![
            replace(&shell, &first, "new"),
            replace(&shell, &second, "new"),
        ])
        .unwrap();

        for (forward, from, to) in [(true, "old", "new"), (false, "new", "old")] {
            let error = edit
                .transition_with(&mut shell, forward, |path| {
                    if path == second {
                        assert_eq!(fs::read_to_string(&first).unwrap(), to);
                        return Err(EditError::at(path, "injected write failure"));
                    }
                    Ok(())
                })
                .unwrap_err();
            assert_eq!(error.path, second);
            assert_eq!(fs::read_to_string(&first).unwrap(), from);
            assert_eq!(fs::read_to_string(&second).unwrap(), from);
            assert_eq!(edit.transition(&mut shell, forward).unwrap(), 2);
            assert_eq!(fs::read_to_string(&first).unwrap(), to);
            assert_eq!(fs::read_to_string(&second).unwrap(), to);
        }
    }

    #[test]
    fn a_folder_is_made_with_its_first_file_and_goes_with_its_last_one() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let (old, new) = (root.join("parser"), root.join("syntax/reader"));
        fs::create_dir_all(old.join("tokens")).unwrap();
        let names = ["tree.rs", "tokens/word.rs"];
        for name in names {
            fs::write(old.join(name), name).unwrap();
        }
        let mut shell = Shell::default();
        let target = |path| Target::capture(&shell, path, 1024).unwrap();
        let moved = names.iter().flat_map(|name| {
            let (from, to) = (target(old.join(name)), target(new.join(name)));
            let text = from.closed().unwrap().1.clone();
            let created = to.change(Some(text), Vec::new(), None).unwrap();
            let removed = from.remove(Some(new.join(name)), String::new());
            [removed.unwrap(), created]
        });
        let folders = ["", "tokens"].map(|name| (old.join(name), new.join(name)));
        let mut edit =
            (WorkspaceEdit::new(moved.collect()).unwrap()).moving(folders.clone().into());

        let fail = |path: &Path| match path.ends_with("word.rs") {
            true => Err(EditError::at(path, "injected write failure")),
            false => Ok(()),
        };
        for (forward, from, to) in [(true, &old, &new), (false, &new, &old)] {
            let is_at = |folder: &Path| names.map(|name| folder.join(name).is_file());
            edit.transition_with(&mut shell, forward, fail).unwrap_err();
            assert_eq!((is_at(from), to.exists()), ([true; 2], false));
            shell.requests.clear();
            edit.transition(&mut shell, forward).unwrap();
            assert_eq!((is_at(to), from.exists()), ([true; 2], false));
            let told = folders
                .clone()
                .map(|(old, new)| if forward { (old, new) } else { (new, old) });
            assert!(matches!(
                shell.requests.front(),
                Some(crate::shell::ShellRequest::FilesMoved(moves)) if **moves == told
            ));
        }
        assert!(!root.join("syntax").exists());
    }

    #[test]
    fn a_closed_inbox_rolls_back_before_releasing_reserved_files() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().canonicalize().unwrap().join("disk.rs");
        fs::write(&file, "before").unwrap();
        let mut shell = Shell::default();
        let edit = WorkspaceEdit::new(vec![replace(&shell, &file, "after")]).unwrap();
        let job = edit.prepare(&mut shell, true).unwrap();
        assert!(shell.file_reserved(&file, None));
        let services = crate::services::Services::default();
        services.reader().close();
        job.spawn(
            services.inbox().clone(),
            |_, _| panic!("closed inbox cannot commit"),
            |_, _| panic!("closed inbox cannot deliver"),
        )
        .unwrap()
        .join()
        .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "before");
        assert!(!shell.file_reserved(&file, None));
    }

    #[test]
    fn apply_and_undo_refuse_same_length_changes_and_replaced_files() {
        let directory = tempfile::tempdir().unwrap();
        let directory = directory.path().canonicalize().unwrap();
        let existing = directory.join("a");
        let created = directory.join("b");
        fs::write(&existing, "one").unwrap();
        let mut shell = Shell::default();
        let mut edit = WorkspaceEdit::new(vec![
            replace(&shell, &existing, "two"),
            replace(&shell, &created, "new"),
        ])
        .unwrap();

        fs::write(&existing, "old").unwrap();
        assert_eq!(edit.apply(&mut shell).unwrap_err().path, existing);
        assert!(!created.exists());
        assert_eq!(fs::read_to_string(&existing).unwrap(), "old");
        fs::write(&existing, "one").unwrap();
        assert_eq!(edit.apply(&mut shell).unwrap(), 2);

        fs::remove_file(&created).unwrap();
        fs::write(&created, "new").unwrap();
        assert_eq!(edit.undo(&mut shell).unwrap_err().path, created);
        assert_eq!(fs::read_to_string(existing).unwrap(), "two");
        assert_eq!(fs::read_to_string(created).unwrap(), "new");
    }

    #[test]
    fn an_existing_destination_or_replaced_parent_cannot_receive_a_creation() {
        let directory = tempfile::tempdir().unwrap();
        let directory = directory.path().canonicalize().unwrap();
        let parent = directory.join("parent");
        fs::create_dir(&parent).unwrap();
        let path = parent.join("file");
        let mut shell = Shell::default();
        let mut edit = WorkspaceEdit::new(vec![replace(&shell, &path, "planned")]).unwrap();
        fs::write(&path, "external").unwrap();
        assert_eq!(edit.apply(&mut shell).unwrap_err().path, path);
        assert_eq!(fs::read_to_string(&path).unwrap(), "external");

        #[cfg(unix)]
        {
            fs::rename(&parent, directory.join("old-parent")).unwrap();
            fs::create_dir(&parent).unwrap();
            let failure = edit.apply(&mut shell).unwrap_err();
            assert_eq!(failure.path, path);
            assert!(failure.reason.contains("parent directory was replaced"));
            assert!(!path.exists());
        }
    }
}
