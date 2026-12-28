//! Finds out which tests run which lines. The build tool runs each test by itself
//! for that.

use std::{
    collections::BTreeSet,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_host::work::Cancellation;
use retrowork_platform::{CommandContext, CommandError, Shell};

use crate::{Location, Project, ProjectWorkspace, Scope, State, actions, trial::TestSetup, views};

/// Runs each test by itself to see which lines it runs, on the thread that calls
/// it. The error says why it ended early. What was told until then holds.
pub type CoveringJob =
    Box<dyn FnOnce(&Cancellation, &(dyn Fn(CoveringNews) + Sync)) -> Result<(), String> + Send>;

/// The lines of a source that have code, in runs and counted from zero. True means
/// that a test ran them.
pub type SourceLines = (PathBuf, Vec<(Range<usize>, bool)>);

/// What a [`CoveringJob`] tells while it works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoveringNews {
    /// What the tool does to build the tests.
    Building(String),
    /// The tests are built.
    Built {
        /// How many there are.
        tests: usize,
        /// The sources whose lines are looked at, with the text that was built.
        sources: Vec<(PathBuf, String)>,
    },
    /// One of the tests ran.
    Ran(CoveringTest),
}

/// What one test did when it ran by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoveringTest {
    /// Its name with its modules.
    pub name: String,
    /// The target that has it.
    pub scope: Scope,
    /// Whether it passed.
    pub passed: bool,
    /// What it ran of the sources, or why that is not known.
    pub lines: Result<Vec<SourceLines>, String>,
}

/// Which packages the tests are from that can run the code of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TestsOf {
    /// The one that the file is in.
    OwnPackage,
    /// The others, which are built with it.
    OtherPackages,
}

/// Gets the job once the files are saved.
type Ready = dyn Fn(CoveringJob, &mut CommandContext<'_>);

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
    /// is in. The files of the project are saved first. Then `ready` gets the job,
    /// with access to the services that this module has, not to those of the caller.
    pub fn find_covering_tests(
        &self,
        file: &Path,
        of: TestsOf,
        cx: &mut CommandContext<'_>,
        ready: impl Fn(CoveringJob, &mut CommandContext<'_>) + 'static,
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
        let covering = Covering {
            file: file.to_owned(),
            ready: Rc::new(ready),
        };
        self.launch_covering(&root, Scope::Units(units), covering, cx)
    }

    /// Hands over the job of a request whose files are saved. The status bar has
    /// nothing more to say then, because the one that asked tells what the job does.
    pub(crate) fn start_covering(
        &self,
        scope: &Scope,
        covering: &Covering,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let setup = TestSetup::of(&self.state.borrow().active);
        let job = setup.and_then(|setup| setup.covering_tests(scope, &covering.file));
        let job = job.map_err(CommandError::Failed)?;
        cx.shell.set_status("");
        (covering.ready)(job, cx);
        Ok(())
    }

    /// The name of a target of the project at `root`, such as `lib core`.
    pub fn target_name(&self, root: &Path, scope: &Scope) -> String {
        let project = self.project_near(root);
        project.map_or_else(String::new, |project| Self::describe(&project, scope))
    }

    /// Opens the test `name` that the target `scope` of the project at `root` has,
    /// and returns its place.
    pub fn open_target_test(
        &self,
        root: &Path,
        scope: &Scope,
        name: &str,
        shell: &mut Shell,
    ) -> Result<Location, String> {
        let project = self.project_near(root).ok_or(actions::NOT_OPEN)?;
        let place = (self.declared_test(&project, scope, name, shell))
            .ok_or_else(|| format!("{name} was not found in the sources"))?;
        views::open_place(shell, &place.file, place.point());
        Ok(place)
    }
}
