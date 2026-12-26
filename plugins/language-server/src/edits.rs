//! Converts LSP operations to checked editor workspace changes.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use lsp_types::{
    DocumentChangeOperation, DocumentChanges, OneOf, ResourceOp, TextEdit, WorkspaceEdit,
};
use retrowork_editor::MAX_SOURCE_BYTES;
use retrowork_platform::{
    DocumentId, Shell, TextPoint,
    document_file::{DocumentFile, FileIdentity, digest},
    workspace_edit::{FileImage, Target, WorkspaceEdit as CheckedEdit},
};
use ropey::Rope;

use crate::{
    servers::{file_name, open_session, path_of},
    text::{self, Encoding, Misplaced},
};

pub(crate) const OVERLAY_VERSION: i32 = 0;
const MAX_EDITS: usize = 10_000;
const MAX_PATHS: usize = 256;
const MAX_WORKSPACE_ENTRIES: usize = 25_000;
const MAX_SNAPSHOT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PREVIEW_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub(crate) enum EditError {
    #[error("the edit {0}, which is not supported")]
    Unsupported(&'static str),
    #[error("the edit has more than {MAX_EDITS} changes or {MAX_PATHS} paths")]
    TooMany,
    #[error("the edit exceeds the {MAX_PREVIEW_BYTES} byte preview limit")]
    PreviewTooLarge,
    #[error("{0} changed after the language server was asked, or has no checked baseline")]
    Changed(String),
    #[error("the edit is for version {wanted} of {file}, which is not the version the server had")]
    Version { file: String, wanted: i32 },
    #[error("{0} has unsaved changes that the language server does not have")]
    Unsynced(String),
    #[error("the edit of {file} is invalid: {reason}")]
    Invalid { file: String, reason: &'static str },
    #[error("the edit makes {0} larger than {MAX_SOURCE_BYTES} bytes")]
    TooLarge(String),
    #[error(transparent)]
    Checked(#[from] retrowork_platform::workspace_edit::EditError),
}

/// The edits for one file, in the server's position encoding.
#[derive(Clone, Debug)]
pub(crate) struct FileEdit {
    pub(crate) path: PathBuf,
    pub(crate) version: Option<i32>,
    pub(crate) edits: Vec<TextEdit>,
    /// Where the caret goes: this many bytes into the text of the first edit.
    /// Without it the caret stays at the text it is at.
    pub(crate) cursor: Option<usize>,
}

/// The order of resource and text operations is significant.
#[derive(Clone, Debug)]
pub(crate) enum Operation {
    Edit(FileEdit),
    Create(PathBuf),
    Rename(PathBuf, PathBuf),
    Delete(PathBuf),
    /// Says that a folder gets another path. Its files are renamed one by one.
    RenameFolder(PathBuf, PathBuf),
}

impl Operation {
    fn paths(&self) -> [Option<&Path>; 2] {
        match self {
            Self::Edit(file) => [Some(&file.path), None],
            Self::Create(path) | Self::Delete(path) => [Some(path), None],
            Self::Rename(from, to) => [Some(from), Some(to)],
            Self::RenameFolder(..) => [None, None],
        }
    }
}

/// An open document whose current text the server had.
#[derive(Clone, Debug)]
pub(crate) struct KnownDocument {
    pub(crate) document: DocumentId,
    pub(crate) path: PathBuf,
    pub(crate) revision: u64,
    /// The version the server counted, or empty if it read the file from disk.
    pub(crate) version: Option<i32>,
}

/// The open documents in sync at request time.
#[derive(Clone, Debug, Default)]
pub(crate) struct Known(pub(crate) Vec<KnownDocument>);

/// Disk fingerprints from before the discovery request. They guard the
/// subsequent synchronization and keep newly occupied destinations ineligible.
#[derive(Default)]
pub(crate) struct DiskSnapshot {
    root: PathBuf,
    files: BTreeMap<PathBuf, Option<(Option<FileIdentity>, String)>>,
    complete: bool,
    directories: BTreeSet<PathBuf>,
}

impl DiskSnapshot {
    /// Reads bounded fingerprints for regular, non-ignored workspace files.
    pub(crate) fn capture(root: PathBuf, cancelled: impl Fn() -> bool) -> Self {
        let mut remaining = MAX_SNAPSHOT_BYTES;
        Self::capture_with_budget(root, &mut remaining, cancelled)
    }

    fn capture_with_budget(
        root: PathBuf,
        remaining: &mut u64,
        cancelled: impl Fn() -> bool,
    ) -> Self {
        let mut snapshot = Self {
            root,
            complete: true,
            ..Self::default()
        };
        let walk = ignore::WalkBuilder::new(&snapshot.root)
            .hidden(false)
            .require_git(false)
            .git_global(false)
            .filter_entry(|entry| {
                !matches!(
                    entry.file_name().to_str(),
                    Some(".git" | "target" | ".retrowork")
                )
            })
            .build();
        for (index, entry) in walk.enumerate() {
            if cancelled() || index >= MAX_WORKSPACE_ENTRIES {
                snapshot.complete = false;
                break;
            }
            let Ok(entry) = entry else {
                snapshot.complete = false;
                continue;
            };
            if entry.file_type().is_some_and(|kind| kind.is_dir()) {
                snapshot.directories.insert(entry.into_path());
                continue;
            }
            let fingerprint = entry
                .file_type()
                .filter(|kind| kind.is_file())
                .and_then(|_| {
                    DocumentFile::open_budgeted(entry.path(), MAX_SOURCE_BYTES, remaining).ok()
                })
                .map(|file| {
                    let text = file.text();
                    (file.file_identity(), digest(&Rope::from_str(&text)))
                });
            snapshot.files.insert(entry.into_path(), fingerprint);
        }
        snapshot
    }

    /// Loads only existing closed targets named by the discovery response.
    pub(crate) fn overlays(
        &self,
        shell: &Shell,
        operations: &[Operation],
    ) -> Result<Vec<(PathBuf, Rope)>, EditError> {
        let paths: BTreeSet<_> = operations
            .iter()
            .flat_map(Operation::paths)
            .flatten()
            .collect();
        if paths.len() > MAX_PATHS {
            return Err(EditError::TooMany);
        }
        let mut total = 0;
        let mut overlays = Vec::new();
        for path in paths {
            if open_session(shell, path).is_some() {
                continue;
            }
            if self.root.as_os_str().is_empty() || !path.starts_with(&self.root) {
                return Err(EditError::Changed(path.display().to_string()));
            }
            let target = Target::capture(shell, path.to_owned(), MAX_SOURCE_BYTES)?;
            self.check(path, &target)?;
            if let Some((_, image)) = target.closed() {
                total += image.text().len();
                if total > MAX_PREVIEW_BYTES {
                    return Err(EditError::PreviewTooLarge);
                }
                overlays.push((path.to_owned(), Rope::from_str(image.text())));
            }
        }
        Ok(overlays)
    }

    fn check(&self, path: &Path, target: &Target) -> Result<(), EditError> {
        let matches = if let Some((file, image)) = target.closed() {
            self.matches_file(path, file, image.text())
        } else {
            // The file is created together with its folder if that is missing.
            let folder = path.ancestors().skip(1).find(|folder| folder.exists());
            self.complete
                && !self.files.contains_key(path)
                && folder.is_some_and(|folder| self.directories.contains(folder))
        };
        if path.starts_with(&self.root) && !self.root.as_os_str().is_empty() && matches {
            Ok(())
        } else {
            Err(EditError::Changed(path.display().to_string()))
        }
    }

    fn matches_file(&self, path: &Path, file: &DocumentFile, text: &str) -> bool {
        self.files
            .get(path)
            .and_then(Option::as_ref)
            .is_some_and(|(identity, hash)| {
                file.file_identity() == *identity && digest(&Rope::from_str(text)) == *hash
            })
    }
}

/// Converts the response, keeping the server's operation order. The legacy
/// map of text edits has no order, so use path order for a stable preview.
pub(crate) fn files(edit: WorkspaceEdit) -> Result<Vec<Operation>, EditError> {
    let file = |uri, version, edits| {
        Ok(Operation::Edit(FileEdit {
            path: path(uri)?,
            version,
            edits,
            cursor: None,
        }))
    };
    let document_edit = |edit: lsp_types::TextDocumentEdit| {
        let edits = edit
            .edits
            .into_iter()
            .map(|edit| match edit {
                OneOf::Left(edit) => edit,
                OneOf::Right(annotated) => annotated.text_edit,
            })
            .collect();
        file(edit.text_document.uri, edit.text_document.version, edits)
    };
    match edit.document_changes {
        Some(DocumentChanges::Edits(edits)) => edits.into_iter().map(document_edit).collect(),
        Some(DocumentChanges::Operations(operations)) => {
            let mut changes = Vec::new();
            for operation in operations {
                match operation {
                    DocumentChangeOperation::Edit(edit) => changes.push(document_edit(edit)?),
                    DocumentChangeOperation::Op(op) => match op {
                        ResourceOp::Create(create) => {
                            changes.push(Operation::Create(path(create.uri)?));
                        }
                        ResourceOp::Rename(rename) => {
                            changes
                                .extend(renamed(&path(rename.old_uri)?, &path(rename.new_uri)?)?);
                        }
                        ResourceOp::Delete(delete) => {
                            changes.push(Operation::Delete(path(delete.uri)?));
                        }
                    },
                }
            }
            Ok(changes)
        }
        None => {
            let mut changes: Vec<_> = edit.changes.unwrap_or_default().into_iter().collect();
            changes.sort_by(|(a, _), (b, _)| a.as_str().cmp(b.as_str()));
            changes
                .into_iter()
                .map(|(uri, edits)| file(uri, None, edits))
                .collect()
        }
    }
}

/// Renames a file, or one by one the files in a folder, so that each can be
/// checked, shown and put back.
pub(crate) fn renamed(from: &Path, to: &Path) -> Result<Vec<Operation>, EditError> {
    if !from.is_dir() {
        return Ok(vec![Operation::Rename(from.to_owned(), to.to_owned())]);
    }
    if to.exists() {
        return Err(invalid(
            &to.display().to_string(),
            "the folder exists already",
        ));
    }
    let entries = ignore::WalkBuilder::new(from)
        .standard_filters(false)
        .build();
    let mut operations = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            EditError::Checked(retrowork_platform::workspace_edit::EditError::at(
                from, error,
            ))
        })?;
        if operations.len() >= MAX_PATHS {
            return Err(EditError::TooMany);
        }
        let is_folder = entry.file_type().is_some_and(|kind| kind.is_dir());
        let old = entry.into_path();
        let within = old
            .strip_prefix(from)
            .expect("the walk stays in the folder");
        let new = to.join(within);
        operations.push(if is_folder {
            Operation::RenameFolder(old, new)
        } else {
            Operation::Rename(old, new)
        });
    }
    Ok(operations)
}

fn path(uri: lsp_types::Uri) -> Result<PathBuf, EditError> {
    path_of(&uri).ok_or(EditError::Unsupported(
        "changes something that is not a file",
    ))
}

struct PlannedFile {
    image: FileImage,
    origin: Option<PathBuf>,
}

struct Planned {
    target: Target,
    file: Option<PlannedFile>,
    version: Option<i32>,
    cursor: Option<TextPoint>,
    edited: bool,
}

impl Planned {
    fn capture(
        shell: &Shell,
        known: &Known,
        disk: &DiskSnapshot,
        synchronized: &BTreeSet<PathBuf>,
        path: &Path,
    ) -> Result<Self, EditError> {
        let name = file_name(path);
        if (disk.root.as_os_str().is_empty() || !path.starts_with(&disk.root))
            && open_session(shell, path).is_none()
        {
            return Err(EditError::Changed(path.display().to_string()));
        }
        let target = Target::capture(shell, path.to_owned(), MAX_SOURCE_BYTES)?;
        let (image, version) = match target.open() {
            Some((document, session, revision)) => {
                let at = known
                    .0
                    .iter()
                    .find(|at| at.document == document && at.path == path);
                let Some(at) = at.filter(|at| at.revision == revision) else {
                    return Err(if at.is_none() && session.status().dirty {
                        EditError::Unsynced(name)
                    } else {
                        EditError::Changed(name)
                    });
                };
                (
                    Some(FileImage::new(Arc::from(session.text().to_string()))),
                    at.version,
                )
            }
            None => {
                if known.0.iter().any(|at| at.path == path) {
                    return Err(EditError::Changed(name));
                }
                disk.check(path, &target)?;
                if target.closed().is_some() && !synchronized.contains(path) {
                    return Err(EditError::Changed(path.display().to_string()));
                }
                (
                    target.closed().map(|(_, image)| image.clone()),
                    synchronized.contains(path).then_some(OVERLAY_VERSION),
                )
            }
        };
        Ok(Self {
            file: image.map(|image| PlannedFile {
                image,
                origin: Some(path.to_owned()),
            }),
            target,
            version,
            cursor: None,
            edited: false,
        })
    }

    fn edit(&mut self, file: &FileEdit, encoding: Encoding) -> Result<(), EditError> {
        let name = file_name(&file.path);
        if self.edited {
            return Err(invalid(&name, "it names the file twice"));
        }
        if let Some(wanted) = file.version.filter(|wanted| Some(*wanted) != self.version) {
            return Err(EditError::Version { file: name, wanted });
        }
        let planned = self
            .file
            .as_mut()
            .ok_or_else(|| invalid(&name, "the file does not exist"))?;
        let (after, cursor) = edited(
            &Rope::from_str(planned.image.text()),
            file,
            encoding,
            &name,
            None,
        )?;
        planned.image = planned.image.with_text(Arc::from(after.to_string()));
        self.cursor = cursor;
        self.edited = true;
        Ok(())
    }

    fn create(&mut self, path: &Path, file: PlannedFile) -> Result<(), EditError> {
        if self.file.is_some() || self.target.open().is_some() || self.target.closed().is_some() {
            return Err(invalid(
                &path.display().to_string(),
                "destination already exists",
            ));
        }
        self.file = Some(file);
        self.edited = false;
        Ok(())
    }

    fn remove(&mut self, path: &Path) -> Result<PlannedFile, EditError> {
        self.file
            .take()
            .ok_or_else(|| invalid(&path.display().to_string(), "the file does not exist"))
    }
}

fn invalid(file: &str, reason: &'static str) -> EditError {
    EditError::Invalid {
        file: file.to_owned(),
        reason,
    }
}

/// Checks the server's baselines, evaluates its operations without writes,
/// and packages the resulting file changes for preview, apply and undo.
pub(crate) fn plan(
    shell: &Shell,
    known: &Known,
    disk: &DiskSnapshot,
    synchronized: &BTreeSet<PathBuf>,
    encoding: Encoding,
    operations: &[Operation],
) -> Result<CheckedEdit, EditError> {
    if operations
        .iter()
        .map(|op| match op {
            Operation::Edit(file) => file.edits.len().max(1),
            _ => 1,
        })
        .sum::<usize>()
        > MAX_EDITS
    {
        return Err(EditError::TooMany);
    }
    let mut planned = BTreeMap::<PathBuf, Planned>::new();
    let mut before_bytes = 0;
    let mut at = |path: &Path| {
        if !planned.contains_key(path) {
            if planned.len() >= MAX_PATHS {
                return Err(EditError::TooMany);
            }
            let file = Planned::capture(shell, known, disk, synchronized, path)?;
            before_bytes += file.file.as_ref().map_or(0, |file| file.image.text().len());
            if before_bytes > MAX_PREVIEW_BYTES {
                return Err(EditError::PreviewTooLarge);
            }
            planned.insert(path.to_owned(), file);
        }
        Ok(())
    };
    for path in operations.iter().flat_map(Operation::paths).flatten() {
        at(path)?;
    }
    let mut folders = Vec::new();
    for operation in operations {
        match operation {
            Operation::Edit(file) => planned.get_mut(&file.path).unwrap().edit(file, encoding)?,
            Operation::Create(path) => planned.get_mut(path).unwrap().create(
                path,
                PlannedFile {
                    image: FileImage::new(Arc::from("")),
                    origin: None,
                },
            )?,
            Operation::Delete(path) => {
                planned.get_mut(path).unwrap().remove(path)?;
            }
            Operation::Rename(from, to) => {
                if from == to {
                    return Err(invalid(
                        &to.display().to_string(),
                        "destination already exists",
                    ));
                }
                let file = planned.get_mut(from).unwrap().remove(from)?;
                planned.get_mut(to).unwrap().create(to, file)?;
            }
            Operation::RenameFolder(from, to) => folders.push((from.clone(), to.clone())),
        }
    }
    let after_bytes: usize = planned
        .values()
        .filter_map(|path| path.file.as_ref())
        .map(|file| file.image.text().len())
        .sum();
    if before_bytes + after_bytes > MAX_PREVIEW_BYTES {
        return Err(EditError::PreviewTooLarge);
    }
    let destinations: BTreeMap<_, _> = planned
        .iter()
        .filter_map(|(path, entry)| {
            let origin = entry.file.as_ref()?.origin.as_ref()?;
            (origin != path).then(|| (origin.clone(), path.clone()))
        })
        .collect();
    let relative = |path: &Path| {
        path.strip_prefix(&disk.root)
            .unwrap_or(path)
            .display()
            .to_string()
    };
    let changes = planned
        .into_iter()
        .map(|(path, entry)| {
            let change = if let Some(file) = entry.file {
                let label = match file.origin {
                    Some(origin) if origin == path => None,
                    Some(origin) => Some(format!("Rename from {}", relative(&origin))),
                    None => Some("Create".into()),
                };
                entry.target.change(Some(file.image), entry.cursor, label)?
            } else if entry.target.open().is_some() || entry.target.closed().is_some() {
                let destination = destinations.get(&path);
                let label = destination.map_or_else(
                    || "Delete".into(),
                    |to| format!("Rename to {}", relative(to)),
                );
                entry.target.remove(destination.cloned(), label)?
            } else {
                entry.target.change(None, None, None)?
            };
            if let Some(saved) = change.removed_file()
                && !disk.matches_file(&path, saved, &saved.text())
            {
                return Err(EditError::Changed(path.display().to_string()));
            }
            Ok(change)
        })
        .collect::<Result<Vec<_>, EditError>>()?;
    Ok(CheckedEdit::new(changes)?.moving(folders))
}

/// `text` with the edits of `file` applied, and where the cursor goes. The
/// edits' ranges must lie in the text, on character boundaries, and must not
/// overlap; insertions at one place keep their order.
pub(crate) fn edited(
    text: &Rope,
    file: &FileEdit,
    encoding: Encoding,
    name: &str,
    cursor_before: Option<usize>,
) -> Result<(Rope, Option<TextPoint>), EditError> {
    if file.edits.len() > MAX_EDITS {
        return Err(EditError::TooMany);
    }
    let invalid = |reason| EditError::Invalid {
        file: name.to_owned(),
        reason,
    };
    let place = |position| {
        text::offset(text, position, encoding).map_err(|misplaced| match misplaced {
            Misplaced::PastEnd => invalid("a range is past the end of the text"),
            Misplaced::InsideCharacter => invalid("a range splits a character"),
        })
    };
    let mut ranges = Vec::with_capacity(file.edits.len());
    for (index, edit) in file.edits.iter().enumerate() {
        let (start, end) = (place(edit.range.start)?, place(edit.range.end)?);
        if start > end {
            return Err(invalid("a range ends before it starts"));
        }
        ranges.push((start, end, &edit.new_text, index));
    }
    ranges.sort_by_key(|(start, end, _, _)| (*start, *end));
    if ranges.windows(2).any(|pair| pair[1].0 < pair[0].1) {
        return Err(invalid("two changes overlap"));
    }
    let cursor = (file
        .cursor
        .and_then(|offset| cursor_offset(&ranges, offset)))
    .or_else(|| cursor_before.map(|offset| follow_cursor(text, &ranges, offset)));
    let mut after = text.clone();
    for (start, end, new_text, _) in ranges.into_iter().rev() {
        after.remove(start..end);
        after.insert(start, new_text);
    }
    if after.len() as u64 > MAX_SOURCE_BYTES {
        return Err(EditError::TooLarge(name.to_owned()));
    }
    let cursor = cursor.map(|offset| text::point_at(&after, offset));
    Ok((after, cursor))
}

/// Follows the original byte offset across disjoint edits. Inside a replacement,
/// use the number of non-whitespace characters before the cursor as an anchor.
fn follow_cursor(text: &Rope, ranges: &[(usize, usize, &String, usize)], offset: usize) -> usize {
    let mut growth = 0_isize;
    for &(start, end, replacement, _) in ranges {
        if offset < start {
            break;
        }
        if offset < end {
            let rank = text
                .slice(start..offset)
                .chars()
                .filter(|c| !c.is_whitespace())
                .count();
            let relative = replacement
                .char_indices()
                .filter(|(_, c)| !c.is_whitespace())
                .nth(rank)
                .map_or(replacement.len(), |(index, _)| index);
            return (start as isize + growth) as usize + relative;
        }
        growth += replacement.len() as isize - (end - start) as isize;
    }
    (offset as isize + growth) as usize
}

/// Where byte `offset` of the first edit's new text lies in the edited text:
/// the start of that edit has moved by the net growth of the edits before it.
fn cursor_offset(sorted: &[(usize, usize, &String, usize)], offset: usize) -> Option<usize> {
    let position = sorted.iter().position(|(.., index)| *index == 0)?;
    let growth: isize = (sorted[..position].iter())
        .map(|(start, end, new_text, _)| new_text.len() as isize - (end - start) as isize)
        .sum();
    Some((sorted[position].0 as isize + growth) as usize + offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_file_takes_a_limited_number_of_changes() {
        let insertion = TextEdit::new(Default::default(), "x".into());
        let mut file = FileEdit {
            path: "main.fake".into(),
            version: None,
            edits: vec![insertion; MAX_EDITS],
            cursor: None,
        };
        let change = |file: &FileEdit| edited(&"y".into(), file, Encoding::default(), "", None);
        let (text, _) = change(&file).unwrap();
        assert_eq!(text.len(), MAX_EDITS + 1);
        file.edits.push(file.edits[0].clone());
        assert!(matches!(change(&file), Err(EditError::TooMany)));
    }

    #[test]
    fn rejected_reads_count_against_the_workspace_budget() {
        let root = tempfile::tempdir().unwrap();
        for index in 0..8 {
            fs::write(root.path().join(format!("{index}.rs")), [0xff; 4]).unwrap();
        }
        fs::write(root.path().join("large.rs"), [0; 20]).unwrap();
        let mut remaining = 10;
        let scan =
            DiskSnapshot::capture_with_budget(root.path().to_owned(), &mut remaining, || false);
        assert!(scan.files.values().all(Option::is_none));
        assert_eq!(remaining, 2);
        for index in 0..8 {
            fs::write(root.path().join(format!("{index}.rs")), "text").unwrap();
        }
        let mut remaining = 10;
        let scan =
            DiskSnapshot::capture_with_budget(root.path().to_owned(), &mut remaining, || false);
        assert_eq!(scan.files.values().flatten().count(), 2);
    }
}
