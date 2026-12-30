//! Checked changes of texts and files, shared by the tools that edit.
//!
//! A [`WorkspaceEdit`] changes all of its files and open documents, or none of
//! them. The window plans it, checks the open documents and replaces their texts.
//! What happens to files runs beside them.

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use crate::document_file::Properties;

mod capture;
mod disk;
mod journal;
#[cfg(feature = "window")]
mod plan;
mod recover;

pub use capture::{CaptureFiles, Captured, ScannedFile};
pub use journal::EditJournals;
#[cfg(feature = "window")]
pub use plan::*;

pub(crate) use disk::EditFiles;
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
