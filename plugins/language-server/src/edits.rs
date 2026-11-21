//! Text edits from a server, applied to open documents all at once or not
//! at all.
//!
//! A server describes an edit against the text it had when it was asked:
//! files, and for each the edits and often the version of the text they are
//! for. [`plan`] checks every file against what the server is known to have
//! had ([`Known`]) and computes every new text. Only a complete plan can be
//! applied, so one bad file leaves all documents untouched. Applying records
//! what each document was, so [`Applied::undo`] can take the whole change
//! back, again all or nothing.

use std::{collections::HashSet, path::PathBuf};

use lsp_types::{DocumentChangeOperation, DocumentChanges, OneOf, TextEdit, WorkspaceEdit};
use retrowork_editor::MAX_SOURCE_BYTES;
use retrowork_platform::{DocumentId, Shell, TextPoint, document_session::DocumentSession};
use ropey::Rope;

use crate::{
    found::{file_name, open_session},
    servers::path_of,
    text::{self, Encoding, Misplaced},
};

/// Most text edits accepted in one answer.
pub(crate) const MAX_EDITS: usize = 10_000;

/// Why an edit was not applied. Nothing has changed when one is returned.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum EditError {
    /// The edit creates, renames or deletes files, or names something that
    /// is not a file.
    #[error("the edit {0}, which is not supported")]
    Unsupported(&'static str),
    #[error("the edit has more than {MAX_EDITS} changes")]
    TooMany,
    /// Files are changed only through open documents, where undo works.
    #[error("open these files first: {}", .0.join(", "))]
    NotOpen(Vec<String>),
    /// The document is not the one, or does not have the text, that the
    /// server answered about.
    #[error("{0} changed after the language server was asked")]
    Changed(String),
    #[error("the edit is for version {wanted} of {file}, which is not the version the server had")]
    Version { file: String, wanted: i32 },
    /// An open document with unsaved edits that the server was not sent.
    #[error("{0} has unsaved changes that the language server does not have")]
    Unsynced(String),
    #[error("the edit of {file} is invalid: {reason}")]
    Invalid { file: String, reason: &'static str },
    #[error("the edit makes {0} larger than {MAX_SOURCE_BYTES} bytes")]
    TooLarge(String),
}

/// The edits for one file.
#[derive(Clone, Debug)]
pub(crate) struct FileEdit {
    pub(crate) path: PathBuf,
    /// The version of the text the edits are for, if the server said.
    pub(crate) version: Option<i32>,
    pub(crate) edits: Vec<TextEdit>,
    /// The index of the edit after whose text the cursor goes, for an edit
    /// that inserts something the user chose, such as a completion.
    pub(crate) cursor_after: Option<usize>,
}

/// A document whose current text the server had.
#[derive(Clone, Debug)]
pub(crate) struct KnownDocument {
    pub(crate) document: DocumentId,
    pub(crate) path: PathBuf,
    pub(crate) revision: u64,
    /// The version the server counted; `None` if it read the text from disk.
    pub(crate) version: Option<i32>,
}

/// The documents whose text the server had when it was asked.
#[derive(Clone, Debug, Default)]
pub(crate) struct Known(pub(crate) Vec<KnownDocument>);

/// The files of an edit, sorted by path. Fails for edits that change
/// anything but the text of files.
pub(crate) fn files(edit: WorkspaceEdit) -> Result<Vec<FileEdit>, EditError> {
    let file = |uri, version, edits| {
        Ok(FileEdit {
            path: path_of(&uri).ok_or(EditError::Unsupported(
                "changes something that is not a file",
            ))?,
            version,
            edits,
            cursor_after: None,
        })
    };
    let mut files = Vec::new();
    let mut add = |edit: lsp_types::TextDocumentEdit| {
        let edits = (edit.edits.into_iter())
            .map(|edit| match edit {
                OneOf::Left(edit) => edit,
                OneOf::Right(annotated) => annotated.text_edit,
            })
            .collect();
        files.push(file(
            edit.text_document.uri,
            edit.text_document.version,
            edits,
        ));
    };
    match edit.document_changes {
        Some(DocumentChanges::Edits(edits)) => edits.into_iter().for_each(&mut add),
        Some(DocumentChanges::Operations(operations)) => {
            for operation in operations {
                match operation {
                    DocumentChangeOperation::Edit(edit) => add(edit),
                    DocumentChangeOperation::Op(_) => {
                        return Err(EditError::Unsupported("creates, renames or deletes files"));
                    }
                }
            }
        }
        None => {
            for (uri, edits) in edit.changes.unwrap_or_default() {
                files.push(file(uri, None, edits));
            }
        }
    }
    let mut files = files.into_iter().collect::<Result<Vec<_>, _>>()?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// One document's change, ready to apply.
struct Planned {
    path: PathBuf,
    document: DocumentId,
    session: DocumentSession,
    revision: u64,
    before: Rope,
    after: Rope,
    /// Where the cursor goes in `after`, if the edit says.
    cursor: Option<TextPoint>,
}

/// Changes that passed every check, for the documents whose text differs
/// afterwards. Applying them cannot fail.
pub(crate) struct Plan(Vec<Planned>);

/// Checks `files` against the open documents and computes the new texts.
/// Every file must be an open document with an editing session that has the
/// text, and in the version, that the server had; its edits must lie in the
/// text without overlapping, and there may be at most [`MAX_EDITS`] of them
/// in all. All problems of the first failing check are found before anything
/// changes.
pub(crate) fn plan(
    shell: &Shell,
    known: &Known,
    encoding: Encoding,
    files: &[FileEdit],
) -> Result<Plan, EditError> {
    if files.iter().map(|file| file.edits.len()).sum::<usize>() > MAX_EDITS {
        return Err(EditError::TooMany);
    }
    let mut seen = HashSet::new();
    if let Some(twice) = files.iter().find(|file| !seen.insert(&file.path)) {
        return Err(EditError::Invalid {
            file: file_name(&twice.path),
            reason: "it names the file twice",
        });
    }
    let closed: Vec<String> = (files.iter())
        .filter(|file| open_session(shell, &file.path).is_none())
        .map(|file| file_name(&file.path))
        .collect();
    if !closed.is_empty() {
        return Err(EditError::NotOpen(closed));
    }
    let mut planned = (files.iter())
        .map(|file| plan_file(shell, known, encoding, file))
        .collect::<Result<Vec<_>, _>>()?;
    // Documents the edit leaves as they are need no undo record.
    planned.retain(|planned| planned.after != planned.before);
    Ok(Plan(planned))
}

fn plan_file(
    shell: &Shell,
    known: &Known,
    encoding: Encoding,
    file: &FileEdit,
) -> Result<Planned, EditError> {
    let name = file_name(&file.path);
    let (document, session) =
        open_session(shell, &file.path).ok_or_else(|| EditError::NotOpen(vec![name.clone()]))?;
    let entry =
        (known.0.iter()).find(|known| known.document == document && known.path == file.path);
    let Some(at) = entry.filter(|known| known.revision == session.revision()) else {
        return Err(if entry.is_none() && session.status().dirty {
            EditError::Unsynced(name)
        } else {
            EditError::Changed(name)
        });
    };
    if let Some(wanted) = file.version.filter(|wanted| Some(*wanted) != at.version) {
        return Err(EditError::Version { file: name, wanted });
    }
    let before = session.text();
    let (after, cursor) = edited(&before, file, encoding, &name)?;
    Ok(Planned {
        path: file.path.clone(),
        document,
        revision: at.revision,
        session,
        before,
        after,
        cursor,
    })
}

/// `text` with the edits of `file` applied, and where the cursor goes. The
/// edits' ranges must lie in the text, on character boundaries, and must not
/// overlap; insertions at one place keep their order.
fn edited(
    text: &Rope,
    file: &FileEdit,
    encoding: Encoding,
    name: &str,
) -> Result<(Rope, Option<TextPoint>), EditError> {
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
    let cursor = cursor_offset(&ranges, file.cursor_after);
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

/// Where the end of the edit numbered `wanted` lies in the edited text: its
/// start moved by the net growth of the edits before it, plus its new text.
fn cursor_offset(
    sorted: &[(usize, usize, &String, usize)],
    wanted: Option<usize>,
) -> Option<usize> {
    let position = sorted
        .iter()
        .position(|(.., index)| Some(*index) == wanted)?;
    let growth: isize = (sorted[..position].iter())
        .map(|(start, end, new_text, _)| new_text.len() as isize - (end - start) as isize)
        .sum();
    let (start, _, new_text, _) = sorted[position];
    Some((start as isize + growth) as usize + new_text.len())
}

impl Plan {
    /// How many documents change.
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    /// Puts the new texts in the documents' sessions, which the editor then
    /// shows as one undoable step each, and remembers how to take them back.
    pub(crate) fn apply(self) -> Applied {
        let changes = (self.0.into_iter())
            .map(|planned| {
                planned
                    .session
                    .replace(planned.revision, planned.after, planned.cursor)
                    .expect("a checked plan applies in the turn that checked it");
                Change {
                    revision: planned.session.revision(),
                    path: planned.path,
                    document: planned.document,
                    session: planned.session,
                    before: planned.before,
                }
            })
            .collect();
        Applied(changes)
    }
}

/// What one document was before an edit.
struct Change {
    path: PathBuf,
    document: DocumentId,
    session: DocumentSession,
    /// The session's revision right after the edit.
    revision: u64,
    before: Rope,
}

/// An applied edit, which can be taken back while nothing else has changed
/// the documents it touched.
pub(crate) struct Applied(Vec<Change>);

impl Applied {
    /// Restores the text every document had before the edit. Does nothing
    /// and says which file is to blame if one was closed, saved under
    /// another name or edited since.
    pub(crate) fn undo(&self, shell: &Shell) -> Result<usize, String> {
        for change in &self.0 {
            let current = shell
                .document(change.document)
                .and_then(|document| document.provider.session());
            let unchanged = current.is_some_and(|session| {
                session == change.session
                    && session.revision() == change.revision
                    && session.path() == change.path
            });
            if !unchanged {
                return Err(format!(
                    "{} changed after the edit",
                    file_name(&change.path)
                ));
            }
        }
        for change in &self.0 {
            change
                .session
                .replace(change.revision, change.before.clone(), None)
                .expect("a checked undo applies in the turn that checked it");
        }
        Ok(self.0.len())
    }
}
