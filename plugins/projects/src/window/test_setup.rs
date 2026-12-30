//! Finds out how the window runs tests of the open projects.

use std::{path::Path, sync::Arc};

use super::{ProjectWorkspace, Session, actions};
use crate::{
    ProjectProvider,
    trial::{NO_TOOL, TestPlan, TestSetup},
};

impl ProjectWorkspace {
    /// How to run the tests of `file` with a name that contains one of `names`.
    pub fn test_plan(&self, file: &Path, names: &[String]) -> Result<TestPlan, String> {
        let state = self.state.borrow();
        let session = state.session_with(file);
        let (setup, provider) = TestSetup::of(session.ok_or("The file is in no open project")?)?;
        let unit = setup.project.unit_of(file);
        let scope = unit.ok_or("The file is in no package")?.scope_of(file);
        setup.plan(&*provider, &scope, names)
    }

    /// Runs tests of the project that the user works on in the folder `root`.
    pub(crate) fn test_setup(&self, root: &Path) -> Result<TestSetup, String> {
        let state = self.state.borrow();
        TestSetup::of(state.session_near(root).ok_or(actions::NOT_OPEN)?).map(|(setup, _)| setup)
    }
}

impl TestSetup {
    /// Runs tests of the project in `session` with its build tool.
    pub(super) fn of(session: &Session) -> Result<(Self, Arc<dyn ProjectProvider>), String> {
        let open = session.current.as_ref().ok_or("No project is open")?;
        let configured = &session.configured;
        let build = configured.active_build();
        let setup = Self {
            project: Arc::clone(&open.project),
            build: build.map(|build| configured.effective_build(build)),
            facts: configured.facts.clone(),
        };
        Ok((setup, open.provider.clone().ok_or(NO_TOOL)?))
    }
}
