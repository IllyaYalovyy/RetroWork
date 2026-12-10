//! Search results, and whether they still mean what the server meant.
//!
//! A result keeps the server's position until the text it counts in is
//! known. For an open file, navigation records its revision and whether the
//! server knew that text when the request was sent. For a closed file, a
//! worker reads the digest after the reply, before the results are shown.
//! The worker resolves file paths to document identities so links match the
//! documents already showing their targets.

use std::path::{Path, PathBuf};

use lsp_types::Position;
use retrowork_editor::DOCUMENT_SOURCE;
use retrowork_platform::{
    DocumentId, Shell, TextPoint, ViewContent, document_file, document_session::DocumentSession,
};
use ropey::Rope;

use crate::text::{self, Encoding};

/// A place a result points to.
#[derive(Clone, Debug)]
pub(crate) struct Found {
    /// The displayed name: a symbol, caller or callee named by the server,
    /// or the searched word for other results. Nested symbols are indented.
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) file: PathBuf,
    /// The server's position, counted in the text the server had.
    pub(crate) position: Position,
    pub(crate) encoding: Encoding,
    pub(crate) seen: Seen,
}

/// What text can be used to interpret a result's position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Seen {
    /// Not open; the server read it from disk. Holds the digest of the text
    /// on disk, read right after the answer arrived, or `None` until it is
    /// read and if it cannot be.
    Closed(Option<String>),
    /// A saved source digest from an analyzer that normalizes CRLF to LF.
    Normalized(String),
    /// Open with this revision, which the server knew or which had no
    /// unsaved edits.
    Open(DocumentId, u64),
    /// Open with unsaved edits that the server did not have.
    Unknown,
}

impl Found {
    /// Whether the editor shows the file as the server saw it: the open
    /// document is the one that was open, unchanged; or the file was closed
    /// and still is, or is open without edits. Whether a closed file's text
    /// is still the one the server read is checked by [`Self::matches`] once
    /// the file is loaded.
    pub(crate) fn is_current(&self, shell: &Shell) -> bool {
        match (open_session(shell, &self.file), &self.seen) {
            (_, Seen::Unknown) | (None, Seen::Open(..)) => false,
            (None, Seen::Closed(_) | Seen::Normalized(_)) => true,
            (Some((id, session)), Seen::Open(seen, revision)) => {
                (id, session.revision()) == (*seen, *revision)
            }
            (Some((_, session)), Seen::Closed(_) | Seen::Normalized(_)) => !session.status().dirty,
        }
    }

    /// Whether `text` is the text the server read a closed file with.
    pub(crate) fn matches(&self, text: &Rope) -> bool {
        match &self.seen {
            Seen::Closed(Some(seen)) => *seen == document_file::digest(text),
            Seen::Normalized(seen) => *seen == normalized_digest(text),
            _ => false,
        }
    }

    /// The place in the open text of the file, if the editor shows the file
    /// as the server saw it.
    pub(crate) fn point(&self, shell: &Shell) -> Option<TextPoint> {
        if !self.is_current(shell) {
            return None;
        }
        let (_, session) = open_session(shell, &self.file)?;
        Some(self.point_in(&session.text()))
    }

    pub(crate) fn point_in(&self, text: &Rope) -> TextPoint {
        text::point(Some(text), self.position, self.encoding)
    }

    /// The file, relative to `base` when it is inside, and the place, or
    /// only its line while the column cannot be counted.
    pub(crate) fn location(&self, shell: &Shell, base: &Path) -> String {
        let file = self.file.strip_prefix(base).unwrap_or(&self.file).display();
        match self.point(shell) {
            Some(point) => format!("{file}:{point}"),
            None => format!("{file}:{}", self.position.line + 1),
        }
    }
}

pub(crate) fn normalized_digest(text: &Rope) -> String {
    if text.chunks().any(|chunk| chunk.contains('\r')) {
        let normalized = text.to_string().replace("\r\n", "\n");
        document_file::digest(&Rope::from_str(&normalized))
    } else {
        document_file::digest(text)
    }
}

/// The deepest folder that holds `start` and the files of all results, so
/// that listed paths keep only the parts that tell them apart.
pub(crate) fn common_folder(start: &Path, found: &[Found]) -> PathBuf {
    let mut base = start.to_path_buf();
    for found in found {
        while !found.file.starts_with(&base) && base.pop() {}
    }
    base
}

/// A file as an open document has loaded it.
pub(crate) struct Loaded {
    id: DocumentId,
    pub(crate) text: Rope,
    /// The source session's revision, if the source has a session.
    revision: Option<u64>,
}

impl Loaded {
    /// The document showing `file`, once it has loaded the text: the
    /// session's text or the static text the provider displays.
    pub(crate) fn find(shell: &Shell, file: &Path) -> Option<Self> {
        let from_session = |id, session: DocumentSession| Self {
            id,
            text: session.text(),
            revision: Some(session.revision()),
        };
        if let Some((id, session)) = open_session(shell, file) {
            return Some(from_session(id, session));
        }
        let resource = file.display().to_string();
        let document = (shell.documents().iter()).find(|document| {
            document.kind.as_str() == DOCUMENT_SOURCE && document.resource == resource
        })?;
        let content = document.provider.content(shell);
        // Rendering can install a completed read before its callback arrives.
        if let Some(session) = document.provider.analysis_session() {
            return Some(from_session(document.id, session));
        }
        match content {
            ViewContent::Source(source) if source.editing.is_none() && !source.text.is_empty() => {
                Some(Self {
                    id: document.id,
                    text: Rope::from_str(&source.text),
                    revision: None,
                })
            }
            _ => None,
        }
    }

    /// Whether the same document still shows `file` with the same text: it
    /// was not closed, saved under another name or edited since.
    pub(crate) fn is_current(&self, shell: &Shell, file: &Path) -> bool {
        Self::find(shell, file).is_some_and(|now| {
            now.id == self.id
                && match (now.revision, self.revision) {
                    (Some(now), Some(then)) => now == then,
                    (None, None) => now.text == self.text,
                    _ => false,
                }
        })
    }
}

/// The last part of `path`, for messages.
pub(crate) fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The open document whose editing session shows `file`.
pub(crate) fn open_session(shell: &Shell, file: &Path) -> Option<(DocumentId, DocumentSession)> {
    shell.documents().iter().find_map(|document| {
        let session = document.provider.analysis_session()?;
        (session.backing_path().as_deref() == Some(file)).then_some((document.id, session))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_paths_keep_the_parts_that_tell_them_apart() {
        let found = |file: &str| Found {
            name: String::new(),
            kind: String::new(),
            file: PathBuf::from(file),
            position: Position::new(0, 0),
            encoding: Encoding::Utf16,
            seen: Seen::Unknown,
        };
        let results = [
            found("/work/app/src/main.rs"),
            found("/work/greeter/src/lib.rs"),
        ];
        assert_eq!(
            common_folder(Path::new("/work/app"), &results),
            Path::new("/work")
        );
        assert_eq!(
            common_folder(Path::new("/work/app"), &results[..1]),
            Path::new("/work/app")
        );
    }
}
