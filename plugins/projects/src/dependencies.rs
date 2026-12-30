//! Looks at the manifests that an action on a dependency changes.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use retrowork_host::{
    place::Place,
    work::{Lost, Question},
};
use retrowork_platform::document_file::{FileIdentity, file_identity, identity};
use serde::{Deserialize, Serialize};

/// Asks for the files of a dependency command.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindManifests {
    /// Those that it may replace.
    pub(crate) writes: Vec<PathBuf>,
    /// Other manifests of the workspace, which it may read.
    pub(crate) reads: BTreeSet<PathBuf>,
}

impl Question for FindManifests {
    const NAME: &'static str = "find the files of a dependency command";
    type Answer = Result<ManifestFiles, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let files = place.files();
        let known = |path: PathBuf| {
            let file = file_identity(files, &path);
            (path, file)
        };
        let writes = self.writes.iter().map(|path| identity(files, path));
        Ok(ManifestFiles {
            writes: writes.map(known).collect(),
            reads: self.reads.into_iter().map(known).collect(),
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// The files of a dependency command by their paths without links, with what tells them
/// from others that are there later.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ManifestFiles {
    pub(crate) writes: BTreeMap<PathBuf, Option<FileIdentity>>,
    pub(crate) reads: BTreeMap<PathBuf, Option<FileIdentity>>,
}
