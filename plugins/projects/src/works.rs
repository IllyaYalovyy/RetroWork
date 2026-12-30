//! What Projects does beside the files of a project.

use std::sync::Arc;

use retrowork_host::{place::Place, work::Works};

use crate::{
    FindCoveringTests, Project, ProjectProvider,
    configurations::{KeepLocal, ReadLocal},
    dependencies::FindManifests,
    discovery::OpenFolder,
    files::{Delete, FindDestination, FindModule, MakeFolder},
    git,
    languages::FindTest,
    links::CheckLinks,
    navigation::{ReadFolder, ReadFolders},
    refresh::{boundaries::FindBoundaries, read::ReadProject, watch::WatchProject},
    run::{RunTool, ShowDocumentation},
    terminal::{FindTerminalCommand, OpenTerminal},
};

/// The provider of projects that have no build tool.
pub(crate) const FILES_ONLY: &str = "projects.files";

/// Lets everything that runs beside the files of a project use this provider.
///
/// A module that registers a provider with the
/// [`ProjectRegistry`](crate::ProjectRegistry) has to share the same one among its
/// [works](retrowork_platform::Module::works).
pub fn share_provider(works: &mut Works, provider: Arc<dyn ProjectProvider>) {
    works.share(provider);
}

/// Adds all that a place has to know for Projects.
pub(crate) fn add_to(works: &mut Works) {
    works
        .add::<OpenFolder>()
        .add::<ReadProject>()
        .add::<WatchProject>()
        .add::<FindBoundaries>()
        .add::<ReadFolder>()
        .add::<ReadFolders>()
        .add::<ReadLocal>()
        .add::<KeepLocal>()
        .add::<CheckLinks>()
        .add::<MakeFolder>()
        .add::<FindDestination>()
        .add::<FindModule>()
        .add::<Delete>()
        .add::<RunTool>()
        .add::<ShowDocumentation>()
        .add::<FindManifests>()
        .add::<FindTest>()
        .add::<FindCoveringTests>()
        .add::<FindTerminalCommand>()
        .add::<OpenTerminal>();
    git::add_to(works);
}

/// The provider with this id.
pub(crate) fn provider<'a>(
    place: &'a Place,
    id: &str,
) -> Result<&'a Arc<dyn ProjectProvider>, String> {
    (place.shared::<Arc<dyn ProjectProvider>>())
        .find(|provider| provider.id() == id)
        .ok_or_else(|| format!("the project provider `{id}` is not installed"))
}

/// The provider of a project, unless it has none.
pub(crate) fn provider_of<'a>(
    place: &'a Place,
    project: &Project,
) -> Result<Option<&'a Arc<dyn ProjectProvider>>, String> {
    if project.provider == FILES_ONLY {
        return Ok(None);
    }
    provider(place, &project.provider).map(Some)
}
