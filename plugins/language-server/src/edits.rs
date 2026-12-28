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
    document_session::Blank as Places,
    workspace_edit::{FileImage, Target, WorkspaceEdit as CheckedEdit},
};
use ropey::Rope;
use serde::Deserialize;
use serde_json::Value;

use crate::{
    baseline::{Concerned, Looked, Moved},
    servers::{file_name, open_session, path_of},
    snippet::{Blank, Snippet},
    text::{self, Encoding, Misplaced},
};

pub(crate) const OVERLAY_VERSION: i32 = 0;
const MAX_EDITS: usize = 10_000;
pub(crate) const MAX_PATHS: usize = 256;
pub(crate) const MAX_PREVIEW_BYTES: usize = 16 * 1024 * 1024;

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
    /// Gives a file another path, or a folder until [`one_by_one`] looked into it.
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

/// The files that no longer have their paths after `operations`.
fn gone(operations: &[Operation]) -> BTreeSet<&Path> {
    (operations.iter())
        .filter_map(|operation| match operation {
            Operation::Delete(path) | Operation::Rename(path, _) => Some(path.as_path()),
            _ => None,
        })
        .collect()
}

/// The files of `operations` that have to be read: those that are closed or go away.
pub(crate) fn concerned(shell: &Shell, operations: &[Operation]) -> Concerned {
    let gone = gone(operations);
    let paths = operations.iter().flat_map(Operation::paths).flatten();
    let moves = operations.iter().filter_map(|operation| match operation {
        Operation::Rename(from, to) => Some((from.as_path().into(), to.as_path().into())),
        _ => None,
    });
    Concerned {
        files: paths
            .filter(|path| gone.contains(path) || open_session(shell, path).is_none())
            .map(Into::into)
            .collect(),
        moves: moves.collect(),
    }
}

/// Has each file in a folder that gets another path renamed by itself, so that it can be
/// checked, shown and put back.
pub(crate) fn one_by_one(operations: Vec<Operation>, looked: &Looked) -> Vec<Operation> {
    let mut each = Vec::with_capacity(operations.len());
    for operation in operations {
        let folder = match &operation {
            Operation::Rename(from, _) => looked.folders.get(from.as_path()),
            _ => None,
        };
        let Some(moved) = folder else {
            each.push(operation);
            continue;
        };
        each.extend(moved.iter().map(|moved| {
            let Moved { from, to, .. } = moved.clone();
            if moved.is_folder {
                Operation::RenameFolder(from.into(), to.into())
            } else {
                Operation::Rename(from.into(), to.into())
            }
        }));
    }
    each
}

/// The texts of the closed files in `operations`, which must be as they were.
pub(crate) fn overlays(
    shell: &Shell,
    looked: &Looked,
    operations: &[Operation],
) -> Result<Vec<(PathBuf, Rope)>, EditError> {
    let paths = operations.iter().flat_map(Operation::paths).flatten();
    let paths: BTreeSet<_> = paths
        .filter(|path| open_session(shell, path).is_none())
        .collect();
    let mut overlays = Vec::new();
    for path in paths {
        if let Some((_, image)) = looked.closed(shell, path)?.closed() {
            overlays.push((path.to_owned(), Rope::from_str(image.text())));
        }
    }
    Ok(overlays)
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
                changes.push(Operation::Rename(
                    path(rename.old_uri)?,
                    path(rename.new_uri)?,
                ));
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
        looked: &Looked,
        synchronized: &BTreeSet<PathBuf>,
        path: &Path,
        goes_away: bool,
    ) -> Result<Self, EditError> {
        let name = file_name(path);
        // Only the text of an open document counts, unless its file goes away.
        let open = if goes_away {
            None
        } else {
            Target::of_open_document(shell, path, MAX_SOURCE_BYTES)?
        };
        let target = open.map_or_else(|| looked.target(shell, path), Ok)?;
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
                // The server must have had the text of a closed file.
                let is_known = target.closed().is_none() || synchronized.contains(path);
                if !is_known || !looked.is_unchanged(path) {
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

pub(crate) fn invalid(file: &str, reason: &'static str) -> EditError {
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
    looked: &Looked,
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
    let gone = gone(operations);
    let mut planned = BTreeMap::<PathBuf, Planned>::new();
    let mut before_bytes = 0;
    let mut at = |path: &Path| {
        if !planned.contains_key(path) {
            if planned.len() >= MAX_PATHS {
                return Err(EditError::TooMany);
            }
            let goes_away = gone.contains(path);
            let file = Planned::capture(shell, known, looked, synchronized, path, goes_away)?;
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
    let changes = planned
        .into_iter()
        .map(|(path, entry)| {
            let change = if let Some(file) = entry.file {
                let label = match file.origin {
                    Some(origin) if origin == path => None,
                    Some(origin) => Some(format!("Rename from {}", looked.name(&origin))),
                    None => Some("Create".into()),
                };
                (entry.target).change(Some(file.image), entry.blanks, label)?
            } else if entry.target.open().is_some() || entry.target.closed().is_some() {
                let destination = destinations.get(&path);
                let label = destination.map_or_else(
                    || "Delete".into(),
                    |to| format!("Rename to {}", looked.name(to)),
                );
                entry.target.remove(destination.cloned(), label)?
            } else {
                entry.target.change(None, Vec::new(), None)?
            };
            if change.removed_file().is_some() && !looked.is_unchanged(&path) {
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
}
