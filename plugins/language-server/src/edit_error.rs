//! Why an edit of a language server is refused.

use retrowork_editor::MAX_SOURCE_BYTES;

pub(crate) const MAX_EDITS: usize = 10_000;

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

pub(crate) fn invalid(file: &str, reason: &'static str) -> EditError {
    EditError::Invalid {
        file: file.to_owned(),
        reason,
    }
}
