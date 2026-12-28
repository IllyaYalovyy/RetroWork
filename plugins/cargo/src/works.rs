//! What Cargo support does beside the files of a project.

use std::{path::PathBuf, sync::Arc, time::Duration};

use retrowork_host::{
    place::Place,
    task::{self, Captured},
    work::{Lost, Question, Works},
};
use retrowork_projects::share_provider;
use serde::{Deserialize, Serialize};

use crate::{CargoProvider, cache_roots, cargo_home, creation};

/// Adds all that a place has to know for Cargo.
pub(crate) fn add_to(works: &mut Works) {
    share_provider(works, Arc::new(CargoProvider));
    works.add::<FindCaches>().add::<NewPackage>();
}

/// Finds the folders in which Cargo keeps the sources of dependencies.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindCaches;

impl Question for FindCaches {
    const NAME: &'static str = "find the caches of Cargo";
    type Answer = Vec<PathBuf>;

    fn answer(self, place: &Place) -> Vec<PathBuf> {
        cargo_home(|name| std::env::var_os(name))
            .filter(|home| home.is_absolute())
            .map_or_else(Vec::new, |home| cache_roots(place.files(), &home).into())
    }

    fn lost(_: Lost) -> Vec<PathBuf> {
        Vec::new()
    }
}

/// Lets Cargo make a package in a folder that does not exist yet.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct NewPackage {
    /// The folder for the new one.
    pub(crate) parent: PathBuf,
    pub(crate) name: String,
    pub(crate) is_library: bool,
}

impl Question for NewPackage {
    const NAME: &'static str = "make a Cargo package";
    /// What Cargo printed, or why it did not run.
    type Answer = Result<Captured, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        creation::create(place.files(), &self, |spec| {
            task::capture(place, spec, 64 * 1024, Duration::from_secs(60))
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}
