//! Writes the text of an open document.

use std::path::PathBuf;

use retrowork_host::files::Files;
use serde::{Deserialize, Serialize};

use super::{Baseline, Destination};

/// Why a document could not be saved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveError {
    /// The reason for display.
    pub message: String,
    /// The required path that leads to another file by now, when that is the reason.
    pub changed_alias: Option<PathBuf>,
}

impl From<String> for SaveError {
    fn from(message: String) -> Self {
        Self {
            message,
            changed_alias: None,
        }
    }
}

/// Writes the text of a document. This is the part of a save that runs beside the
/// files.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SaveFile {
    pub(crate) file: Baseline,
    pub(crate) destination: Option<Destination>,
    pub(crate) aliases: Vec<PathBuf>,
    pub(crate) text: String,
}

impl SaveFile {
    /// Writes the text and describes the file that has it now. The result is for
    /// [`PendingSave::finish`](crate::document_session::PendingSave::finish).
    pub fn write(self, files: &Files) -> Result<Baseline, SaveError> {
        let Self {
            mut file,
            destination,
            aliases,
            text,
        } = self;
        let is_elsewhere = |alias: &PathBuf| {
            !(files.canonicalize(alias)).is_ok_and(|target| target == file.path())
        };
        if let Some(alias) = aliases.into_iter().find(is_elsewhere) {
            return Err(SaveError {
                message: format!(
                    "{} no longer points to this file. Reopen the workspace path and retry",
                    alias.display()
                ),
                changed_alias: Some(alias),
            });
        }
        match &destination {
            Some(Destination::New(path)) => file.save_as(files, path, &text),
            Some(Destination::Existing(target)) => file.overwrite(files, target, &text),
            None => file.save(files, &text),
        }
        .map_err(|error| SaveError::from(error.to_string()))?;
        Ok(file)
    }
}
