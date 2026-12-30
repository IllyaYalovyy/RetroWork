//! Finds out which tests run which lines. The build tool runs each test by itself
//! for that.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_platform::{Caller, CommandContext, CommandError};

use crate::{
    FindCoveringTests, Location, Project, ProjectWorkspace, Scope,
    trial::TestSetup,
    window::{State, actions, testing::find_test, views},
};

/// Which packages the tests are from that can run the code of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TestsOf {
    /// The one that the file is in.
    OwnPackage,
    /// The others, which are built with it.
    OtherPackages,
}

/// Gets the work once the files are saved.
type Ready = dyn Fn(FindCoveringTests, &mut CommandContext<'_>);

/// What a request for the tests of lines goes on with once the files are saved.
#[derive(Clone)]
pub(crate) struct Covering {
    /// A file of the unit whose lines are looked at.
    file: PathBuf,
    ready: Rc<Ready>,
}

/// The units with tests that can run the code of `file`.
pub(crate) fn units_with_tests(project: &Project, file: &Path, of: TestsOf) -> BTreeSet<String> {
    let own = project.unit_of(file).map(|unit| unit.id.clone());
    match of {
        TestsOf::OwnPackage => own.into_iter().collect(),
        TestsOf::OtherPackages => {
            let mut units = project.units_that_run(&[file.to_owned()]);
            units.retain(|unit| Some(unit) != own.as_ref());
            units
        }
    }
}

/// The open project that has `file`.
fn project_of<'a>(state: &'a State, file: &Path) -> Option<&'a Project> {
    state.session_with(file)?.project()
}

impl ProjectWorkspace {
    /// The names of the packages with tests that can run the code of `file`.
    pub fn packages_with_tests(&self, file: &Path, of: TestsOf) -> Vec<String> {
        let state = self.state.borrow();
        let Some(project) = project_of(&state, file) else {
            return Vec::new();
        };
        (units_with_tests(project, file, of).iter())
            .filter_map(|unit| Some(project.unit(unit)?.name.clone()))
            .collect()
    }

    /// Prepares to find out which tests run which lines of the package that `file`
    /// is in. The files of the project are saved first. Then `ready` gets the work
    /// that does it, with access to the services that this module has, not to those of
    /// the caller.
    pub fn find_covering_tests(
        &self,
        file: &Path,
        of: TestsOf,
        cx: &mut CommandContext<'_>,
        ready: impl Fn(FindCoveringTests, &mut CommandContext<'_>) + 'static,
    ) -> Result<(), CommandError> {
        let (root, units) = {
            let state = self.state.borrow();
            let project = project_of(&state, file)
                .ok_or_else(|| CommandError::failed("The file is in no open project"))?;
            if project.unit_of(file).is_none() {
                return Err(CommandError::failed("The file is in no package"));
            }
            let units: Vec<_> = units_with_tests(project, file, of).into_iter().collect();
            (project.root.clone(), units)
        };
        if units.is_empty() {
            return Err(CommandError::failed("No other package uses this one"));
        }
        let caller = Caller::now();
        let covering = Covering {
            file: file.to_owned(),
            ready: Rc::new(move |asked, cx| {
                let _ = caller.call_with(cx, |cx| ready(asked, cx));
            }),
        };
        self.launch_covering(&root, Scope::Units(units), covering, cx)
    }

    /// Hands over the work of a request whose files are saved. The status bar has
    /// nothing more to say then, because the one that asked tells how it goes on.
    pub(crate) fn start_covering(
        &self,
        scope: &Scope,
        covering: &Covering,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let setup = TestSetup::of(&self.state.borrow().active);
        let asked = setup
            .and_then(|(setup, provider)| setup.covering_tests(&*provider, scope, &covering.file));
        let asked = asked.map_err(CommandError::Failed)?;
        cx.shell.set_status("");
        (covering.ready)(asked, cx);
        Ok(())
    }

    /// The name of a target of the project at `root`, such as `lib core`.
    pub fn target_name(&self, root: &Path, scope: &Scope) -> String {
        let project = self.project_near(root);
        project.map_or_else(String::new, |project| Self::describe(&project, scope))
    }

    /// Opens the test `name` that the target `scope` of the project at `root` has.
    /// `opened` gets its place, unless the test is not there. The user is told that.
    pub fn open_target_test(
        &self,
        root: &Path,
        scope: &Scope,
        name: &str,
        cx: &mut CommandContext<'_>,
        opened: impl FnOnce(Location) + 'static,
    ) -> Result<(), String> {
        let missing = format!("{name} was not found in the sources");
        let project = self.project_near(root).ok_or(actions::NOT_OPEN)?;
        let Some(find) = find_test(&project, scope, name, cx.shell) else {
            return Err(missing);
        };
        let caller = Caller::now();
        let asked = cx.services.host().ask(find, move |found, cx| {
            match found.and_then(|place| place.ok_or(missing)) {
                Ok(place) => {
                    views::open_place(cx.shell, &place.file, place.point());
                    let _ = caller.call(|| opened(place));
                }
                Err(reason) => cx.shell.report_failure(reason),
            }
        });
        asked.detach();
        Ok(())
    }
}
