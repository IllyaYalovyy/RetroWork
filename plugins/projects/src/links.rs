//! Checks, beside the files, whether the paths of a project still lead to the same
//! files.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use retrowork_host::{
    RawPath,
    files::Files,
    place::Place,
    work::{Cancellation, Link, Lost, Never, Work},
};
use retrowork_platform::document_file;
use serde::{Deserialize, Serialize};

use crate::{
    ProjectProvider,
    discovery::{PathBindings, ProjectPaths},
    works,
};

/// The files that are open in the editor, as far as they matter to a launch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LaunchDocuments {
    pub(crate) open_paths: Vec<PathBuf>,
    /// Those whose text the disk does not have yet.
    pub(crate) unsaved_paths: BTreeSet<PathBuf>,
}

/// Checks the paths that decide which files belong to a project.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CheckLinks {
    /// The id of the project's provider.
    pub(crate) provider: String,
    pub(crate) root: PathBuf,
    /// Paths of the project that led to files with changes in the editor, each with its
    /// file.
    pub(crate) aliases: BTreeSet<(PathBuf, PathBuf)>,
    pub(crate) paths: ProjectPaths,
    /// Paths of manifests that led to another file lately.
    pub(crate) changed: BTreeSet<PathBuf>,
    pub(crate) documents: LaunchDocuments,
}

/// What [`CheckLinks`] has found.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CheckedLinks {
    /// The paths of manifests by the files that they lead to now.
    pub(crate) resolved: PathBindings,
    /// The manifests that the project can have once all is saved. `None` if nothing
    /// limits them.
    pub(crate) eligible: Option<BTreeSet<PathBuf>>,
    /// The paths of manifests that lead elsewhere now, each with its former file.
    pub(crate) moved_manifests: BTreeMap<PathBuf, RawPath>,
    /// The first such path of a target.
    pub(crate) moved_target: Option<(PathBuf, RawPath)>,
    /// The first one of an open file.
    pub(crate) moved_alias: Option<(PathBuf, PathBuf)>,
}

impl Work for CheckLinks {
    const NAME: &'static str = "check links";
    type Request = Never;
    type Event = Never;
    type Answer = Result<CheckedLinks, String>;

    fn run(self, place: &Place, link: &Link<Never, Never>) -> Self::Answer {
        let provider = works::provider(place, &self.provider)?;
        let checked = self.check(place.files(), provider.as_ref(), link.over())?;
        if link.is_over() {
            return Err("the check of the workspace paths was stopped".into());
        }
        Ok(checked)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(format!("cannot check the workspace paths: {lost}"))
    }
}

impl CheckLinks {
    fn check(
        &self,
        files: &Files,
        provider: &dyn ProjectProvider,
        stop: &Cancellation,
    ) -> Result<CheckedLinks, String> {
        let eligible = self.eligible(files, provider, stop)?;
        let leads_to = |path: &Path| files.canonicalize(path).ok();
        // Nobody reads what is found after the end.
        let goes_on = || !stop.is_cancelled();
        let mut resolved = PathBindings::new();
        let mut moved_manifests = BTreeMap::new();
        for (backing, path) in bindings(&self.paths.manifests).take_while(|_| goes_on()) {
            let current = leads_to(path);
            if current.as_deref() != Some(&**backing) {
                moved_manifests.insert(path.clone(), backing.clone());
            }
            if let Some(current) = current {
                (resolved.entry(current.into()).or_default()).insert(path.clone());
            }
        }
        let known: BTreeSet<_> = self.paths.manifests.values().flatten().collect();
        let others = self.changed.iter().chain(eligible.iter().flatten());
        for path in others.take_while(|_| goes_on()) {
            if !known.contains(path)
                && let Some(current) = leads_to(path)
            {
                (resolved.entry(current.into()).or_default()).insert(path.clone());
            }
        }
        let moved_target = bindings(&self.paths.targets)
            .take_while(|_| goes_on())
            .find(|(backing, path)| document_file::identity(files, path) != ***backing)
            .map(|(backing, path)| (path.clone(), backing.clone()));
        let moved_alias = (self.aliases.iter())
            .take_while(|_| goes_on())
            .find(|(alias, backing)| {
                !moved_manifests.contains_key(alias) && leads_to(alias).as_ref() != Some(backing)
            })
            .cloned();
        Ok(CheckedLinks {
            resolved,
            eligible,
            moved_manifests,
            moved_target,
            moved_alias,
        })
    }

    /// The manifests that the project can have once all is saved. The saved root may be
    /// invalid, or name members that the editor is about to replace.
    fn eligible(
        &self,
        files: &Files,
        provider: &dyn ProjectProvider,
        stop: &Cancellation,
    ) -> Result<Option<BTreeSet<PathBuf>>, String> {
        let LaunchDocuments {
            open_paths,
            unsaved_paths,
        } = &self.documents;
        if unsaved_paths.is_empty() && self.aliases.is_empty() {
            return Ok(None);
        }
        if let Some(manifest) = provider.workspace_manifest(&self.root)
            && (unsaved_paths.contains(&manifest)
                || unsaved_paths.contains(&document_file::identity(files, &manifest)))
        {
            return Ok(Some(BTreeSet::from([manifest])));
        }
        provider.manifest_candidates(files, &self.root, open_paths, unsaved_paths, stop)
    }
}

/// Each path with the file that it is bound to.
fn bindings(paths: &PathBindings) -> impl Iterator<Item = (&RawPath, &PathBuf)> {
    (paths.iter()).flat_map(|(backing, paths)| paths.iter().map(move |path| (backing, path)))
}
