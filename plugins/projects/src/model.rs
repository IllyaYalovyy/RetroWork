//! What a project provider describes and how it is asked to act.
//!
//! A build-tool provider turns a directory into
//! a [`Project`], plans the standard actions as tool invocations, and reads
//! the tool's output. It never runs anything itself: the Projects module runs
//! what the provider plans, with the platform's task runner, so every provider
//! gets the same streaming, bounds, cancellation and state reporting.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

pub use crate::configurations::{BuildConfiguration, SettingField, SettingKind};

use retrowork_host::{
    files::Files,
    place::Place,
    task::{Captured, OutputLine, ProcessSpec},
    work::Cancellation,
};
use retrowork_platform::{TextLine, TextPoint};
use serde::{Deserialize, Serialize};

/// A project as its build tool reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// Id of the provider that discovered it, e.g. `cargo`.
    pub provider: String,
    /// Display name of the project.
    pub name: String,
    /// Directory paths in diagnostics are relative to.
    pub root: PathBuf,
    /// Buildable parts of the project.
    pub units: Vec<Unit>,
    /// Extra workspace information when the provider reports package dependencies.
    pub workspace: Option<WorkspaceDetails>,
}

/// Package membership and dependency information from the build tool.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceDetails {
    /// Build tool package IDs, keyed by the stable unit IDs used in configurations.
    pub package_ids: BTreeMap<String, String>,
    /// Features of each unit that are on in the resolved graph, which are its
    /// default ones and those that other units ask for.
    pub enabled_features: BTreeMap<String, BTreeSet<String>>,
    /// Units selected by default for workspace actions.
    pub default_members: BTreeSet<String>,
    /// Immediate dependencies of each workspace unit.
    pub members: BTreeMap<String, Vec<PackageDependency>>,
    /// Immediate dependencies of packages in the resolved graph, by opaque ID.
    pub graph: BTreeMap<String, Vec<PackageDependency>>,
    /// Canonical directories and package names outside workspace membership.
    pub source_roots: BTreeMap<PathBuf, String>,
    /// Canonical dependency caches, known even without a resolved graph.
    pub cache_roots: BTreeSet<PathBuf>,
    /// Canonical library files reached through links outside a dependency directory.
    pub linked_sources: BTreeSet<PathBuf>,
    /// The folder in which the build tool keeps what it builds.
    pub build_folder: PathBuf,
    /// Cargo may report library examples, which cannot be run as executables.
    pub non_executable_examples: BTreeSet<(String, String)>,
    /// Why only declared dependencies are available.
    pub warning: Option<String>,
}

/// One edge in the package dependency graph.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PackageDependency {
    /// Declared alias or package name.
    pub name: String,
    /// The resolved version, or the declared requirement when resolution failed.
    pub version: String,
    /// Source kind and location.
    pub source: String,
    /// Resolved or requested features.
    pub features: Vec<String>,
    /// Normal, dev or build, with a platform condition when present.
    pub kind: String,
    /// Resolved package identity. Unresolved declarations cannot be expanded.
    pub package: Option<String>,
    /// Main library source, when Cargo has a local copy.
    pub file: Option<PathBuf>,
}

impl Project {
    /// Rejects ambiguous or missing identities before a session becomes visible.
    pub fn validate(&self, provider: &str) -> Result<(), String> {
        if self.provider != provider {
            return Err("discovered project belongs to a different provider".into());
        }
        let mut units = std::collections::BTreeSet::new();
        for unit in &self.units {
            if unit.id.is_empty() || !units.insert(&unit.id) {
                return Err("duplicate or empty project unit ID".into());
            }
            let mut targets = std::collections::BTreeSet::new();
            for target in &unit.targets {
                if target.id.is_empty() || !targets.insert(&target.id) {
                    return Err("duplicate or empty project target ID".into());
                }
            }
        }
        Ok(())
    }

    /// The unit with id `id`.
    pub fn unit(&self, id: &str) -> Option<&Unit> {
        self.units.iter().find(|unit| unit.id == id)
    }

    pub(crate) fn contains_scope(&self, scope: &Scope) -> bool {
        match scope {
            Scope::Project => true,
            Scope::Unit(_) | Scope::Units(_) => {
                (scope.units().iter()).all(|unit| self.unit(unit).is_some())
            }
            Scope::Target { unit, target } => self
                .unit(unit)
                .is_some_and(|unit| unit.targets.iter().any(|candidate| &candidate.id == target)),
        }
    }

    /// The unit whose folder holds `file`. A unit can be inside of another one.
    pub fn unit_of(&self, file: &Path) -> Option<&Unit> {
        (self.units.iter())
            .filter_map(|unit| Some((unit.manifest.parent()?, unit)))
            .filter(|(folder, _)| file.starts_with(folder))
            .max_by_key(|(folder, _)| folder.components().count())
            .map(|(_, unit)| unit)
    }

    /// The units that need each unit, and whether only their tests do.
    fn users(&self) -> BTreeMap<&str, Vec<(&str, bool)>> {
        let mut users: BTreeMap<_, Vec<_>> = BTreeMap::new();
        let Some(details) = &self.workspace else {
            return users;
        };
        let units: BTreeMap<_, _> = (details.package_ids.iter())
            .map(|(unit, package)| (package, unit))
            .collect();
        for (user, needed) in &details.members {
            for dependency in needed {
                let unit = match &dependency.package {
                    Some(package) => units.get(package).copied(),
                    None => Some(&dependency.name),
                };
                if let Some(unit) = unit {
                    let only_tests = dependency.kind.starts_with("dev");
                    let entry = users.entry(unit.as_str()).or_default();
                    entry.push((user.as_str(), only_tests));
                }
            }
        }
        users
    }

    /// How many units are below each unit, one built on the other. What only
    /// tests need does not count.
    pub fn levels(&self) -> BTreeMap<String, usize> {
        let users = self.users();
        let mut levels = BTreeMap::<&str, usize>::new();
        // A chain has at most all units.
        for _ in &self.units {
            for (unit, users) in &users {
                let above = levels.get(unit).map_or(1, |level| level + 1);
                for (user, _) in users.iter().filter(|(_, only_tests)| !only_tests) {
                    let level = levels.entry(*user).or_default();
                    *level = above.max(*level);
                }
            }
        }
        (levels.into_iter())
            .map(|(unit, level)| (unit.to_owned(), level))
            .collect()
    }

    /// The units whose tests can run the code in `files`: those that hold one
    /// of the files, and those that are built with such a unit. The tests of a
    /// unit, and what only they need, do not get into other units.
    pub(crate) fn units_that_run(&self, files: &[PathBuf]) -> BTreeSet<String> {
        let users = self.users();
        let (mut built, mut tested) = (BTreeSet::new(), BTreeSet::new());
        let mut next = Vec::new();
        for file in files {
            match self.unit_of(file) {
                Some(unit) if unit.only_tests_need(file) => {
                    tested.insert(unit.id.as_str());
                }
                Some(unit) => next.push(unit.id.as_str()),
                None => {}
            }
        }
        while let Some(unit) = next.pop() {
            if !built.insert(unit) {
                continue;
            }
            for &(user, only_tests) in users.get(unit).into_iter().flatten() {
                if only_tests {
                    tested.insert(user);
                } else {
                    next.push(user);
                }
            }
        }
        (built.union(&tested)).map(ToString::to_string).collect()
    }
}

/// A buildable part of a project: a Cargo package, a Maven module, a Go module.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unit {
    /// Stable within the project; what the provider uses to select the unit.
    pub id: String,
    /// Name of the unit, as its build tool spells it.
    pub name: String,
    /// Version when the build tool declares one.
    pub version: Option<String>,
    /// Path of the unit's build manifest.
    pub manifest: PathBuf,
    /// Targets the unit produces.
    pub targets: Vec<Target>,
    /// The features the unit declares, sorted, including `default` when it
    /// declares one; actions may enable them.
    pub features: Vec<String>,
}

impl Unit {
    /// The targets that `file` can be a part of, as the folders tell: the one
    /// whose main file it is, or else those whose main file is nearest above it.
    pub fn targets_with(&self, file: &Path) -> Vec<&Target> {
        let nearness = |target: &Target| {
            let main = target.source.as_deref()?;
            let folder = main.parent().filter(|folder| file.starts_with(folder))?;
            Some((main == file, folder.components().count()))
        };
        let nearest = (self.targets.iter()).filter_map(nearness).max();
        (self.targets.iter())
            .filter(|target| nearest.is_some() && nearness(target) == nearest)
            .collect()
    }

    /// Whether `file` is only built into tests, examples or benchmarks.
    pub fn only_tests_need(&self, file: &Path) -> bool {
        let targets = self.targets_with(file);
        let for_tests = |target: &&Target| {
            matches!(
                target.kind,
                TargetKind::Test | TargetKind::Example | TargetKind::Benchmark
            )
        };
        !targets.is_empty() && targets.iter().all(for_tests)
    }

    /// What has the tests in `file`: a target, or the whole unit if several
    /// targets can have the file.
    pub(crate) fn scope_of(&self, file: &Path) -> Scope {
        match self.targets_with(file)[..] {
            [target] => Scope::Target {
                unit: self.id.clone(),
                target: target.id.clone(),
            },
            _ => Scope::Unit(self.id.clone()),
        }
    }
}

/// Something a unit produces.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    /// Provider-owned identity, independent of the displayed name or kind label.
    pub id: String,
    /// Name of the target, as its build tool spells it.
    pub name: String,
    /// What kind of artifact it is.
    pub kind: TargetKind,
    /// The main source file, opened when the target is activated.
    pub source: Option<PathBuf>,
}

impl Target {
    /// The kind and name that rows and messages show.
    pub(crate) fn label(&self) -> String {
        format!("{} {}", self.kind.label(), self.name)
    }
}

/// What kind of artifact a target is.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum TargetKind {
    /// A library other targets link against.
    Library,
    /// A program that can be run.
    Binary,
    /// Tests built into a harness.
    Test,
    /// A runnable example.
    Example,
    /// A benchmark.
    Benchmark,
    /// A script that runs before the unit builds.
    BuildScript,
    /// A kind the provider knows but the workbench has no name for.
    Other(String),
}

impl TargetKind {
    /// Short name shown next to the target, e.g. `bin`.
    pub fn label(&self) -> &str {
        match self {
            TargetKind::Library => "lib",
            TargetKind::Binary => "bin",
            TargetKind::Test => "test",
            TargetKind::Example => "example",
            TargetKind::Benchmark => "bench",
            TargetKind::BuildScript => "build script",
            TargetKind::Other(name) => name,
        }
    }
}

/// A validated provider action, including shared IDE actions.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ActionId(Cow<'static, str>);
impl ActionId {
    /// The shared build action.
    pub const BUILD: Self = Self(Cow::Borrowed("build"));
    /// The shared run action.
    pub const RUN: Self = Self(Cow::Borrowed("run"));
    /// Builds one executable for a debugger.
    pub const DEBUG: Self = Self(Cow::Borrowed("cargo.debug"));
    /// Builds the program that has one test, for a debugger.
    pub const DEBUG_TEST: Self = Self(Cow::Borrowed("debug-test"));
    /// The shared test action.
    pub const TEST: Self = Self(Cow::Borrowed("test"));
    /// Runs tests and publishes source coverage supplied by Cargo.
    pub const COVERAGE: Self = Self(Cow::Borrowed("cargo.coverage"));
    /// Validates an action name supplied by a provider or command.
    pub fn new(id: &str) -> Result<Self, retrowork_platform::IdError> {
        retrowork_platform::CommandId::new(id)?;
        Ok(Self(Cow::Owned(id.to_owned())))
    }
    /// Whether this action builds an executable for a debugger.
    pub fn is_debug(&self) -> bool {
        *self == Self::DEBUG || *self == Self::DEBUG_TEST
    }

    /// The stable name passed between project commands and their provider.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A provider-declared action shown through the shared project command infrastructure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActionDefinition {
    /// Id passed to the provider; also the command suffix.
    pub id: &'static str,
    /// Name shown in menus and buttons.
    pub title: &'static str,
}

/// Shared action names; providers explicitly declare the ones they support.
pub const STANDARD_ACTIONS: &[ActionDefinition] = &[
    ActionDefinition {
        id: "build",
        title: "Build",
    },
    ActionDefinition {
        id: "run",
        title: "Run",
    },
    ActionDefinition {
        id: "test",
        title: "Test",
    },
];

/// What an action applies to, from the selection in the project tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    /// The whole project.
    Project,
    /// One unit, by id.
    Unit(String),
    /// Several units, by id.
    Units(Vec<String>),
    /// One target of a unit.
    Target {
        /// Id of the unit that owns the target.
        unit: String,
        /// Id of the target within the unit.
        target: String,
    },
}

impl Scope {
    /// The ids of the units it names: none for the whole project.
    pub fn units(&self) -> &[String] {
        match self {
            Self::Project => &[],
            Self::Unit(unit) | Self::Target { unit, .. } => std::slice::from_ref(unit),
            Self::Units(units) => units,
        }
    }
}

/// What a planned action runs with besides the project.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    /// The action being planned.
    pub action: &'a ActionId,
    /// The part of the project it applies to.
    pub scope: &'a Scope,
    /// Program arguments for Run, test harness arguments for Test.
    pub arguments: &'a [String],
    /// The build configuration in effect; `None` for projects without any.
    pub build: Option<&'a BuildConfiguration>,
    /// Where the launched program runs; the project root when `None`.
    pub working_directory: Option<&'a Path>,
    /// Whether Run is for a terminal: the tool writes nothing of its own, and is
    /// found in [`ProjectProvider::terminal_environment`].
    pub in_terminal: bool,
    /// What [`ProjectProvider::configuration_facts`] read when the project
    /// opened.
    pub facts: &'a serde_json::Value,
}

pub use retrowork_platform::{DiagnosticDetails, Fix, FixPart, RelatedInformation, Severity};

/// A place in a source file; line and column count from 1.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Location {
    /// File the place is in.
    #[serde(with = "retrowork_host::raw_path")]
    pub file: PathBuf,
    /// 1-based line.
    pub line: usize,
    /// 1-based column.
    pub column: usize,
}

impl Location {
    /// The line and the column.
    pub(crate) fn point(&self) -> TextPoint {
        TextPoint::new(self.line, self.column)
    }
}

/// A problem a tool reported.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Diagnostic {
    /// How serious the problem is.
    pub severity: Severity,
    /// Short text of the problem.
    pub message: String,
    /// Where it is; `None` when the tool named no place.
    pub location: Option<Location>,
    /// Where its text ends, if the tool said so.
    pub end: Option<TextPoint>,
    /// The rest of the tool's report, shown beside the list of problems.
    pub details: Arc<DiagnosticDetails>,
}

/// What the tools of a language have against a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Findings {
    /// The file as the tools read it. The editor can have another text by now.
    pub text: String,
    /// What they found in it. The places are those in `text`.
    pub diagnostics: Vec<Diagnostic>,
}

/// What one line of tool output means.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Interpretation {
    /// Text to show in the build output.
    Line(TextLine),
    /// A problem to list in the Problems view.
    Diagnostic(Diagnostic),
    /// A step of a test run, listed in the Test Results view.
    Test(TestEvent),
}

/// How one test ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TestOutcome {
    /// The test succeeded.
    Passed,
    /// The test failed.
    Failed,
    /// The test was skipped.
    Ignored,
}

/// Result counts of one test suite.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestCounts {
    /// Tests that passed.
    pub passed: usize,
    /// Tests that failed.
    pub failed: usize,
    /// Tests that were ignored.
    pub ignored: usize,
}

/// One step of a test run.
///
/// Events after [`TestEvent::Suite`] belong to that suite. The provider has already told
/// what the tool says from what a test printed, so each event counts as it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TestEvent {
    /// A suite, such as one program with tests, starts.
    Suite {
        /// Name of the suite, such as the one of the target.
        name: String,
        /// More about it, such as the file of its tests; empty for nothing.
        detail: String,
        /// What runs only this suite, when the provider can name that.
        scope: Option<Scope>,
    },
    /// The suite announced how many tests it runs.
    Planned(usize),
    /// A test started; its result follows later.
    Started(String),
    /// A test finished. Some tools name the test's place with its result.
    Finished {
        /// Name of the test.
        name: String,
        /// How it ended.
        outcome: TestOutcome,
        /// The test's place, when the tool names it.
        location: Option<Location>,
    },
    /// A test that has started or finished printed something. The same lines are also
    /// told as [`Interpretation::Line`].
    Output {
        /// Name of the test.
        test: String,
        /// What it printed, after what earlier events have.
        lines: Vec<TextLine>,
    },
    /// Why a test failed, as far as the tool tells. The first place and the first reason
    /// of a test count.
    Failure {
        /// Name of the test.
        test: String,
        /// Where it failed.
        location: Option<Location>,
        /// What was wrong, in one line.
        reason: Option<String>,
    },
    /// The counts the suite reported itself, which the listed results must match,
    /// and how long it took, when the tool tells.
    Summary(TestCounts, Option<Duration>),
    /// Every suite of the run is over, although tests failed.
    AllRan,
}

/// Source scope resolved by a language adapter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceRunnable {
    /// A program, or a test as the build configuration has it, with its display label.
    Item(String),
    /// An exact source test with the features that it needs.
    Test(String, Vec<String>),
    /// A fully qualified test module in a resolved target.
    TestModule(String),
}

/// What debugs one test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DebugTest {
    /// The target to build with [`ActionId::DEBUG_TEST`]. Its program has the test.
    pub scope: Scope,
    /// What makes that program run only the test.
    pub arguments: Vec<String>,
}

/// Reads what one run of a tool prints. It may remember earlier lines, so that it knows
/// what a line belongs to.
pub trait OutputReader {
    /// What the next line means. This can be several items, such as a diagnostic and the
    /// lines that render it, and also something about lines before it.
    fn read(&mut self, line: &OutputLine) -> Vec<Interpretation>;

    /// What is still to be said when the tool has ended.
    fn finish(&mut self) -> Vec<Interpretation> {
        Vec::new()
    }
}

/// For tools whose lines mean something each by itself.
impl<F: FnMut(&OutputLine) -> Vec<Interpretation>> OutputReader for F {
    fn read(&mut self, line: &OutputLine) -> Vec<Interpretation> {
        self(line)
    }
}

/// What a provider may use of the place where the files of a project are.
pub struct Tools<'a> {
    files: &'a Files,
    query: &'a mut dyn FnMut(&ProcessSpec) -> Result<Captured, String>,
}

impl<'a> Tools<'a> {
    /// Lets a provider look at `files`, and run programs for a short output with
    /// `query`, which bounds that output and the time.
    pub fn new(
        files: &'a Files,
        query: &'a mut dyn FnMut(&ProcessSpec) -> Result<Captured, String>,
    ) -> Self {
        Self { files, query }
    }

    /// The files beside which the provider runs.
    pub fn files(&self) -> &'a Files {
        self.files
    }

    /// Runs a program to its end and returns what it printed.
    pub fn query(&mut self, spec: &ProcessSpec) -> Result<Captured, String> {
        (self.query)(spec)
    }
}

/// Knows one kind of project.
///
/// The window has an instance, and the place where the files are has one, too. Only
/// the second one is given files and [`Tools`]. Everything else must be pure: it
/// describes tool invocations and reads tool output, but does not start processes,
/// look at files, touch the UI or keep state.
pub trait ProjectProvider: Send + Sync {
    /// Stable id, e.g. `cargo`.
    fn id(&self) -> &'static str;

    /// Name shown to users, e.g. `Cargo`.
    fn name(&self) -> &'static str;

    /// Actions this provider supports; custom IDs must start with the provider ID and a dot.
    fn actions(&self) -> &'static [ActionDefinition];

    /// Whether to offer a custom action in the Projects tree context menu.
    fn action_in_project_context(&self, _action: &ActionId) -> bool {
        false
    }

    /// Optional keyboard binding for a provider's own action.
    fn action_shortcut(&self, _action: &ActionId) -> Option<&'static str> {
        None
    }

    /// Whether a custom action should go through the ordinary save-before-build flow.
    fn reads_sources(&self, _action: &ActionId) -> bool {
        false
    }

    /// Whether `directory` looks like a project of this kind. Must be cheap:
    /// it only looks at files.
    fn detect(&self, files: &Files, directory: &Path) -> bool;

    /// Whether Open Folder can use this provider without creating
    /// shared metadata when a folder has none.
    fn opens_without_configuration(&self) -> bool {
        false
    }

    /// Whether writing this file can change project discovery.
    fn affects_discovery(&self, _path: &Path) -> bool {
        false
    }

    /// Additional files that can change the discovered workspace or toolchain.
    fn discovery_inputs(&self, _project: &Project) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Supplies toolchain variables for an interactive shell from project facts.
    /// An entry with no value removes that variable from the shell environment.
    /// This never reads the active build or run configuration.
    fn terminal_environment(
        &self,
        _root: &Path,
        _facts: &serde_json::Value,
    ) -> Result<BTreeMap<&'static str, Option<std::ffi::OsString>>, String> {
        Ok(BTreeMap::new())
    }

    /// The workspace-level manifest, including for workspaces without a root unit.
    fn workspace_manifest(&self, _root: &Path) -> Option<PathBuf> {
        None
    }

    /// Reads saved workspace membership to find manifests eligible before discovery.
    /// Returns no membership for an unreadable root so the user can still correct it
    /// in the editor. Errors stop launch preparation.
    fn manifest_candidates(
        &self,
        _files: &Files,
        _root: &Path,
        _open_paths: &[PathBuf],
        _unsaved_paths: &std::collections::BTreeSet<PathBuf>,
        _cancellation: &Cancellation,
    ) -> Result<Option<std::collections::BTreeSet<PathBuf>>, String> {
        Ok(None)
    }

    /// The tool invocation that describes the project in `directory`.
    fn discovery(&self, directory: &Path) -> ProcessSpec;

    /// Prepares discovery, with questions to the tool if needed.
    fn prepare_discovery(
        &self,
        directory: &Path,
        _tools: &mut Tools<'_>,
    ) -> Result<ProcessSpec, String> {
        Ok(self.discovery(directory))
    }

    /// Adds optional details with the selected tool.
    fn enrich_discovery(
        &self,
        _project: &mut Project,
        _invocation: ProcessSpec,
        _tools: &mut Tools<'_>,
    ) {
    }

    /// Adds diagnostic lines when opening a project fails during discovery.
    fn describe_discovery_failure(
        &self,
        _directory: &Path,
        reason: String,
        _tools: &mut Tools<'_>,
    ) -> String {
        reason
    }

    /// Reads what the discovery invocation printed. Errors are shown to the
    /// user as the reason the project could not be opened.
    fn parse_discovery(
        &self,
        files: &Files,
        directory: &Path,
        output: &Captured,
    ) -> Result<Project, String>;

    /// Suggests logical files and directories relative to the project root. Missing paths are omitted.
    fn logical_roots(&self, project: &Project) -> Vec<crate::config::LogicalRoot> {
        crate::config::conventional_roots(project)
    }

    /// Checks support without constructing a process or performing I/O.
    fn availability(
        &self,
        project: &Project,
        action: &ActionId,
        scope: &Scope,
    ) -> Result<(), String>;

    /// The tool invocation for `request`. Errors explain why the action
    /// does not apply, e.g. running a library. Called only when executing;
    /// validate the request again before planning. The Projects module adds
    /// the environment of the configurations in effect to the result.
    fn plan(&self, project: &Project, request: &Request<'_>) -> Result<ProcessSpec, String>;

    /// Plans `request` for tests that need `features` besides those of the build
    /// configuration.
    fn plan_source_test(
        &self,
        project: &Project,
        request: &Request<'_>,
        features: &[String],
    ) -> Result<ProcessSpec, String> {
        if !features.is_empty() {
            return Err(format!("{} cannot use source test features", self.name()));
        }
        self.plan(project, request)
    }

    /// Makes the private output of a coverage invocation, and has `spec` write there.
    /// What this returns reads it after a successful end. Dropping that discards the
    /// output.
    fn prepare_coverage(
        &self,
        _files: &Files,
        _project: &Project,
        _build: Option<&BuildConfiguration>,
        _spec: &mut ProcessSpec,
    ) -> Result<crate::CoverageRead, String> {
        Err("the provider does not export coverage".into())
    }

    /// Runs each test by itself to see which lines it runs, and tells that meanwhile.
    /// Tests that probably run the file itself should be the first. The error says why
    /// it ended early. What was told until then holds.
    fn covering_tests(
        &self,
        _place: &Place,
        _asked: &crate::FindCoveringTests,
        _stop: &Cancellation,
        _tell: &(dyn Fn(crate::CoveringNews) + Sync),
    ) -> Result<(), String> {
        Err(format!(
            "{} cannot tell which tests run a line",
            self.name()
        ))
    }

    /// Reads the output of a planned invocation. Each process gets a reader of its own.
    fn output_reader<'a>(
        &'a self,
        files: &'a Files,
        project: &'a Project,
    ) -> Box<dyn OutputReader + 'a>;

    /// Records dependency lists identified in a successful compilation's tool output.
    fn collect_dependency_files(
        &self,
        _project: &Project,
        _line: &OutputLine,
        _files: &mut crate::DependencyFiles,
    ) {
    }

    /// Whether a test run prints records on stdout that may exceed the ordinary line
    /// limit. The provider bounds any rendered text.
    fn tests_print_records(&self) -> bool {
        false
    }

    /// Splits the name of a test into what contains it, such as its module, and its own
    /// name, which a list shows first.
    fn split_test_name<'a>(&self, name: &'a str) -> (&'a str, &'a str) {
        ("", name)
    }

    /// What debugs the test that a run or the source calls `test`. `scope` is that of its
    /// suite, if the provider named one. The error says why it cannot be debugged.
    fn debug_test(&self, _scope: Option<&Scope>, _test: &str) -> Result<DebugTest, String> {
        Err(format!("{} cannot debug single tests", self.name()))
    }

    /// Whether this action can report a documentation index in stdout records.
    fn produces_documentation(&self, _action: &ActionId) -> bool {
        false
    }

    /// Reads a generated documentation index for the requested selection.
    fn documentation_index(
        &self,
        _project: &Project,
        _scope: &Scope,
        _line: &OutputLine,
    ) -> Option<PathBuf> {
        None
    }

    /// Reads the executable for a debug build from a tool output line.
    fn debug_artifact(
        &self,
        _action: &ActionId,
        _project: &Project,
        _scope: &Scope,
        _line: &OutputLine,
    ) -> Option<PathBuf> {
        None
    }

    /// Lists the tests of the target that `spec` runs, with the same configuration.
    fn plan_test_module(&self, _spec: &ProcessSpec) -> Result<ProcessSpec, String> {
        Err("this provider cannot run a test module".into())
    }

    /// The name of the test that a line of such a listing has.
    fn listed_test<'a>(&self, _line: &'a OutputLine) -> Option<&'a str> {
        None
    }

    /// Whether the test that a run or a listing calls `test` is in `module`, which is
    /// written as in the sources, or in a module of it.
    fn is_test_in_module(&self, _module: &str, _test: &str) -> bool {
        false
    }

    /// Builds complete argument lists that run only the given names in the
    /// resolved target. Each invocation must respect the tool's argument limits. A
    /// coverage run has to get along with one.
    fn plan_exact_test_batches(
        &self,
        _spec: &ProcessSpec,
        _tests: &[String],
    ) -> Result<VecDeque<Vec<String>>, String> {
        Err("this provider cannot batch exact tests".into())
    }

    /// Test harness arguments that run only the tests named `tests`, from
    /// the arguments of an earlier test run, for a rerun planned on `scope`.
    /// The names come from that run's [`TestEvent`]s. Errors say why the
    /// tool cannot select them; by default no tool can.
    fn select_tests(
        &self,
        _arguments: &[String],
        _scope: &Scope,
        _tests: &[String],
    ) -> Result<Vec<String>, String> {
        Err(format!("{} cannot run single tests", self.name()))
    }

    /// Combines configured harness options with an exact source test selection.
    /// Returns a reason if the options prevent a trustworthy test result.
    fn source_test_arguments(
        &self,
        _configured: &[String],
        _scope: &Scope,
        _runnable: &[String],
    ) -> Result<Vec<String>, String> {
        Err(format!(
            "{} cannot configure source test arguments",
            self.name()
        ))
    }

    /// The build configurations a project starts with. Providers without
    /// build settings return none, and their projects have no build
    /// configurations.
    fn default_build_configurations(&self, _project: &Project) -> Vec<BuildConfiguration> {
        Vec::new()
    }

    /// Values that build settings are checked against, such as the profiles
    /// and target platforms the tool accepts. Called after
    /// [`Self::parse_discovery`]. Errors fail the discovery.
    fn configuration_facts(
        &self,
        _project: &Project,
        _tools: &mut Tools<'_>,
    ) -> Result<serde_json::Value, String> {
        Ok(serde_json::Value::Null)
    }

    /// Refreshes tool facts after discovery fails, preserving the previous project model.
    fn refresh_configuration_facts(
        &self,
        _project: &Project,
        previous: &serde_json::Value,
        _tools: &mut Tools<'_>,
    ) -> Result<serde_json::Value, String> {
        Ok(previous.clone())
    }

    /// Files outside the project model that can invalidate provider facts.
    fn configuration_inputs(&self, _facts: &serde_json::Value) -> Vec<PathBuf> {
        Vec::new()
    }

    /// The command that a person would type for `spec`, which this provider
    /// planned: without a launcher, its variables and the options that only
    /// serve the IDE.
    fn typed(&self, spec: &ProcessSpec) -> ProcessSpec {
        spec.clone()
    }

    /// Read-only details and recovery guidance for the project health view.
    fn project_details(&self, _facts: &serde_json::Value) -> Vec<String> {
        Vec::new()
    }

    /// The provider-owned settings of a build configuration, as the
    /// configuration dialog edits them.
    fn build_settings(&self, _project: &Project, _facts: &serde_json::Value) -> Vec<SettingField> {
        Vec::new()
    }

    /// Checks the provider-owned settings of `configuration` against the
    /// project and `facts`. Errors give the reason without the
    /// configuration's name. By default no settings are accepted.
    fn check_build_configuration(
        &self,
        _project: &Project,
        _facts: &serde_json::Value,
        configuration: &BuildConfiguration,
    ) -> Result<(), String> {
        match configuration.settings.keys().next() {
            Some(key) => Err(format!("{} has no build setting `{key}`", self.name())),
            None => Ok(()),
        }
    }
}

/// An open project as other modules see it: where it is and what it generates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenProject {
    /// Display name of the project.
    pub name: String,
    /// Canonical project directory.
    pub root: PathBuf,
    /// Paths relative to `root` that the project declares as generated.
    pub generated: Vec<PathBuf>,
    /// Nested directories belonging to dependencies outside the workspace.
    pub dependencies: Vec<PathBuf>,
}

impl OpenProject {
    /// Whether a path relative to the project is at or under a generated root.
    pub fn is_generated(&self, relative: &Path) -> bool {
        crate::navigation::under_generated_root(&self.generated, relative)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::covering::{TestsOf, units_with_tests};

    #[test]
    fn identities_are_unambiguous_and_actions_are_extensible() {
        let target = Target {
            id: "opaque".into(),
            name: "label".into(),
            kind: TargetKind::Other("rule".into()),
            source: None,
        };
        let unit = Unit {
            id: "unit".into(),
            name: "label".into(),
            version: None,
            manifest: "build".into(),
            targets: vec![target],
            features: Vec::new(),
        };
        let mut project = Project {
            workspace: None,
            provider: "custom".into(),
            name: "project".into(),
            root: "/work".into(),
            units: vec![unit],
        };
        assert!(project.validate("custom").is_ok());
        assert!(project.validate("other").is_err());
        let duplicate = project.units[0].targets[0].clone();
        project.units[0].targets.push(duplicate);
        assert!(project.validate("custom").is_err());
        project.units[0].targets.pop();
        project.units.push(project.units[0].clone());
        assert!(project.validate("custom").is_err());
        assert_eq!(
            ActionId::new("custom.check").unwrap().as_str(),
            "custom.check"
        );
        assert!(ActionId::new("bad action").is_err());
    }

    #[test]
    fn code_is_run_by_the_tests_of_its_unit_and_of_the_units_built_with_it() {
        let target = |name: &str, kind, source: &str| Target {
            id: source.into(),
            name: source.into(),
            kind,
            source: Some(format!("/work/{name}/{source}").into()),
        };
        let unit = |name: &str| Unit {
            id: name.into(),
            name: name.into(),
            version: None,
            manifest: format!("/work/{name}/build").into(),
            targets: vec![
                target(name, TargetKind::Library, "src/lib.rs"),
                target(name, TargetKind::Test, "tests/it.rs"),
                target(name, TargetKind::BuildScript, "build.rs"),
            ],
            features: Vec::new(),
        };
        // `app` is built with `core`, and `tool` with `checks`. The tests of
        // `checks` need `core`. The folder of `extra` is inside of `core`.
        let needs = |user: &str, unit: &str, kind: &str| {
            let needed = PackageDependency {
                name: unit.into(),
                version: String::new(),
                source: String::new(),
                features: Vec::new(),
                kind: kind.into(),
                package: Some(format!("{unit} 1.0")),
                file: None,
            };
            (user.to_owned(), vec![needed])
        };
        let names = ["app", "checks", "core", "core/extra", "tool"];
        let project = Project {
            provider: "custom".into(),
            name: "project".into(),
            root: "/work".into(),
            units: names.map(unit).into(),
            workspace: Some(WorkspaceDetails {
                package_ids: names
                    .map(|name| (name.into(), format!("{name} 1.0")))
                    .into(),
                members: [
                    needs("app", "core", "normal (unix)"),
                    needs("checks", "core", "dev"),
                    needs("tool", "checks", "build"),
                ]
                .into(),
                ..WorkspaceDetails::default()
            }),
        };
        let tested = |file: &str| {
            let units = project.units_that_run(&[file.into()]);
            units.into_iter().collect::<Vec<_>>().join(" ")
        };
        assert_eq!(tested("/work/core/src/lib.rs"), "app checks core");
        assert_eq!(tested("/work/core/build"), "app checks core");
        assert_eq!(tested("/work/core/tests/common/mod.rs"), "core");
        assert_eq!(tested("/work/checks/src/lib.rs"), "checks tool");
        assert_eq!(tested("/work/core/extra/lib.rs"), "core/extra");
        assert_eq!(tested("/work/README"), "");
        let core = Path::new("/work/core/src/lib.rs");
        let units = |of| units_with_tests(&project, core, of);
        assert_eq!(units(TestsOf::OwnPackage), ["core".to_owned()].into());
        let others = ["app", "checks"].map(ToOwned::to_owned);
        assert_eq!(units(TestsOf::OtherPackages), others.into());
        assert_eq!(
            project.levels(),
            [("app".to_owned(), 1), ("tool".to_owned(), 1)].into()
        );

        let mut unit = project.units[2].clone();
        let target = |id: &str| Scope::Target {
            unit: "core".into(),
            target: id.into(),
        };
        let module = Path::new("/work/core/src/a/b.rs");
        assert_eq!(unit.scope_of(module), target("src/lib.rs"));
        let test = Path::new("/work/core/tests/it.rs");
        assert_eq!(unit.scope_of(test), target("tests/it.rs"));
        // A module next to two main files can belong to each of them.
        let mut binary = unit.targets[0].clone();
        binary.id = "src/main.rs".into();
        binary.source = Some("/work/core/src/main.rs".into());
        unit.targets.push(binary);
        assert_eq!(unit.scope_of(module), Scope::Unit("core".into()));
        let main = Path::new("/work/core/src/main.rs");
        assert_eq!(unit.scope_of(main), target("src/main.rs"));
    }
}
