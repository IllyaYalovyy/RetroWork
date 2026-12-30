//! Reads an open project again, beside its files.

use std::sync::Arc;

use retrowork_host::{
    place::Place,
    work::{Cancellation, Link, Lost, Never, Work},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Project, ProjectProvider,
    config::LogicalRoot,
    discovery::{self, ProjectPaths},
    navigation::{Shown, Tree},
    works,
};

/// What a build tool tells about a project.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Model {
    pub(crate) project: Project,
    pub(crate) paths: ProjectPaths,
    /// What the provider learned about the tools.
    #[serde(with = "retrowork_host::json")]
    pub(crate) facts: Value,
}

impl Model {
    fn read(
        place: &Place,
        provider: &dyn ProjectProvider,
        former: &Project,
        stop: &Cancellation,
    ) -> Result<Self, String> {
        let (mut project, paths) = discovery::discover(place, provider, &former.root, stop)?;
        project.name.clone_from(&former.name);
        let facts = discovery::with_tools(place, stop, |tools| {
            provider.configuration_facts(&project, tools)
        })?;
        Ok(Self {
            project,
            paths,
            facts,
        })
    }
}

/// Reads a project again.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ReadProject {
    /// The project as it was read before.
    pub(crate) project: Arc<Project>,
    /// What was known about its tools.
    #[serde(with = "retrowork_host::json")]
    pub(crate) facts: Value,
    /// Whether to ask the build tool, or only to look at the folders.
    pub(crate) discovers: bool,
    /// The files and folders that Projects shows, if they are configured.
    pub(crate) roots: Vec<LogicalRoot>,
    /// The rows that the trees have.
    pub(crate) shown: Shown,
}

/// What [`ReadProject`] found.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ProjectRead {
    /// `None` if the build tool was not asked.
    pub(crate) model: Result<Option<Model>, String>,
    /// What is known about the tools, if only that could be read.
    #[serde(with = "retrowork_host::json")]
    pub(crate) facts: Option<Value>,
    pub(crate) tree: Tree,
}

impl Work for ReadProject {
    const NAME: &'static str = "read a project";
    type Request = Never;
    type Event = Never;
    /// Fails when nothing at all could be read.
    type Answer = Result<ProjectRead, String>;

    fn run(self, place: &Place, link: &Link<Never, Never>) -> Self::Answer {
        let stop = link.over();
        let provider = works::provider_of(place, &self.project)?;
        let model = provider
            .filter(|_| self.discovers)
            .map(|provider| Model::read(place, provider.as_ref(), &self.project, stop))
            .transpose();
        let mut facts = None;
        if let (Err(_), Some(provider)) = (&model, provider)
            && !link.is_over()
        {
            let read = discovery::with_tools(place, stop, |tools| {
                provider.refresh_configuration_facts(&self.project, &self.facts, tools)
            });
            facts = read.ok();
        }
        if link.is_over() {
            return Err("reading the project was stopped".into());
        }
        let project = match &model {
            Ok(Some(model)) => &model.project,
            _ => &*self.project,
        };
        let roots = discovery::roots_of(project, provider.map(Arc::as_ref), self.roots);
        let tree = Tree::read(place.files(), &project.root, roots, &self.shown);
        Ok(ProjectRead { model, facts, tree })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}
