//! The text of the active editor as its language server knows it.

use std::path::PathBuf;

use retrowork_platform::{DocumentId, Shell, document_session::DocumentSession};

use crate::{LanguageServers, RequestError, window::navigation::active_session};

/// Identifies the text and the analysis that an answer belongs to. An answer
/// about another source is out of date.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Source {
    pub(crate) document: DocumentId,
    pub(crate) path: PathBuf,
    pub(crate) revision: u64,
    epoch: (u64, u64),
}

impl Source {
    /// The source in the active editor, which `method` can be asked about, or
    /// why it cannot: the text of an empty pane. `purpose` is what a source
    /// file has to be opened for.
    pub(crate) fn active(
        servers: &LanguageServers,
        shell: &Shell,
        method: &str,
        purpose: &str,
    ) -> Result<(Self, DocumentSession), String> {
        const WAITING: &str = "Waiting for language analysis…";
        let (document, session) = active_session(shell).map_err(|_| {
            let document = shell.active_document();
            match document.filter(|document| document.backing_file().is_some()) {
                Some(document) if document.provider.loaded().is_none() => WAITING.to_owned(),
                Some(_) => "This file is not analysed".into(),
                None => format!("Open a source file to see {purpose}"),
            }
        })?;
        let epoch = servers
            .analysis_epoch(document, method)
            .map_err(|error| match error {
                RequestError::NotServed => "No language server".into(),
                RequestError::Loading(_) => WAITING.into(),
                RequestError::Unsupported { .. } => {
                    format!("This language server does not provide {purpose}")
                }
                other => other.to_string(),
            })?;
        let source = Self {
            document,
            path: session.path(),
            revision: session.revision(),
            epoch,
        };
        Ok((source, session))
    }
}
