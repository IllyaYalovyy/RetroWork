//! Finds the folders below a project that have Cargo packages of their own.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::ErrorKind,
    ops::ControlFlow,
    path::{Path, PathBuf},
};

use retrowork_host::{
    RawPath,
    files::Files,
    place::Place,
    work::{Cancellation, Lost, Question},
};
use serde::{Deserialize, Serialize};

use super::watch::{MAX_FOLDERS, WatchPaths};
use crate::{Project, discovery::ProjectPaths};

/// Whether each folder that was looked at has a package. Of others it is not known.
pub(crate) type CargoBoundaries = BTreeMap<RawPath, bool>;

fn is_cargo_boundary(files: &Files, folder: &Path) -> bool {
    // An unreadable manifest is a boundary until its ownership can be confirmed.
    match files.metadata(&folder.join("Cargo.toml")) {
        Ok(found) => found.is_file(),
        Err(error) => error.kind() != ErrorKind::NotFound,
    }
}

/// Looks at the folders of a project, as many as are watched.
pub(crate) fn cargo_package_boundaries(
    files: &Files,
    project: &Project,
    paths: &ProjectPaths,
    stop: &Cancellation,
) -> CargoBoundaries {
    let watched = WatchPaths::new(project, paths, None, &serde_json::Value::Null);
    let mut boundaries = CargoBoundaries::new();
    watched.folders(files, MAX_FOLDERS, &BTreeSet::new(), |folder, _| {
        if stop.is_cancelled() {
            return ControlFlow::Break(());
        }
        boundaries.insert(folder.into(), is_cargo_boundary(files, folder));
        ControlFlow::Continue(true)
    });
    boundaries
}

/// Looks at these folders.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindBoundaries(pub(super) BTreeSet<PathBuf>);

impl Question for FindBoundaries {
    const NAME: &'static str = "find Cargo packages";
    type Answer = Result<CargoBoundaries, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let look = |folder: PathBuf| {
            let is_boundary = is_cargo_boundary(place.files(), &folder);
            (folder.into(), is_boundary)
        };
        Ok(self.0.into_iter().map(look).collect())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}
