//! The text of the active editor as its language server knows it.

use std::path::PathBuf;

use retrowork_platform::{DocumentId, Shell, document_session::DocumentSession};

use crate::{LanguageServers, RequestError, navigation::active_session};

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
        const UNSERVED: &str = "No language server";
        let (document, session) = active_session(shell).map_err(|_| {
            if shell.active_document().is_some() {
                UNSERVED.to_owned()
            } else {
                format!("Open a source file to see {purpose}")
            }
        })?;
        let epoch = servers
            .analysis_epoch(document, method)
            .map_err(|error| match error {
                RequestError::NotServed => UNSERVED.into(),
                RequestError::Loading(_) => "Waiting for language analysis…".into(),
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
