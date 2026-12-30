//! Finds the folders that servers are started for.
//!
//! This is done beside the files. The window keeps what was found while a document needs it.

use std::path::{Path, PathBuf};

use retrowork_host::{
    RawPath,
    files::Files,
    place::Place,
    task::ProcessSpec,
    work::{Cancellation, Link, Lost, Never, Question, Work, Works},
};
use serde::{Deserialize, Serialize};

/// Resolves the folder of a file to the workspace that it is part of, with the lookup that
/// [`ServerSpec::workspace_command`](crate::ServerSpec::workspace_command) chose, if there
/// is one.
pub type WorkspaceRoot =
    fn(&Place, &Path, Option<ProcessSpec>, &Cancellation) -> Result<ResolvedWorkspace, String>;

/// How to find the folder that the server for a file is started for.
#[derive(Clone, Copy, Debug)]
pub struct ServerRoots {
    /// The folder that a file belongs to, such as the nearest one with a manifest. `None`
    /// means that the server does not handle the file.
    pub folder: fn(&Files, &Path) -> Option<PathBuf>,
    /// Resolves such a folder to the shared workspace root. Servers with this resolver
    /// follow the open roots supplied by the adapter. Without it the folder is the root.
    pub workspace: Option<WorkspaceRoot>,
}

/// The [`ServerRoots`] of the server with this name.
struct Shared {
    server: String,
    roots: ServerRoots,
}

/// Lets the works of this module find the folders of the server that is registered as
/// `server`. Its [`ServerSpec`](crate::ServerSpec) has the same `roots`.
pub fn share_roots(works: &mut Works, server: &str, roots: ServerRoots) {
    works.share(Shared {
        server: server.to_owned(),
        roots,
    });
}

fn roots_of<'a>(place: &'a Place, server: &str) -> Option<&'a ServerRoots> {
    (place.shared::<Shared>())
        .find(|shared| shared.server == server)
        .map(|shared| &shared.roots)
}

/// Finds the folder that each file belongs to, for the server with the name before it.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindFolders(pub(crate) Vec<(String, RawPath)>);

impl Question for FindFolders {
    const NAME: &'static str = "find the folders of sources";
    /// One for each file, in their order.
    type Answer = Result<Vec<Option<RawPath>>, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let Self(files) = self;
        (files.into_iter())
            .map(|(server, file)| {
                let roots = roots_of(place, &server)
                    .ok_or_else(|| format!("{server} has not shared how to find them"))?;
                Ok((roots.folder)(place.files(), &file).map(RawPath::from))
            })
            .collect()
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Resolves a folder to the workspace that it is part of.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ResolveWorkspace {
    pub(crate) server: String,
    pub(crate) folder: RawPath,
    pub(crate) command: Option<ProcessSpec>,
}

impl Work for ResolveWorkspace {
    const NAME: &'static str = "resolve a workspace";
    type Request = Never;
    type Event = Never;
    type Answer = Result<ResolvedWorkspace, String>;

    fn run(self, place: &Place, link: &Link<Never, Never>) -> Self::Answer {
        let resolve = (roots_of(place, &self.server))
            .and_then(|roots| roots.workspace)
            .ok_or_else(|| format!("{} has not shared how to resolve it", self.server))?;
        resolve(place, &self.folder, self.command, link.over())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// The folder that a language server owns, and how to start it there.
#[derive(Debug, Serialize, Deserialize)]
pub struct ResolvedWorkspace {
    /// Canonical workspace folder.
    pub root: PathBuf,
    /// A launch for standalone use, or a selection error to show on the server.
    pub process: Option<Result<ProcessSpec, String>>,
}

impl From<PathBuf> for ResolvedWorkspace {
    fn from(root: PathBuf) -> Self {
        Self {
            root,
            process: None,
        }
    }
}
