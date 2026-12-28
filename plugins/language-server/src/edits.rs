//! Converts LSP operations to checked editor workspace changes.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};

use lsp_types::{
    InsertTextFormat, OptionalVersionedTextDocumentIdentifier, ResourceOp, TextEdit, Uri,
};
use retrowork_editor::MAX_SOURCE_BYTES;
use retrowork_platform::{
    DocumentId, Shell, TextPoint,
    document_file::{Baseline, Digest, DocumentFile, FileIdentity},
    document_session::Blank as Places,
    here,
    workspace_edit::{Captured, FileImage, Target, WorkspaceEdit as CheckedEdit},
};
use ropey::Rope;
use serde::Deserialize;
use serde_json::Value;

use crate::{
    servers::{file_name, open_session, path_of},
    snippet::{Blank, Snippet},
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

/// What a server wants to change in files. `lsp-types` has no edits whose new
/// text is a snippet, which rust-analyzer sends to clients that know them.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkspaceEdit {
    changes: Option<HashMap<Uri, Vec<TextEdit>>>,
    document_changes: Option<Vec<DocumentChange>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum DocumentChange {
    #[serde(rename_all = "camelCase")]
    Edit {
        text_document: OptionalVersionedTextDocumentIdentifier,
        edits: Vec<DocumentEdit>,
    },
    Files(ResourceOp),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocumentEdit {
    #[serde(flatten)]
    edit: TextEdit,
    insert_text_format: Option<InsertTextFormat>,
}

/// The edits for one file, in the server's position encoding.
#[derive(Clone, Debug)]
pub(crate) struct FileEdit {
    pub(crate) path: PathBuf,
    pub(crate) version: Option<i32>,
    pub(crate) edits: Vec<TextEdit>,
    /// What the user is to fill in: the index of an edit, and a blank of its new
    /// text. Without any the caret stays at the text it is at.
    pub(crate) blanks: Vec<(usize, Blank)>,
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
    files: BTreeMap<PathBuf, Option<(FileIdentity, Digest)>>,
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
        let here = here();
        let files = here.files();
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
                    DocumentFile::open_budgeted(files, entry.path(), MAX_SOURCE_BYTES, remaining)
                        .ok()
                })
                .map(|file| (file.file_identity(), *file.digest()));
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
            let target = target_with_file(shell, path)?;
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
        let matches = if let Some((file, _)) = target.closed() {
            self.matches_file(path, file)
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

    fn matches_file(&self, path: &Path, file: &Baseline) -> bool {
        let known = self.files.get(path).and_then(Option::as_ref);
        known.is_some_and(|known| *known == (file.file_identity(), *file.digest()))
    }
}

/// What is at `path`, with its file, so that it can be moved or removed.
fn target_with_file(shell: &Shell, path: &Path) -> Result<Target, EditError> {
    let captured = Captured::read(here().files(), path.to_owned(), MAX_SOURCE_BYTES);
    Ok(Target::new(shell, captured)?)
}

/// Converts the response, keeping the server's operation order. The legacy
/// map of text edits has no order, so use path order for a stable preview.
pub(crate) fn files(edit: WorkspaceEdit) -> Result<Vec<Operation>, EditError> {
    let file = |uri, version, edits, blanks| {
        Ok(Operation::Edit(FileEdit {
            path: path(uri)?,
            version,
            edits,
            blanks,
        }))
    };
    let Some(operations) = edit.document_changes else {
        let mut changes: Vec<_> = edit.changes.unwrap_or_default().into_iter().collect();
        changes.sort_by(|(a, _), (b, _)| a.as_str().cmp(b.as_str()));
        return changes
            .into_iter()
            .map(|(uri, edits)| file(uri, None, edits, Vec::new()))
            .collect();
    };
    let mut changes = Vec::new();
    for operation in operations {
        match operation {
            DocumentChange::Edit {
                text_document,
                edits,
            } => {
                let (edits, blanks) = expanded(edits);
                changes.push(file(
                    text_document.uri,
                    text_document.version,
                    edits,
                    blanks,
                )?);
            }
            DocumentChange::Files(ResourceOp::Create(create)) => {
                changes.push(Operation::Create(path(create.uri)?));
            }
            DocumentChange::Files(ResourceOp::Rename(rename)) => {
                changes.extend(renamed(&path(rename.old_uri)?, &path(rename.new_uri)?)?);
            }
            DocumentChange::Files(ResourceOp::Delete(delete)) => {
                changes.push(Operation::Delete(path(delete.uri)?));
            }
        }
    }
    Ok(changes)
}

/// Reads the `edits` of one file in an answer of a server. Their new texts are
/// plain, also where the server sent a snippet.
pub fn text_edits(edits: Value) -> serde_json::Result<Vec<TextEdit>> {
    serde_json::from_value(edits).map(|edits| expanded(edits).0)
}

/// The edits with plain texts, and the blanks of those whose text is a snippet.
fn expanded(edits: Vec<DocumentEdit>) -> (Vec<TextEdit>, Vec<(usize, Blank)>) {
    let mut blanks = Vec::new();
    let expand = |(index, edit): (usize, DocumentEdit)| {
        let DocumentEdit {
            mut edit,
            insert_text_format,
        } = edit;
        if insert_text_format == Some(InsertTextFormat::SNIPPET) {
            // The server has indented the lines already.
            let snippet = Snippet::expand(&edit.new_text, "");
            edit.new_text = snippet.text;
            blanks.extend(snippet.blanks.into_iter().map(|blank| (index, blank)));
        }
        edit
    };
    let edits = edits.into_iter().enumerate().map(expand).collect();
    (edits, blanks)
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
    blanks: Vec<Places>,
    edited: bool,
}

impl Planned {
    fn capture(
        shell: &Shell,
        known: &Known,
        disk: &DiskSnapshot,
        synchronized: &BTreeSet<PathBuf>,
        path: &Path,
        goes_away: bool,
    ) -> Result<Self, EditError> {
        let name = file_name(path);
        if (disk.root.as_os_str().is_empty() || !path.starts_with(&disk.root))
            && open_session(shell, path).is_none()
        {
            return Err(EditError::Changed(path.display().to_string()));
        }
        // Only the text of an open document counts, unless its file goes away.
        let open = if goes_away {
            None
        } else {
            Target::of_open_document(shell, path, MAX_SOURCE_BYTES)?
        };
        let target = open.map_or_else(|| target_with_file(shell, path), Ok)?;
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
            blanks: Vec::new(),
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
        let after = edited(
            &Rope::from_str(planned.image.text()),
            file,
            encoding,
            &name,
            None,
        )?;
        planned.image = (planned.image).with_text(Arc::from(after.text.to_string()));
        self.blanks = after.blanks;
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
    let gone: BTreeSet<_> = (operations.iter())
        .filter_map(|operation| match operation {
            Operation::Delete(path) | Operation::Rename(path, _) => Some(path.as_path()),
            _ => None,
        })
        .collect();
    let mut planned = BTreeMap::<PathBuf, Planned>::new();
    let mut before_bytes = 0;
    let mut at = |path: &Path| {
        if !planned.contains_key(path) {
            if planned.len() >= MAX_PATHS {
                return Err(EditError::TooMany);
            }
            let goes_away = gone.contains(path);
            let file = Planned::capture(shell, known, disk, synchronized, path, goes_away)?;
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
                (entry.target).change(Some(file.image), entry.blanks, label)?
            } else if entry.target.open().is_some() || entry.target.closed().is_some() {
                let destination = destinations.get(&path);
                let label = destination.map_or_else(
                    || "Delete".into(),
                    |to| format!("Rename to {}", relative(to)),
                );
                entry.target.remove(destination.cloned(), label)?
            } else {
                entry.target.change(None, Vec::new(), None)?
            };
            if let Some(saved) = change.removed_file()
                && !disk.matches_file(&path, saved)
            {
                return Err(EditError::Changed(path.display().to_string()));
            }
            Ok(change)
        })
        .collect::<Result<Vec<_>, EditError>>()?;
    Ok(CheckedEdit::new(changes)?.moving(folders))
}

/// What the edits of a file make of its text.
pub(crate) struct Edited {
    pub(crate) text: Rope,
    /// Where its blanks are, in the order in which they are filled in.
    blanks: Vec<Places>,
    /// Where the caret goes.
    pub(crate) cursor: Option<TextPoint>,
}

/// Applies the edits of `file` to `text`, and takes the caret along from
/// `cursor_before`. The edits' ranges must lie in the text, on character
/// boundaries, and must not overlap; insertions at one place keep their order.
pub(crate) fn edited(
    text: &Rope,
    file: &FileEdit,
    encoding: Encoding,
    name: &str,
    cursor_before: Option<usize>,
) -> Result<Edited, EditError> {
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
    let blanks = blanks(&ranges, &file.blanks);
    let cursor = cursor_before.map(|offset| follow_cursor(text, &ranges, offset));
    let mut after = text.clone();
    for (start, end, new_text, _) in ranges.into_iter().rev() {
        after.remove(start..end);
        after.insert(start, new_text);
    }
    if after.len() as u64 > MAX_SOURCE_BYTES {
        return Err(EditError::TooLarge(name.to_owned()));
    }
    Ok(Edited {
        cursor: cursor.map(|offset| text::point_at(&after, offset)),
        text: after,
        blanks,
    })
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

/// Where `blanks` of the edits lie in the edited text, by their numbers. The start
/// of each edit has moved by the net growth of the edits before it.
fn blanks(ranges: &[(usize, usize, &String, usize)], blanks: &[(usize, Blank)]) -> Vec<Places> {
    let mut places = BTreeMap::<_, Places>::new();
    let mut growth = 0_isize;
    for (start, end, new_text, index) in ranges {
        let start_after = (*start as isize + growth) as usize;
        for (_, Blank { number, range }) in blanks.iter().filter(|(edit, _)| edit == index) {
            let place = start_after + range.start..start_after + range.end;
            places.entry(*number).or_default().push(place);
        }
        growth += new_text.len() as isize - (end - start) as isize;
    }
    places.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn a_file_takes_a_limited_number_of_changes() {
        let insertion = TextEdit::new(Default::default(), "x".into());
        let mut file = FileEdit {
            path: "main.fake".into(),
            version: None,
            edits: vec![insertion; MAX_EDITS],
            blanks: Vec::new(),
        };
        let change = |file: &FileEdit| edited(&"y".into(), file, Encoding::default(), "", None);
        assert_eq!(change(&file).unwrap().text.len(), MAX_EDITS + 1);
        file.edits.push(file.edits[0].clone());
        assert!(matches!(change(&file), Err(EditError::TooMany)));
    }

    #[test]
    fn a_code_action_says_what_to_fill_in() {
        let edit = |line: u32, text: &str| {
            let place = json!({ "line": line, "character": 0 });
            json!({ "range": { "start": place, "end": place }, "newText": text })
        };
        let snippet = |line, text| {
            let mut edit = edit(line, text);
            edit["insertTextFormat"] = json!(2);
            edit
        };
        let answer = json!({ "documentChanges": [{
            "textDocument": { "uri": "file:///work/main.rs", "version": 3 },
            "edits": [
                snippet(2, "c => ${2:todo!()},$0\n"),
                edit(0, "// costs $1\n"),
                snippet(1, "b => ${1:todo!()}, // \\$2\n"),
            ],
        }] });
        let changes = files(serde_json::from_value(answer).unwrap()).unwrap();
        let [Operation::Edit(file)] = &changes[..] else {
            panic!("{changes:?}");
        };
        let after = edited(&"a\nb\nc\n".into(), file, Encoding::default(), "", None).unwrap();
        let text = "// costs $1\na\nb => todo!(), // $2\nb\nc => todo!(),\nc\n";
        assert_eq!(after.text, text);
        let todo = |arm: &str| {
            let start = text.find(arm).unwrap() + arm.len();
            start..start + "todo!()".len()
        };
        let end = text.rfind('\n').unwrap() - 2;
        assert_eq!(
            after.blanks.concat(),
            [todo("b => "), todo("c => "), end..end]
        );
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
