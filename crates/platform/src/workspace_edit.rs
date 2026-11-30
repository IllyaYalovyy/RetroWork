//! Checked text and file changes shared by editor tools.

use std::{
    collections::HashSet,
    fs::File,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering, mpsc},
    thread,
};

use ropey::Rope;

use crate::{
    CommandContext, DocumentId, Inbox, NativeValue, Shell, TextPoint, ViewEvent,
    document_file::{DocumentFile, FileError, FileIdentity},
    document_session::DocumentSession,
};

/// The file and reason for a refused edit, including any failed restoration.
#[derive(Debug, thiserror::Error)]
#[error("{path}: {reason}", path = .path.display())]
pub struct EditError {
    path: PathBuf,
    reason: String,
}

impl EditError {
    fn at(path: &Path, reason: impl std::fmt::Display) -> Self {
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
}

struct OpenResource {
    disk: Disk,
    destination: Option<PathBuf>,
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
    parent: Option<FileIdentity>,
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
    /// path with a canonical parent. A closed file must be regular UTF-8.
    pub fn capture(shell: &Shell, path: PathBuf, limit: u64) -> Result<Self, EditError> {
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
                }),
                None,
            )
        } else {
            let parent = DocumentFile::workspace_parent(&path)
                .map_err(|error| EditError::at(&path, error))?;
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
                destination,
            });
        }
        self.change(None, None, Some(label))
    }

    /// Plans a text replacement or, for a closed path, a creation or deletion.
    /// A caller can supply a label describing a resource operation in the preview.
    pub fn change(
        self,
        after: Option<FileImage>,
        cursor: Option<TextPoint>,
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
            cursor,
            label,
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
    cursor: Option<TextPoint>,
    label: Option<String>,
    disk_after: Option<FileImage>,
}

impl FileChange<Baseline> {
    fn changed(&self) -> bool {
        self.before.as_ref().map(FileImage::text) != self.after.as_ref().map(FileImage::text)
    }

    fn check_shell(
        &self,
        shell: &Shell,
        forward: bool,
        moving: Option<DocumentId>,
    ) -> Result<(), EditError> {
        match &self.baseline {
            Baseline::Open(open) => {
                let path = open.path(&self.path, forward);
                let detached = !forward
                    && open
                        .resource
                        .as_ref()
                        .is_some_and(|resource| resource.destination.is_none());
                let unchanged = shell
                    .document(open.document)
                    .and_then(|document| document.provider.session())
                    .is_some_and(|session| {
                        !session.status().saving
                            && session.path() == path
                            && session.removed_by_edit() == detached
                            && session == open.session
                            && session.revision() == open.revision
                            && session.baseline().load(Ordering::Acquire) == open.saved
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
                moving,
            ),
        }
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
            cursor: None,
            label: None,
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
        if let Baseline::Open(open) = &mut self.baseline {
            let image = if forward {
                self.after.as_ref().or(moved_text).or(self.before.as_ref())
            } else {
                self.before.as_ref()
            };
            let text = image.expect("open documents retain their text").text();
            let cursor = if forward { self.cursor } else { None };
            open.session
                .replace(open.revision, Rope::from_str(text), cursor)
                .expect("the checked session cannot change within this turn");
            if let Some(resource) = &open.resource {
                let path = open.path(&self.path, !forward);
                let file = published
                    .0
                    .iter()
                    .find(|(target, _)| target == path)
                    .expect("open resource has a disk change")
                    .1
                    .clone();
                open.session.workspace_resource(file);
                shell.publish_document_resource(
                    open.document,
                    path,
                    !(forward && resource.destination.is_none()),
                );
                open.saved = open.session.baseline().load(Ordering::Acquire);
            }
            open.revision = open.session.revision();
        }
    }
}

impl Open {
    fn path<'a>(&'a self, original: &'a Path, forward: bool) -> &'a Path {
        if !forward
            && let Some(destination) = self
                .resource
                .as_ref()
                .and_then(|resource| resource.destination.as_deref())
        {
            return destination;
        }
        original
    }
}

impl FileChange<Disk> {
    fn check_disk(&self) -> Result<(), EditError> {
        check_parent(&self.path, self.baseline.parent)?;
        match &self.baseline.file {
            Some((file, _)) => file.check_workspace_baseline(),
            None => check_missing(&self.path),
        }
        .map_err(|error| EditError::at(&self.path, error))
    }

    fn write(&mut self, forward: bool) -> Result<Option<tempfile::NamedTempFile>, EditError> {
        let Disk {
            file: current,
            parent,
        } = &mut self.baseline;
        check_parent(&self.path, *parent)?;
        let backup = current
            .as_ref()
            .map(|(file, _)| file.workspace_backup())
            .transpose()
            .map_err(|error| EditError::at(&self.path, error))?;
        let to = if forward { &self.after } else { &self.before };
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
        Ok(backup)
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
    pub path: PathBuf,
    pub label: Option<String>,
    pub before: Option<Arc<str>>,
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
                Some((resource.destination.clone()?, resource.original.clone()))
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
            preview,
            applied: false,
            restoration_failure: None,
        })
    }

    /// Whether this edit needs confirmation before it is applied.
    pub fn needs_preview(&self) -> bool {
        self.preview && !self.changes.is_empty()
    }

    /// The path and before/after text of each change in display order.
    pub fn preview(&self) -> Vec<PreviewFile> {
        self.changes
            .iter()
            .map(|change| PreviewFile {
                path: change.path.clone(),
                label: change.label.clone(),
                before: change.before.as_ref().map(|image| image.text.clone()),
                after: change.after.as_ref().map(|image| image.text.clone()),
            })
            .collect()
    }

    /// The number of changed paths.
    pub fn len(&self) -> usize {
        self.changes.len()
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
        let job = DiskJob {
            changes: self.disk_changes(),
            forward,
            lease: Arc::new(()),
            #[cfg(feature = "test-support")]
            before_write: None,
        };
        let completed = job.run(before_write, |published| {
            self.commit_buffers(shell, forward, &published)
        });
        self.finish(completed)
    }

    /// Whether this edit includes changes requiring disk I/O.
    pub fn has_disk_changes(&self) -> bool {
        self.changes.iter().any(|change| change.disk().is_some())
    }

    /// Checks session ownership and reserves disk files for one worker.
    pub fn prepare(&self, shell: &mut Shell, forward: bool) -> Result<DiskJob, EditError> {
        self.check_execution()?;
        self.check_shell(shell, forward)?;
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
        Ok(DiskJob {
            changes,
            forward,
            lease,
            #[cfg(feature = "test-support")]
            before_write: shell.edit_write_hook.clone(),
        })
    }

    /// Rechecks every open session, then commits all buffer and resource changes in one UI turn.
    pub fn commit_buffers(
        &mut self,
        shell: &mut Shell,
        forward: bool,
        published: &PublishedFiles,
    ) -> Result<(), EditError> {
        for change in &self.changes {
            if matches!(change.baseline, Baseline::Open(_)) {
                change.check_shell(shell, forward, None)?;
            }
        }
        let moved_text: Vec<_> = self
            .changes
            .iter()
            .map(|change| {
                let Baseline::Open(open) = &change.baseline else {
                    return None;
                };
                let destination = open.resource.as_ref()?.destination.as_ref()?;
                self.changes
                    .iter()
                    .find(|target| &target.path == destination)?
                    .after
                    .clone()
            })
            .collect();
        for (change, image) in self.changes.iter_mut().zip(moved_text) {
            change.replace_open(forward, image.as_ref(), published, shell);
        }
        Ok(())
    }

    /// Takes back the worker's baselines and releases the reservation.
    pub fn finish(&mut self, result: DiskCompletion) -> Result<usize, EditError> {
        let targets = self
            .changes
            .iter_mut()
            .filter(|change| change.disk().is_some());
        for (target, written) in targets.zip(result.changes) {
            target.take_disk(written.baseline);
        }
        self.restoration_failure = result.restoration_failure;
        result.result?;
        self.applied = result.forward;
        Ok(self.len())
    }

    fn disk_changes(&self) -> Vec<FileChange<Disk>> {
        self.changes
            .iter()
            .filter_map(FileChange::disk_change)
            .collect()
    }

    fn check_shell(&self, shell: &Shell, forward: bool) -> Result<(), EditError> {
        for change in &self.changes {
            let mut moving = None;
            if !forward {
                moving = self.changes.iter().find_map(|source| {
                    let Baseline::Open(open) = &source.baseline else {
                        return None;
                    };
                    (open.resource.as_ref()?.destination.as_ref()? == &change.path)
                        .then_some(open.document)
                });
            }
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
            change.check_shell(shell, forward, moving)?;
        }
        Ok(())
    }

    fn check_execution(&self) -> Result<(), EditError> {
        match &self.restoration_failure {
            Some((path, reason)) => Err(EditError::at(path, reason)),
            None => Ok(()),
        }
    }
}

#[cfg(feature = "test-support")]
pub(crate) type WriteHook = Arc<dyn Fn(&Path) -> std::io::Result<()> + Send + Sync>;

#[cfg(feature = "test-support")]
impl Shell {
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
    forward: bool,
    lease: Arc<()>,
    #[cfg(feature = "test-support")]
    before_write: Option<WriteHook>,
}

/// The final published files handed to the UI after the worker checks them.
pub struct PublishedFiles(Vec<(PathBuf, Option<DocumentFile>)>);

/// Result of a disk job, including the baselines after commit or rollback.
pub struct DiskCompletion {
    changes: Vec<FileChange<Disk>>,
    forward: bool,
    _lease: Arc<()>,
    result: Result<(), EditError>,
    restoration_failure: Option<(PathBuf, String)>,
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
        thread::Builder::new()
            .name("workspace-edit".into())
            .spawn(move || {
                #[cfg(feature = "test-support")]
                let before_write = self.before_write.clone();
                let completed = self.run(
                    |_path| {
                        #[cfg(feature = "test-support")]
                        if let Some(hook) = &before_write {
                            hook(_path).map_err(|error| EditError::at(_path, error))?;
                        }
                        Ok(())
                    },
                    |published| {
                        let (decision, answer) = mpsc::sync_channel(1);
                        let _ = inbox.post_blocking(Box::new(move |cx| {
                            let _ = decision.send(ready(cx, &published));
                        }));
                        answer.recv().ok().flatten().unwrap_or_else(|| {
                            Err(EditError::at(
                                Path::new("workspace edit"),
                                "the workbench closed during the edit",
                            ))
                        })
                    },
                );
                let _ = inbox.post_blocking(Box::new(move |cx| finished(completed, cx)));
            })
    }

    fn run(
        mut self,
        mut before_write: impl FnMut(&Path) -> Result<(), EditError>,
        ready: impl FnOnce(PublishedFiles) -> Result<(), EditError>,
    ) -> DiskCompletion {
        let mut backups = Vec::with_capacity(self.changes.len());
        let result = (|| {
            for change in &self.changes {
                change.check_disk()?;
            }
            for change in &mut self.changes {
                before_write(&change.path)?;
                backups.push(change.write(self.forward)?);
            }
            for change in &self.changes {
                change.check_disk()?;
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
            ready(PublishedFiles(published))
        })();
        let mut restoration_failure = None;
        let result = result.map_err(|mut error| {
            let written = backups.len();
            for (done, backup) in self.changes[..written].iter_mut().zip(backups).rev() {
                if let Err(restore) = done.restore(self.forward, backup) {
                    error
                        .reason
                        .push_str(&format!("\nCould not restore {restore}"));
                    restoration_failure = Some((restore.path, restore.reason));
                }
            }
            error
        });
        DiskCompletion {
            changes: self.changes,
            forward: self.forward,
            _lease: self.lease,
            result,
            restoration_failure,
        }
    }
}

fn check_missing(path: &Path) -> Result<(), FileError> {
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

fn check_closed(
    shell: &Shell,
    path: &Path,
    file: Option<&DocumentFile>,
    moving: Option<DocumentId>,
) -> Result<(), EditError> {
    let identity = file.and_then(DocumentFile::file_identity);
    if shell.file_reserved(path, identity)
        || shell.documents().iter().any(|doc| {
            Some(doc.id) != moving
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
            .change(Some(FileImage::new(Arc::from(text))), None, None)
            .unwrap()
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
