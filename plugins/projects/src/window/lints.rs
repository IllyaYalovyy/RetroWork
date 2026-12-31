//! Lets a module look at code more closely than the checks that fill Problems.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, Contributed, host::Host,
};

use crate::{Findings, Project, ProjectWorkspace};

/// What the tools of a language have against a file, or `None` if they cannot tell, because
/// its package does not compile or leaves the file out. Fails if they could not run.
pub type Linted = Result<Option<Findings>, String>;

/// Gets what the tools found.
pub type LintEnd = Box<dyn FnOnce(Linted, &mut CommandContext<'_>)>;

/// A project and the tools for it.
type ProjectLints = (Arc<Project>, Contributed<Rc<dyn Lints>>);

/// Has the tools of a language look at code with all that they can find, also what is
/// switched off in the project. That is too much to list, but it tells whether a remark
/// says what a tool finds anyway.
pub trait Lints {
    /// Whether the tools can and may look at `file` of `project`, or what the user has to do
    /// for that.
    fn check(&self, project: &Project, file: &Path) -> Result<(), String>;

    /// Looks at the package that has `file`, as it is on disk. `then` runs with the services
    /// of the module that `asking` belongs to.
    fn look(
        &self,
        project: Arc<Project>,
        file: PathBuf,
        asking: &Host,
        then: LintEnd,
    ) -> Result<(), String>;
}

impl ProjectWorkspace {
    /// Adds the tools of a language.
    pub fn register_lints(
        &self,
        cx: &mut ActivationContext<'_>,
        lints: Rc<dyn Lints>,
    ) -> Result<(), ActivationError> {
        let key = format!("lints:{}", cx.module());
        self.lints.register(cx, &key, lints)
    }

    /// The project of `file` and the tools for it, or what the user has to do to have them.
    fn lints_for(&self, file: &Path) -> Result<ProjectLints, String> {
        let project = (self.root_of(file)).and_then(|root| self.project_near(&root));
        let project = project.ok_or("the file is in no open project. Open its folder.")?;
        let mut reason = format!("no tool knows projects such as {}.", project.name);
        for lints in self.lints.values() {
            match (lints.call(|it| it.check(&project, file)))
                .unwrap_or_else(|it| Err(it.to_string()))
            {
                Ok(()) => return Ok((project, lints)),
                Err(why) => reason = why,
            }
        }
        Err(reason)
    }

    /// Whether [`Self::lint`] can look at `file`, or what the user has to do for that.
    pub fn can_lint(&self, file: &Path) -> Result<(), String> {
        self.lints_for(file).map(drop)
    }

    /// Has the tools of its language look at `file` as it is on disk, with all that they can
    /// find. This takes a while, and `then` gets the result. It runs with the services of the
    /// module that `asking` belongs to.
    pub fn lint(&self, file: &Path, asking: &Host, then: LintEnd) -> Result<(), String> {
        let (project, lints) = self.lints_for(file)?;
        (lints.call(|it| it.look(project, file.to_owned(), asking, then)))
            .unwrap_or_else(|failure| Err(failure.to_string()))
    }
}
