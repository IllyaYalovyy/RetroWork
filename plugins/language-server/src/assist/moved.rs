//! Renames files together with the code that refers to them.

use std::path::Path;

use lsp_types::{FileRename, RenameFilesParams, request::WillRenameFiles};
use retrowork_platform::{Answer, Question};

use super::*;
use crate::servers::file_uri;

pub(super) const METHOD: &str = WillRenameFiles::METHOD;

/// Renames the files and leaves the code as it is.
pub(super) type Alone = Box<dyn FnOnce(&mut CommandContext<'_>) -> Result<(), CommandError>>;

/// The parameters of the question what else changes when files get other paths.
pub(super) fn params(moves: &[(PathBuf, PathBuf)]) -> RenameFilesParams {
    let uri = |path: &Path| file_uri(path).map_or_else(String::new, |uri| uri.to_string());
    let files = moves.iter().map(|(from, to)| FileRename {
        old_uri: uri(from),
        new_uri: uri(to),
    });
    RenameFilesParams {
        files: files.collect(),
    }
}

/// The files and folders that get other paths in the answer to a rename that has
/// nothing else. A server leaves the code out when it expects to be asked for that
/// before files are renamed.
pub(super) fn only_moves(operations: &[Operation]) -> Option<Vec<(PathBuf, PathBuf)>> {
    let mut moves = Vec::<(PathBuf, PathBuf)>::new();
    for operation in operations {
        let (Operation::Rename(from, to) | Operation::RenameFolder(from, to)) = operation else {
            return None;
        };
        // What is in a folder goes along with it.
        if !moves.iter().any(|(folder, _)| from.starts_with(folder)) {
            moves.push((from.clone(), to.clone()));
        }
    }
    (!moves.is_empty()).then_some(moves)
}

impl Assist {
    /// Why the code that refers to the file or folder `path` cannot change when
    /// that gets another name.
    pub fn can_rename_file(&self, path: &Path) -> Result<(), String> {
        self.idle()?;
        self.servers.document_near(path, METHOD).map(drop)
    }

    /// Finds the code that refers to files or folders which get other paths, and
    /// shows how it changes with them. Applying that does both, and so does
    /// undoing it. `alone` renames the files without the code. It runs if there
    /// is no such code, and with the user's consent if the search fails. The
    /// first of `moves` names all of them in messages.
    pub fn rename_files(
        self: &Rc<Self>,
        moves: Vec<(PathBuf, PathBuf)>,
        alone: impl FnOnce(&mut CommandContext<'_>) -> Result<(), CommandError> + 'static,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.idle().map_err(CommandError::failed)?;
        let document = (moves.first())
            .ok_or_else(|| "There is no file to rename".to_owned())
            .and_then(|(path, _)| self.servers.document_near(path, METHOD))
            .map_err(CommandError::failed)?;
        let session = (cx.shell.document(document))
            .and_then(|document| document.provider.analysis_session())
            .ok_or_else(|| CommandError::failed(RequestError::Outdated.to_string()))?;
        let spot = Spot {
            moves: moves.into(),
            ..Spot::of(document, &session)
        };
        self.ask(Action::RenameFiles, spot, "", cx)?;
        *self.alone.borrow_mut() = Some(Box::new(alone));
        Ok(())
    }

    /// Reports why a request came to nothing. The user can still have files
    /// renamed, without the code that refers to them.
    pub(super) fn fail(
        &self,
        action: Action,
        error: &dyn std::fmt::Display,
        cx: &mut CommandContext<'_>,
    ) {
        report(cx.shell, action, error);
        if let Some(alone) = self.alone.take() {
            let question = Question {
                kind: "rename-alone",
                title: "Rename without changing code?".into(),
                detail: format!("The code that refers to it cannot be changed: {error}."),
                agree: "Rename",
                enter: Answer::Cancel,
            };
            if let Err(error) = cx.confirm_action(question, alone) {
                report(cx.shell, action, &error);
            }
        }
    }
}
