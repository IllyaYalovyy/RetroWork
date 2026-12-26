//! Projects: a bundled module that opens build-tool projects and runs their
//! standard actions, independent of the build tool.
//!
//! It contributes
//!
//! - the **Files** tree (left dock), browsing each project's disk layout;
//! - the **Projects** tree (left dock), showing packages, targets and modules;
//! - commands that create, rename, delete and find files, with buttons, keys
//!   and context menu items in both trees;
//! - **Git Changes** (left dock), where check boxes choose what the next commit
//!   contains, and the review of all changed files of a worktree;
//! - **Build**, **Run**, **Test** and **Stop** (Run menu, toolbar, F11, F6,
//!   Alt+F6, Ctrl+F2) on the selected scope, or for Run, on the target of the
//!   active run configuration;
//! - named build and run configurations: toolbar selectors and Run menu items
//!   choose the active ones, and **Edit Configurations…** (Run menu,
//!   Alt+Shift+F10) opens a dialog that creates, duplicates, renames, edits
//!   and deletes them. Every action takes its build settings and environment
//!   from the active build configuration;
//! - **Build Output** (bottom dock): the running task's output, bounded, with
//!   its state on top;
//! - **Problems** (bottom dock): diagnostics from the last task and those
//!   that tools such as language servers report for open documents, beside
//!   everything the tool printed about the chosen one; selecting one opens its
//!   file at the reported line and column in the editor. **Next Problem**,
//!   **Previous Problem** and **Show Problem at Caret** (Go menu, Ctrl+.,
//!   Ctrl+Shift+., Ctrl+F1) go through them from the editor;
//! - **Test Results** (bottom dock): each test of the last test run with its
//!   result, captured output and reported source location, and **Rerun
//!   Tests** and **Rerun Failed Tests** (Run menu), which repeat that run's
//!   project scope and options for the chosen tests;
//! - context menus: **Open** (the selected file or target source), **Build**,
//!   **Run**, **Test** and **Close Project** on nodes of the project trees, and
//!   **Rerun Tests** and **Rerun Failed Tests** on Test Results nodes. The
//!   workbench selects the node under the pointer first, so they act on it;
//! - the [`ProjectRegistry`] service that build-tool plugins register a
//!   [`ProjectProvider`] with.
//!
//! One task runs at a time. Discovery and tasks run off the UI thread; their
//! results arrive through the platform inbox. Files open through the Editor
//! module, which this module depends on.

mod actions;
mod argument_save;
pub mod config;
mod configuration_view;
pub mod configurations;
mod configured;
mod coverage;
mod dep_info;
mod dependencies;
mod discovery;
mod files;
mod follow;
mod git;
mod health;
mod languages;
mod launch_save;
pub mod model;
mod module_tests;
mod navigation;
mod packages;
mod problems;
mod refresh;
mod registry;
mod session;
mod source_trees;
mod terminal;
mod testing;
pub mod trial;
mod verification;
mod views;
pub use configurations::RunConfiguration;
pub use coverage::{CoverageCounts, CoverageFile, CoverageRead, CoverageReport};
pub use dep_info::{CompilerInputs, DependencyFiles};
pub use dependencies::DependencyPackage;
pub use files::{COMMAND_NEW_FILE, COMMAND_SELECT_OPENED};
pub use health::ProjectIssue;
pub use languages::Language;
pub use registry::ProjectRegistry;
pub use session::MAX_RECENT_PROJECTS;
pub use source_trees::{SourceLink, SourceTreeTarget, SourceTrees, TargetSourceTree};
pub use terminal::{ShellPlace, TerminalProgram};
pub use verification::{CargoOutput, VerificationOutcome, VerificationRun};
use views::{OutputView, TreeView};
#[cfg(test)]
use {actions::summary, discovery::resolve_directory};

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

use retrowork_platform::{
    ActivationContext, ActivationError, Choice, CommandContext, CommandDefinition, CommandError,
    CommandId, Dependency, MenuContext, MenuId, Module, ModuleId, ModuleManifest, RowKind,
    SessionState, Setting, SettingDefinition, Settings, Shell, TableColumn, TableModel, TableRow,
    TextLine, TextLog, TextModel, TextPoint, Tone, TreeModel, TreeNode, ViewContent, ViewEvent,
    ViewId, ViewLocation, ViewProvider,
    core::MENU_FILE,
    task::{self, Batch, TaskEvent, TaskHandle, TaskOutcome},
};
use semver::Version;

pub use crate::model::{
    ActionDefinition, ActionId, BuildConfiguration, Diagnostic, DiagnosticDetails, Fix, FixPart,
    Interpretation, Location, Project, ProjectProvider, RelatedInformation, Request,
    STANDARD_ACTIONS, Scope, SettingField, SettingKind, Severity, SourceRunnable, SourceTest,
    Target, TargetKind, TestCounts, TestEvent, TestModulePlan, TestOutcome, Unit,
};

/// Module id that build-tool plugins depend on.
pub const MODULE_ID: &str = "retrowork.projects";
/// Id of the Projects tree in the left dock.
pub const VIEW_TREE: &str = "projects.tree";
/// Id of the Files tree in the left dock.
pub const VIEW_FILES: &str = "projects.files";
/// Id of the Problems view in the bottom dock.
pub const VIEW_PROBLEMS: &str = "projects.problems";
/// Id of the Project Health view.
pub const VIEW_HEALTH: &str = "projects.health";

/// Id of the Build Output view in the bottom dock.
pub const VIEW_OUTPUT: &str = "projects.output";
/// Id of the Test Results view in the bottom dock.
pub const VIEW_TESTS: &str = "projects.tests";
/// Id of the build and run configurations dialog.
pub const VIEW_CONFIGURATIONS: &str = "projects.configurations";
/// The group of toolbar buttons that build, run, test and debug.
pub const BUTTONS_BUILD: &str = "build";
/// Id of the Run menu.
pub const MENU_RUN: &str = "run";
/// The menu that opens from the Cargo label in the status bar.
pub const MENU_CARGO: &str = "cargo";
/// The menu for everything about Git, which the branch in the status bar opens
/// too.
pub const MENU_GIT: &str = "git";

/// Opens the folder in the `directory` argument, or asks for one with the
/// system picker. A folder that its provider cannot open without
/// configuration gets one.
pub const COMMAND_OPEN: &str = "projects.open";
/// Opens the recent project in the `directory` argument, or removes it from
/// the list when it is no longer a project.
pub const COMMAND_OPEN_RECENT: &str = "projects.open-recent";
/// Opens the file or target source selected in Projects in the editor.
pub const COMMAND_OPEN_ITEM: &str = "projects.open-item";
/// Renames the selected file in its directory.
pub const COMMAND_RENAME_FILE: &str = "projects.rename-file";
/// Closes the selected project without deleting files.
pub const COMMAND_CLOSE: &str = "projects.close";
/// Rediscovers the active project without closing its session.
pub const COMMAND_RELOAD: &str = "projects.reload-project";
/// Builds the selected scope.
pub const COMMAND_BUILD: &str = "projects.build";
/// Runs the selected scope.
pub const COMMAND_RUN: &str = "projects.run";
/// Runs the tests of the selected scope.
pub const COMMAND_TEST: &str = "projects.test";
/// Cancels the running task.
pub const COMMAND_STOP: &str = "projects.stop";
/// Makes the build configuration named by the `name` argument active.
pub const COMMAND_SELECT_BUILD: &str = "projects.select-build-configuration";
/// Makes the run configuration named by the `name` argument active; a
/// `null` name runs the target selected in Projects.
pub const COMMAND_SELECT_RUN: &str = "projects.select-run-configuration";
/// Opens the build and run configurations dialog.
pub const COMMAND_EDIT_CONFIGURATIONS: &str = "projects.edit-configurations";
/// Repeats the last Run or Test launch after showing its saved context.
pub const COMMAND_RERUN_LAST: &str = "projects.rerun-last";
/// Reruns the tests selected in Test Results, or the whole last test run.
pub const COMMAND_RERUN_TESTS: &str = "projects.rerun-tests";
/// Reruns the failed tests of the last test run.
pub const COMMAND_RERUN_FAILED: &str = "projects.rerun-failed-tests";

/// Largest discovery output accepted, in bytes.
pub const MAX_DISCOVERY_BYTES: usize = 32 * 1024 * 1024;
/// Longest a discovery may take.
pub const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(60);

fn tool_command_line(tool: &str, toolchain: &str, process: &task::ProcessSpec) -> TextLine {
    let prefix = if process.path_tools.is_empty() {
        String::new()
    } else {
        format!("{} · ", actions::PRIVATE_TOOL_PATH_NOTE)
    };
    let command = process.command_line();
    TextLine::new(
        format!("{tool} · {toolchain} · {prefix}> {command}"),
        Tone::Muted,
    )
}

/// A Cargo-built program and its approved runtime settings.
pub struct DebugProgram {
    /// Workspace that owns this launch.
    pub root: PathBuf,
    /// Executable reported by the build tool.
    pub executable: PathBuf,
    /// Arguments passed to the program.
    pub arguments: Vec<String>,
    /// Program working directory.
    pub directory: PathBuf,
    /// Overrides to the inherited environment.
    pub environment: BTreeMap<String, String>,
}

type DebugReady = Rc<dyn Fn(DebugProgram, &mut CommandContext<'_>)>;

struct RunningTask {
    handle: TaskHandle,
    action: &'static ActionDefinition,
    target: String,
    build: Option<actions::Launch>,
    verification: Option<(VerificationRun, CargoOutput)>,
    batches: Option<module_tests::BatchRun>,
    debug: Option<(DebugProgram, DebugReady)>,
    /// What runs in a terminal once this has built it.
    program: Option<TerminalProgram>,
    manifest_edit: Option<Arc<()>>,
    stopped: bool,
}

/// How a task ended.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TaskResult {
    action: &'static ActionDefinition,
    target: String,
    outcome: TaskOutcome,
    verification: Option<VerificationOutcome>,
    duration: Duration,
}

/// A successfully discovered project and the provider that owns its semantics.
struct ProjectSession {
    project: Arc<Project>,
    provider: Option<Arc<dyn ProjectProvider>>,
}

/// One admitted discovery operation, independent of the current project.
struct Discovery {
    generation: u64,
    directory: PathBuf,
    /// The failure this operation replaces on completion, even if its path changes.
    retry: Option<u64>,
    cancellation: task::Cancellation,
    /// 0 prepares, 1 cancels, and 2 publishes configuration without further cancellation.
    publication: Arc<AtomicU8>,
}
impl Discovery {
    /// Cancels discovery unless the configuration is already being published.
    fn cancel(&self) -> bool {
        if self
            .publication
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.cancellation.cancel();
        }
        self.publication.load(Ordering::Acquire) == 1
    }
}
impl Drop for Discovery {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Tracks a selected leaf until its move is reflected in a fresh tree.
struct RenameSelection {
    old: String,
    destination: Option<PathBuf>,
}

/// Selection and task results owned by one open project.
struct Session {
    navigation: navigation::Navigation,
    refresh: refresh::Refresh,
    id: u64,
    current: Option<ProjectSession>,
    /// Ids of collapsed tree folders.
    collapsed: BTreeSet<String>,
    dependency_page: Option<packages::Page>,
    selected: Option<String>,
    rename_selection: Option<RenameSelection>,
    scope: Scope,
    task: Option<RunningTask>,
    /// How the last task ended.
    last: Option<TextLine>,
    verification: verification::Verification,
    documentation_index: Option<PathBuf>,
    coverage: Option<coverage::Completed>,
    measuring: Option<coverage::Measuring>,
    build_failure: Option<(actions::Launch, String)>,
    paths: discovery::ProjectPaths,
    /// Displaced manifest revisions that a retry must leave alone.
    former_manifest_tabs: BTreeMap<retrowork_platform::DocumentId, (PathBuf, u64)>,
    /// Manifest paths that need resolving before the next discovery.
    changed_manifest_links: BTreeSet<PathBuf>,
    /// Manifest writes observed since this session opened, and the last one discovered.
    manifest_revision: u64,
    discovered_revision: u64,
    /// Increases with every task so that late events of an earlier task are
    /// ignored.
    generation: u64,
    /// What the current or last task printed.
    output: TextLog,
    problems: Vec<Diagnostic>,
    tool_commands: BTreeMap<&'static str, TextLine>,
    background_problems: Option<(&'static str, Vec<Diagnostic>)>,
    chosen_problem: problems::Chosen,
    /// The build and run configurations and the active choices.
    configured: configured::Configured,
    argument_saves: argument_save::ArgumentSaves,
    /// The last test run.
    tests: Option<testing::TestRun>,
    /// A cursor program result shown in front of the last test run.
    program_result: Option<testing::TestRun>,
}

/// Open projects and the one pending discovery operation.
struct State {
    active: Session,
    follow: follow::Follow,
    search: Option<navigation::Search>,
    last_launch: Option<Rc<actions::LastLaunch>>,
    others: BTreeMap<u64, Session>,
    next_id: u64,
    next_generation: u64,
    pending: Option<Discovery>,
    next_discovery: u64,
    open_error: Option<String>,
    discovery_failures: Vec<health::DiscoveryFailure>,
    /// Projects of the last session that are still being reopened.
    restoring: Option<session::Restoring>,
    /// Recently opened project directories, newest first.
    recent: Vec<PathBuf>,
}
impl State {
    fn session_for_root(&self, root: &Path) -> Option<&Session> {
        std::iter::once(&self.active)
            .chain(self.others.values())
            .find(|session| {
                session
                    .current
                    .as_ref()
                    .is_some_and(|open| open.project.root == root)
            })
    }

    /// The project whose folder has `file`, the innermost one if there are
    /// several.
    fn session_with(&self, file: &Path) -> Option<&Session> {
        let root = |session: &Session| Some(session.project()?.root.clone());
        (std::iter::once(&self.active).chain(self.others.values()))
            .filter(|session| root(session).is_some_and(|root| file.starts_with(root)))
            .max_by_key(|session| root(session).map(|root| root.components().count()))
    }

    /// The project that the user works on in the folder `root`: the active one,
    /// or else another one that is there.
    fn session_near(&self, root: &Path) -> Option<&Session> {
        std::iter::once(&self.active)
            .chain(self.others.values())
            .find(|session| {
                (session.current.as_ref()).is_some_and(|open| {
                    let project = open.project.root.as_path();
                    project.starts_with(root) || root.starts_with(project)
                })
            })
    }

    fn session_for_root_mut(&mut self, root: &Path) -> Option<&mut Session> {
        let id = self.session_for_root(root)?.id;
        self.session_mut(id)
    }

    fn session(&self, id: u64) -> Option<&Session> {
        if self.active.id == id {
            Some(&self.active)
        } else {
            self.others.get(&id)
        }
    }

    fn activate(&mut self, id: u64) -> Result<(), CommandError> {
        if self.active.id == id {
            return Ok(());
        }
        let next = self
            .others
            .remove(&id)
            .ok_or_else(|| CommandError::failed("project is no longer open"))?;
        let previous = std::mem::replace(&mut self.active, next);
        if previous.current.is_some() {
            self.others.insert(previous.id, previous);
        }
        Ok(())
    }
}
impl Session {
    fn project(&self) -> Option<&Project> {
        self.current.as_ref().map(|current| &*current.project)
    }
}
impl Default for Session {
    fn default() -> Self {
        Self {
            navigation: navigation::Navigation::default(),
            refresh: refresh::Refresh::default(),
            id: 0,
            current: None,
            collapsed: BTreeSet::new(),
            dependency_page: None,
            selected: None,
            rename_selection: None,
            scope: Scope::Project,
            task: None,
            last: None,
            verification: verification::Verification::default(),
            documentation_index: None,
            coverage: None,
            measuring: None,
            build_failure: None,
            paths: discovery::ProjectPaths::default(),
            former_manifest_tabs: BTreeMap::new(),
            changed_manifest_links: BTreeSet::new(),
            manifest_revision: 0,
            discovered_revision: 0,
            generation: 0,
            output: TextLog::default(),
            problems: Vec::new(),
            tool_commands: BTreeMap::new(),
            background_problems: None,
            chosen_problem: problems::Chosen::default(),
            configured: configured::Configured::default(),
            argument_saves: argument_save::ArgumentSaves::default(),
            tests: None,
            program_result: None,
        }
    }
}

/// An open project as other modules see it: where it is and what it generates.
#[derive(Clone, Debug, PartialEq, Eq)]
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
        navigation::under_generated_root(&self.generated, relative)
    }
}

/// Observes changes of the build configuration in effect.
type ConfigurationObserver = Rc<dyn Fn(&mut CommandContext<'_>)>;
type CargoSaveObserver = Rc<dyn Fn(Arc<Project>, Option<u64>, &mut CommandContext<'_>)>;

/// Service: the open project, the running task and their results.
pub struct ProjectWorkspace {
    registry: Rc<ProjectRegistry>,
    state: RefCell<State>,
    /// A worker holds the second reference until its filesystem scan returns.
    alias_scan: Arc<()>,
    /// Whether the user wants to be asked before a launch saves files.
    ask_before_saving: Setting<bool>,
    preparing: RefCell<Option<launch_save::PendingLaunch>>,
    argument_writer: RefCell<Option<argument_save::Writer>>,
    terminal_launches: Arc<()>,
    /// Shows programs that run in a terminal, if the window has terminals.
    terminal: RefCell<Option<terminal::StartProgram>>,
    /// Where local state of projects is stored; `None` keeps it in memory.
    local_state: Option<PathBuf>,
    observers: retrowork_platform::Registry<ConfigurationObserver>,
    refresh_observers: retrowork_platform::Registry<RefreshObserver>,
    cargo_save_observers: retrowork_platform::Registry<CargoSaveObserver>,
    health: retrowork_platform::Registry<health::IssueProvider>,
    source_trees: retrowork_platform::Registry<SourceTrees>,
    languages: retrowork_platform::Registry<Language>,
    coverage_editor: RefCell<coverage::Editor>,
}

type RefreshObserver = Rc<dyn Fn(&Path, &BTreeSet<PathBuf>, &mut CommandContext<'_>)>;

const PROJECT_NODE: &str = "project";
const UNIT_PREFIX: &str = "unit:";
const TARGET_PREFIX: &str = "target:";

/// Escapes the unit portion so a separator inside its identity cannot alias another target.
fn unit_key(unit: &str) -> String {
    unit.replace('%', "%25").replace(':', "%3A")
}

/// The tree selector for a provider-owned unit identity.
fn unit_node(unit: &str) -> String {
    format!("{UNIT_PREFIX}{}", unit_key(unit))
}

fn target_node(unit: &str, target: &Target) -> String {
    format!("{TARGET_PREFIX}{}:{}", unit_key(unit), target.id)
}

fn uses_selection(args: Option<&serde_json::Value>) -> bool {
    args.and_then(|args| args.get("selection"))
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

impl ProjectWorkspace {
    fn new(
        registry: Rc<ProjectRegistry>,
        local_state: Option<PathBuf>,
        ask_before_saving: Setting<bool>,
    ) -> Self {
        Self {
            registry,
            local_state,
            ask_before_saving,
            observers: retrowork_platform::Registry::new(ModuleId::literal(MODULE_ID)),
            refresh_observers: retrowork_platform::Registry::new(ModuleId::literal(MODULE_ID)),
            cargo_save_observers: retrowork_platform::Registry::new(ModuleId::literal(MODULE_ID)),
            health: retrowork_platform::Registry::new(ModuleId::literal(MODULE_ID)),
            source_trees: retrowork_platform::Registry::new(ModuleId::literal(MODULE_ID)),
            languages: retrowork_platform::Registry::new(ModuleId::literal(MODULE_ID)),
            state: RefCell::new(State {
                last_launch: None,
                active: Session::default(),
                follow: follow::Follow::default(),
                search: None,
                others: BTreeMap::new(),
                next_id: 0,
                next_generation: 0,
                pending: None,
                next_discovery: 0,
                open_error: None,
                discovery_failures: Vec::new(),
                restoring: None,
                recent: Vec::new(),
            }),
            alias_scan: Arc::default(),
            preparing: RefCell::default(),
            argument_writer: RefCell::default(),
            terminal_launches: Arc::default(),
            terminal: RefCell::default(),
            coverage_editor: RefCell::default(),
        }
    }

    /// The open project, if discovery has finished.
    pub fn project(&self) -> Option<Arc<Project>> {
        self.state
            .borrow()
            .active
            .current
            .as_ref()
            .map(|session| Arc::clone(&session.project))
    }

    /// Finds an open project by its workspace root or a discovered member manifest.
    /// An exact workspace root takes priority if the folder is also a member.
    pub fn project_for_package(&self, provider: &str, folder: &Path) -> Option<Arc<Project>> {
        let state = self.state.borrow();
        std::iter::once(&state.active)
            .chain(state.others.values())
            .filter_map(|session| Some(&session.current.as_ref()?.project))
            .filter(|project| project.provider == provider)
            .filter(|project| {
                project.root == folder
                    || project
                        .units
                        .iter()
                        .any(|unit| unit.manifest.parent() == Some(folder))
            })
            .max_by_key(|project| project.root == folder)
            .cloned()
    }

    /// Reads the provider facts for the open project at exactly this root.
    pub fn with_project_facts<T>(
        &self,
        root: &Path,
        read: impl FnOnce(&serde_json::Value) -> T,
    ) -> Option<T> {
        let state = self.state.borrow();
        let session = std::iter::once(&state.active)
            .chain(state.others.values())
            .find(|session| {
                session
                    .current
                    .as_ref()
                    .is_some_and(|current| current.project.root == root)
            })?;
        Some(read(&session.configured.facts))
    }

    /// Keeps the most recent launch of a background tool in the project's Build Output.
    pub fn record_tool_command(
        &self,
        root: &Path,
        tool: &'static str,
        toolchain: &str,
        process: &retrowork_platform::task::ProcessSpec,
    ) {
        let command = tool_command_line(tool, toolchain, process);
        let mut state = self.state.borrow_mut();
        let State { active, others, .. } = &mut *state;
        if let Some(session) = std::iter::once(active)
            .chain(others.values_mut())
            .find(|session| {
                session
                    .current
                    .as_ref()
                    .is_some_and(|current| current.project.root == root)
            })
        {
            if session
                .tool_commands
                .get(tool)
                .is_some_and(|line| line.text == command.text)
            {
                return;
            }
            session.output.push(command.clone());
            session.tool_commands.insert(tool, command);
        }
    }

    /// Replaces a project's background tool results independently of explicit tasks.
    pub fn set_background_problems(
        &self,
        root: &Path,
        source: &'static str,
        diagnostics: Vec<Diagnostic>,
    ) {
        if let Some(session) = self.state.borrow_mut().session_for_root_mut(root) {
            session.background_problems = Some((source, diagnostics));
        }
    }

    /// The folder of the open project that has `file`.
    pub fn root_of(&self, file: &Path) -> Option<PathBuf> {
        let state = self.state.borrow();
        Some(state.session_with(file)?.project()?.root.clone())
    }

    /// The project that the user works on in the folder `root`.
    pub(crate) fn project_near(&self, root: &Path) -> Option<Arc<Project>> {
        let state = self.state.borrow();
        let open = state.session_near(root)?.current.as_ref()?;
        Some(Arc::clone(&open.project))
    }

    /// Every open project, oldest first, with the paths it declares as
    /// generated. Cheap enough to call on every render.
    pub fn open_projects(&self) -> Vec<OpenProject> {
        let state = self.state.borrow();
        let mut sessions: Vec<_> = std::iter::once(&state.active)
            .chain(state.others.values())
            .filter_map(|session| Some((session.id, session.current.as_ref()?, session)))
            .collect();
        sessions.sort_by_key(|(id, ..)| *id);
        sessions
            .into_iter()
            .map(|(_, current, session)| OpenProject {
                name: current.project.name.clone(),
                root: current.project.root.clone(),
                generated: session.navigation.generated.clone(),
                dependencies: current
                    .project
                    .workspace
                    .iter()
                    .flat_map(|workspace| {
                        workspace
                            .source_roots
                            .keys()
                            .chain(&workspace.linked_sources)
                    })
                    .filter_map(|source| {
                        source
                            .strip_prefix(&current.project.root)
                            .ok()
                            .map(Path::to_owned)
                    })
                    .collect(),
            })
            .collect()
    }

    /// Dependency directories that File Finder can search on explicit request.
    pub fn dependency_projects(&self) -> Vec<OpenProject> {
        let state = self.state.borrow();
        let mut sources = BTreeMap::new();
        for session in std::iter::once(&state.active).chain(state.others.values()) {
            if let Some(workspace) = session
                .current
                .as_ref()
                .and_then(|current| current.project.workspace.as_ref())
            {
                sources.extend(workspace.source_roots.iter());
            }
        }
        sources
            .into_iter()
            .map(|(root, name)| OpenProject {
                root: root.clone(),
                name: format!("{name} (dependency)"),
                generated: Vec::new(),
                dependencies: Vec::new(),
            })
            .collect()
    }

    /// Publishes read-only source ownership with the project models.
    fn update_dependency_workspaces(&self, cx: &mut CommandContext<'_>) {
        let state = self.state.borrow();
        let mut sources = BTreeMap::<PathBuf, Vec<PathBuf>>::new();
        let mut caches = BTreeSet::new();
        for session in std::iter::once(&state.active).chain(state.others.values()) {
            if let Some(current) = &session.current
                && let Some(workspace) = &current.project.workspace
            {
                caches.extend(workspace.cache_roots.iter().cloned());
                for source in workspace
                    .source_roots
                    .keys()
                    .chain(&workspace.linked_sources)
                {
                    sources
                        .entry(source.clone())
                        .or_default()
                        .push(current.project.root.clone());
                }
            }
        }
        cx.shell.protect_source_roots(caches);
        cx.shell.set_dependency_workspaces(sources);
    }

    /// Project-relative paths classified as libraries by the open project's provider or settings.
    pub fn library_roots(&self, root: &Path) -> Vec<PathBuf> {
        let state = self.state.borrow();
        std::iter::once(&state.active)
            .chain(state.others.values())
            .find(|session| {
                session
                    .current
                    .as_ref()
                    .is_some_and(|current| current.project.root == root)
            })
            .into_iter()
            .flat_map(|session| session.navigation.logical_roots.iter())
            .filter(|root| root.group == config::Group::Libraries)
            .map(|root| root.path.clone())
            .collect()
    }

    /// Project folders and display names, with the active project first.
    pub fn project_names(&self) -> Vec<(PathBuf, String)> {
        let state = self.state.borrow();
        std::iter::once(&state.active)
            .chain(state.others.values())
            .filter_map(|session| {
                let project = &session.current.as_ref()?.project;
                Some((project.root.clone(), project.name.clone()))
            })
            .collect()
    }

    /// Whether discovery is in progress, including cancellation cleanup.
    pub fn is_discovering(&self) -> bool {
        self.state.borrow().pending.is_some()
    }

    /// Whether a task is running.
    pub fn is_running(&self) -> bool {
        self.state.borrow().active.task.is_some()
            || self
                .state
                .borrow()
                .others
                .values()
                .any(|session| session.task.is_some())
    }

    /// Whether a pending save or Cargo build owns the next debug launch.
    pub fn debug_build_pending(&self) -> bool {
        if self
            .preparing
            .borrow()
            .as_ref()
            .is_some_and(|pending| pending.action.is_debug())
        {
            return true;
        }
        let state = self.state.borrow();
        std::iter::once(&state.active)
            .chain(state.others.values())
            .any(|session| {
                session
                    .task
                    .as_ref()
                    .is_some_and(|task| task.debug.is_some())
            })
    }

    /// Diagnostics of the last task, in the order the tool reported them.
    pub fn problems(&self) -> Vec<Diagnostic> {
        self.state.borrow().active.problems.clone()
    }

    /// What actions apply to in the active project.
    pub fn scope(&self) -> Scope {
        self.state.borrow().active.scope.clone()
    }

    /// Selects `scope` in the active project, as selecting it in the Projects
    /// tree does. Fails when no project is open or it has no such unit or
    /// target.
    pub fn set_scope(&self, scope: Scope) -> Result<(), String> {
        let mut state = self.state.borrow_mut();
        let session = &mut state.active;
        let project = &session
            .current
            .as_ref()
            .ok_or("no project is open")?
            .project;
        let local = match &scope {
            Scope::Project => PROJECT_NODE.to_owned(),
            Scope::Unit(unit) => {
                project
                    .unit(unit)
                    .ok_or_else(|| format!("the project has no unit `{unit}`"))?;
                unit_node(unit)
            }
            Scope::Units(_) => return Err("select a single package".into()),
            Scope::Target { unit, target } => {
                let found = project
                    .unit(unit)
                    .and_then(|item| item.targets.iter().find(|item| &item.id == target))
                    .ok_or_else(|| format!("the project has no target `{target}` in `{unit}`"))?;
                target_node(unit, found)
            }
        };
        session.selected = Some(format!("p{}/{local}", session.id));
        session.scope = scope;
        state.follow.pick();
        Ok(())
    }

    /// Selects `node` for the user, who sees it selected until a document
    /// comes to the front.
    fn pick(&self, node: &str) -> Result<(), CommandError> {
        self.select(node)?;
        self.state.borrow_mut().follow.pick();
        Ok(())
    }

    /// Resolves a tree selection once, rejecting stale nodes instead of widening scope.
    fn select(&self, node: &str) -> Result<(), CommandError> {
        let (project_id, local) =
            follow::split_node(node).ok_or_else(|| CommandError::failed("invalid project item"))?;
        let mut state = self.state.borrow_mut();
        let session = state
            .session(project_id)
            .ok_or_else(|| CommandError::failed("project is no longer open"))?;
        let project = &session
            .current
            .as_ref()
            .ok_or_else(|| CommandError::failed("no project is open"))?
            .project;
        let scope = if local == PROJECT_NODE || session.navigation.contains(local) {
            Some(Scope::Project)
        } else if let Some(unit) = packages::unit_for_node(local) {
            project.unit(unit).map(|unit| Scope::Unit(unit.id.clone()))
        } else if local == "targets" {
            Some(Scope::Project)
        } else if local.starts_with(UNIT_PREFIX) {
            project
                .units
                .iter()
                .find(|unit| unit_node(&unit.id) == local)
                .map(|unit| Scope::Unit(unit.id.clone()))
        } else if let Some(scope) = self.source_tree_scope(project, local) {
            Some(scope)
        } else {
            project.units.iter().find_map(|unit| {
                unit.targets
                    .iter()
                    .find(|target| target_node(&unit.id, target) == local)
                    .map(|target| Scope::Target {
                        unit: unit.id.clone(),
                        target: target.id.clone(),
                    })
            })
        }
        .ok_or_else(|| CommandError::failed("the selected project item no longer exists"))?;
        state.activate(project_id)?;
        state.active.scope = scope;
        state.active.selected = Some(node.to_owned());
        Ok(())
    }
}

impl ProjectWorkspace {
    /// The file that the item selected in Projects opens, and its project's root.
    fn selected_source(&self) -> Result<(PathBuf, PathBuf), String> {
        let state = self.state.borrow();
        let (session, local) = state
            .highlighted_item()
            .ok_or("Select a file in Projects")?;
        let root = &session
            .current
            .as_ref()
            .ok_or("No project is open")?
            .project
            .root;
        let file = Self::row_source(session, local).ok_or("The selected item is not a file")?;
        Ok((file, root.clone()))
    }

    /// The file that the row `local` opens: a file of the project's folders,
    /// the source of a dependency or the source of a target.
    fn row_source(session: &Session, local: &str) -> Option<PathBuf> {
        let project = &session.current.as_ref()?.project;
        if let Some(path) = packages::dependency(project, local).and_then(|edge| edge.file.clone())
        {
            return Some(path);
        }
        session.navigation.leaf(local).or_else(|| {
            project.units.iter().find_map(|unit| {
                unit.targets
                    .iter()
                    .find(|target| target_node(&unit.id, target) == local)
                    .and_then(|target| target.source.clone())
            })
        })
    }

    /// Captures only a file entry from the tree, independent of build targets.
    fn selected_file(&self) -> Result<PathBuf, String> {
        let state = self.state.borrow();
        let (session, local) = state.highlighted_item().ok_or("Select a file")?;
        session.navigation.rename_leaf(local)
    }

    /// Prompts for a new name or renames the exact file captured by the prompt.
    fn rename_file(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let source = self.selected_file().map_err(CommandError::failed)?;
        if cx.shell.is_read_only_source(&source) {
            return Err(CommandError::failed("Dependency source is read-only"));
        }
        if source.to_str().is_none() {
            return Err(CommandError::failed("Selected file path is not UTF-8"));
        }
        if let Some(args) = cx.args {
            let captured = args
                .get("source")
                .and_then(serde_json::Value::as_str)
                .map(Path::new);
            let name = args.get("name").and_then(serde_json::Value::as_str);
            if captured != Some(source.as_path()) {
                return Err(CommandError::failed("The selected file has changed"));
            }
            let name = name.ok_or_else(|| CommandError::failed("Enter a new file name"))?;
            if source.file_name().is_some_and(|original| original == name) {
                return Ok(());
            }
            let old = (self.state.borrow().highlighted())
                .expect("selected file")
                .to_owned();
            let (id, _) = follow::split_node(&old).expect("selected file");
            retrowork_editor::rename_source(
                &source,
                name,
                move |destination, cx| {
                    if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
                        workspace.finish_file_rename(id, destination, cx);
                    }
                },
                cx,
            )?;
            if let Some(session) = self.state.borrow_mut().session_mut(id) {
                session.rename_selection = Some(RenameSelection {
                    old,
                    destination: None,
                });
            }
            return Ok(());
        }
        let name = (source.file_name().unwrap_or(source.as_os_str())).to_string_lossy();
        let args = [("source".to_owned(), serde_json::json!(source))];
        cx.shell.ask_name(retrowork_platform::NameRequest {
            kind: "rename-file",
            title: format!("Rename {name}"),
            detail: "References in code stay as they are.".into(),
            confirm: "Rename",
            name: name.into_owned(),
            keeps_extension: true,
            command: CommandId::literal(COMMAND_RENAME_FILE),
            args: args.into_iter().collect(),
        });
        Ok(())
    }

    /// Opens the item selected in Projects in the editor.
    fn open_selected(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let Some(open) = self.selected_source_tree_link(false) {
            if let Some(selected) = self.state.borrow().highlighted() {
                cx.shell
                    .trace_mut()
                    .record("project.source-tree-opened", selected);
            }
            open(cx.shell);
            return Ok(());
        }
        let (file, root) = self.selected_source().map_err(CommandError::Failed)?;
        cx.shell.use_dependency_workspace(&file, &root);
        retrowork_editor::open_source_file(cx.shell, &file);
        Ok(())
    }
}

/// What the runner thread sends to the UI thread.
enum Update {
    Output {
        /// What each line means, line by line.
        lines: Vec<Vec<Interpretation>>,
        /// Held until applied, which keeps the runner from running ahead.
        batch: Batch,
    },
    Finished {
        outcome: TaskOutcome,
        duration: Duration,
        listed: Option<Result<Vec<String>, String>>,
        artifact: Result<Option<PathBuf>, String>,
        index: Option<PathBuf>,
        coverage: Option<Result<coverage::Measured, String>>,
        inputs: CompilerInputs,
    },
}

/// The Projects module. Build-tool plugins depend on it and register their
/// provider with the [`ProjectRegistry`] service it offers.
#[derive(Default)]
pub struct ProjectsModule {
    local_state: Option<PathBuf>,
}

impl ProjectsModule {
    /// Keeps the local state of projects, such as the active configurations
    /// and environment values of this machine, in files under `folder`.
    /// Without a folder that state lasts only while the application runs.
    pub fn with_local_state(folder: Option<PathBuf>) -> Self {
        Self {
            local_state: folder,
        }
    }
}

impl Module for ProjectsModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Projects", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let registry = Rc::new(ProjectRegistry::default());
        cx.provide(Rc::clone(&registry))?;
        let ask_before_saving = cx.setting(SettingDefinition::new(
            "projects.ask-before-saving",
            false,
            "Ask before Build, Run, Test and Debug save the files you changed.",
        ))?;
        let local_state = self.local_state.clone();
        let workspace = ProjectWorkspace::new(registry, local_state, ask_before_saving);
        let workspace = Rc::new(workspace);
        cx.provide(Rc::clone(&workspace))?;
        cx.manage(workspace.clone());
        cx.session_state(workspace.clone())?;
        cx.observe_documents(workspace.clone());
        let git = git::Git::contribute(cx, workspace.clone())?;

        let trees = [VIEW_FILES, VIEW_TREE].map(|view| {
            let tree = TreeView {
                workspace: workspace.clone(),
                git: git.clone(),
                files: view == VIEW_FILES,
            };
            (view, Rc::new(tree))
        });
        let names = ["Files", "Projects"].into_iter().zip(10..);
        for ((view, tree), (name, order)) in trees.iter().zip(names) {
            let view = ViewId::literal(view);
            cx.view(view, name, ViewLocation::Left, order, tree.clone())?;
        }
        cx.view(
            ViewId::literal(VIEW_HEALTH),
            "Project Health",
            ViewLocation::Bottom,
            65,
            Rc::new(health::HealthView(Rc::clone(&workspace))),
        )?;
        cx.view_on_demand(&ViewId::literal(VIEW_HEALTH))?;
        problems::contribute(cx, &workspace)?;
        cx.view(
            ViewId::literal(VIEW_OUTPUT),
            "Build Output",
            ViewLocation::Bottom,
            40,
            Rc::new(OutputView(Rc::clone(&workspace))),
        )?;
        cx.view(
            ViewId::literal(VIEW_TESTS),
            "Test Results",
            ViewLocation::Bottom,
            35,
            Rc::new(testing::TestResultsView(Rc::clone(&workspace))),
        )?;
        let open = CommandId::literal(COMMAND_OPEN);
        let opened = workspace.clone();
        cx.command(open.clone(), "Open Folder", move |cx| {
            files::show_tree(cx.shell);
            if let Some(directory) = cx
                .args
                .and_then(|args| args.get("directory"))
                .and_then(serde_json::Value::as_str)
            {
                opened.open(directory, cx)
            } else {
                cx.shell.choose_folder(retrowork_platform::FolderRequest {
                    confirm: "Open".into(),
                    command: CommandId::literal(COMMAND_OPEN),
                    args: Default::default(),
                });
                Ok(())
            }
        })?;
        cx.menu_item(
            MenuId::literal(MENU_FILE),
            "open-folder",
            "Open Folder…",
            open.clone(),
            None,
            10,
        )?;
        cx.key_binding("ctrl-o", open, None)?;
        ProjectWorkspace::contribute_recent(cx, &workspace)?;
        let reload = CommandId::literal(COMMAND_RELOAD);
        let projects = Rc::clone(&workspace);
        cx.register_command(
            CommandDefinition::new(reload.clone(), "Reload Project", move |cx| {
                projects.reload_project(None, cx)
            })
            .available_when(|_, services, _| {
                services
                    .get::<ProjectWorkspace>()
                    .and_then(|workspace| workspace.project())
                    .map(drop)
                    .ok_or_else(|| "no project is open".into())
            }),
        )?;
        let menu = MenuId::literal("project");
        cx.menu(menu.clone(), "Project", 150)?;
        cx.menu_item(
            menu.clone(),
            "reload-project",
            "Reload Project",
            reload,
            None,
            0,
        )?;
        let health = CommandId::literal("projects.show-health");
        cx.command(health.clone(), "Project Health", |cx| {
            cx.shell.show_view(ViewId::literal(VIEW_HEALTH));
            Ok(())
        })?;
        cx.menu_item(
            menu.clone(),
            "project-health",
            "Project Health",
            health,
            None,
            1,
        )?;
        verification::contribute(cx, &workspace)?;
        let closing = workspace.clone();
        cx.register_command(
            CommandDefinition::new(CommandId::literal(COMMAND_CLOSE), "Close Project", {
                let workspace = workspace.clone();
                move |cx| {
                    let mut state = workspace.state.borrow_mut();
                    state
                        .active
                        .refresh
                        .report_unfinished_creations("the workspace was closed", cx);
                    state.active = state
                        .others
                        .pop_first()
                        .map(|(_, session)| session)
                        .unwrap_or_default();
                    drop(state);
                    cx.shell.set_status("Project closed");
                    workspace.configurations_changed(cx);
                    Ok(())
                }
            })
            .available_when(move |_, _, _| {
                let state = closing.state.borrow();
                if state.active.current.is_none() {
                    return Err("no project is open".into());
                }
                state.active.argument_saves.idle()?;
                if state.active.task.is_some() {
                    return Err("stop this project's task before closing it".into());
                }
                Ok(())
            }),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_FILE),
            "close-project",
            "Close Project",
            CommandId::literal(COMMAND_CLOSE),
            None,
            210,
        )?;
        let project_items = MenuContext::TreeNode(ViewId::literal(VIEW_TREE));
        terminal::contribute(cx, &workspace, menu, project_items.clone())?;
        cx.context_menu_item(
            project_items.clone(),
            "close-project",
            "Close Project",
            CommandId::literal(COMMAND_CLOSE),
            None,
            500,
        )?;
        let opened = Rc::clone(&workspace);
        cx.register_command(
            CommandDefinition::new(CommandId::literal(COMMAND_OPEN_ITEM), "Open", move |cx| {
                opened.open_selected(cx)
            })
            .available_when(|_, services, _| {
                let workspace = services
                    .get::<ProjectWorkspace>()
                    .ok_or("project service unavailable")?;
                if workspace.selected_source_tree_link(false).is_some() {
                    return Ok(());
                }
                workspace.selected_source().map(drop)
            }),
        )?;
        let declaration = CommandId::literal("projects.open-declaration");
        let selected = workspace.clone();
        cx.register_command(
            CommandDefinition::new(declaration.clone(), "Open Declaration", move |cx| {
                let open = selected
                    .selected_source_tree_link(true)
                    .ok_or_else(|| CommandError::failed("Select a module declaration"))?;
                open(cx.shell);
                Ok(())
            })
            .available_when(|_, services, _| {
                services
                    .get::<ProjectWorkspace>()
                    .and_then(|workspace| workspace.selected_source_tree_link(true))
                    .map(drop)
                    .ok_or_else(|| "Select a module declaration".into())
            }),
        )?;
        cx.context_menu_item(
            project_items.clone(),
            "open-declaration",
            "Open Declaration",
            declaration,
            None,
            1,
        )?;

        let rename = CommandId::literal(COMMAND_RENAME_FILE);
        let renamed = workspace.clone();
        cx.register_command(
            CommandDefinition::new(rename.clone(), "Rename File", move |cx| {
                renamed.rename_file(cx)
            })
            .available_when(|shell, services, _| {
                let file = services
                    .get::<ProjectWorkspace>()
                    .ok_or("project service unavailable")?
                    .selected_file()?;
                if shell.is_read_only_source(&file) {
                    return Err("Dependency source is read-only".into());
                }
                Ok(())
            }),
        )?;
        for view in [VIEW_TREE, VIEW_FILES] {
            cx.context_menu_item(
                MenuContext::TreeNode(ViewId::literal(view)),
                "open",
                "Open",
                CommandId::literal(COMMAND_OPEN_ITEM),
                None,
                0,
            )?;
        }
        ProjectWorkspace::contribute_files(cx, &workspace, trees)?;

        cx.menu(MenuId::literal(MENU_RUN), "Run", 160)?;
        coverage::contribute(cx, &workspace)?;
        let open_docs = CommandId::literal("projects.open-generated-documentation");
        let generated = workspace.clone();
        let title = "Open Generated Documentation";
        cx.register_command(
            CommandDefinition::new(open_docs.clone(), title, move |cx| {
                generated.open_documentation(cx)
            })
            .available_when(|_, services, _| {
                services
                    .get::<ProjectWorkspace>()
                    .ok_or("project service unavailable")?
                    .documentation_index()
                    .map(drop)
            }),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_RUN),
            "open-generated-documentation",
            title,
            open_docs,
            None,
            510,
        )?;
        cx.toolbar_group(BUTTONS_BUILD, "Build and Run", 10, true)?;
        // Build and Run follow their configuration selectors on the toolbar.
        let actions = [
            (
                ActionId::BUILD,
                "Build",
                COMMAND_BUILD,
                "build",
                "f11",
                0,
                (35, "hammer"),
            ),
            (
                ActionId::RUN,
                "Run",
                COMMAND_RUN,
                "run",
                "f6",
                10,
                (37, "play"),
            ),
            (
                ActionId::TEST,
                "Test",
                COMMAND_TEST,
                "test",
                "alt-f6",
                20,
                (60, "flask-conical"),
            ),
        ];
        for (action, title, command, item, key, order, (toolbar_order, icon)) in actions {
            let workspace = Rc::clone(&workspace);
            let availability = action.clone();
            let described = action.clone();
            cx.register_command(
                CommandDefinition::new(CommandId::literal(command), title, move |cx| {
                    if action == ActionId::RUN {
                        workspace.run(uses_selection(cx.args), cx)
                    } else {
                        workspace.start(&action, cx)
                    }
                })
                .available_when(move |_, services, args| {
                    let workspace = services
                        .get::<ProjectWorkspace>()
                        .ok_or("project service unavailable")?;
                    if availability == ActionId::RUN {
                        workspace.run_available(uses_selection(args))
                    } else {
                        workspace.action_available(&availability)
                    }
                })
                .described_by(move |_, services| {
                    let Some(workspace) = services.get::<ProjectWorkspace>() else {
                        return title.to_owned();
                    };
                    if described == ActionId::RUN {
                        workspace.describe_run()
                    } else {
                        workspace.describe_selection_action(title)
                    }
                }),
            )?;
            cx.menu_item(
                MenuId::literal(MENU_RUN),
                item,
                title,
                CommandId::literal(command),
                None,
                order,
            )?;
            cx.toolbar_item(
                &format!("projects.{item}"),
                title,
                Some(icon),
                CommandId::literal(command),
                None,
                toolbar_order,
            )?;
            cx.toolbar_item_in(&format!("projects.{item}"), BUTTONS_BUILD)?;
            cx.context_menu_item(
                project_items.clone(),
                item,
                title,
                CommandId::literal(command),
                (command == COMMAND_RUN).then(|| serde_json::json!({ "selection": true })),
                400 + order,
            )?;
            cx.key_binding(key, CommandId::literal(command), None)?;
        }
        let rerun_last = CommandId::literal(COMMAND_RERUN_LAST);
        let latest = workspace.clone();
        cx.register_command(
            CommandDefinition::new(rerun_last.clone(), "Rerun Last", move |cx| {
                latest.confirm_rerun(cx)
            })
            .available_when(|_, services, _| {
                services
                    .get::<ProjectWorkspace>()
                    .ok_or("project service unavailable")?
                    .last_launch()
                    .map(drop)
            }),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_RUN),
            "rerun-last",
            "Rerun Last",
            rerun_last.clone(),
            None,
            200,
        )?;
        cx.key_binding("ctrl-f6", rerun_last, None)?;
        let reruns = [
            (
                COMMAND_RERUN_TESTS,
                "Rerun Tests",
                "rerun-tests",
                "shift-f6",
                false,
                201,
            ),
            (
                COMMAND_RERUN_FAILED,
                "Rerun Failed Tests",
                "rerun-failed-tests",
                "ctrl-shift-f6",
                true,
                203,
            ),
        ];
        for (command, title, item, key, failed, order) in reruns {
            let workspace = Rc::clone(&workspace);
            cx.register_command(
                CommandDefinition::new(CommandId::literal(command), title, move |cx| {
                    workspace.rerun(failed, cx)
                })
                .available_when(move |_, services, _| {
                    let workspace = services
                        .get::<ProjectWorkspace>()
                        .ok_or("project service unavailable")?;
                    let launch = workspace.rerun_request(failed)?;
                    workspace.available_on(&ActionId::TEST, &launch.scope)
                }),
            )?;
            cx.menu_item(
                MenuId::literal(MENU_RUN),
                item,
                title,
                CommandId::literal(command),
                None,
                order,
            )?;
            cx.context_menu_item(
                MenuContext::TreeNode(ViewId::literal(VIEW_TESTS)),
                item,
                title,
                CommandId::literal(command),
                None,
                order,
            )?;
            cx.key_binding(key, CommandId::literal(command), None)?;
        }
        cx.register_command(
            CommandDefinition::new(CommandId::literal(COMMAND_STOP), "Stop", {
                let workspace = Rc::clone(&workspace);
                move |cx| workspace.stop(cx)
            })
            .available_when(|_, services, _| {
                if services.get::<ProjectWorkspace>().is_some_and(|workspace| {
                    workspace.is_running()
                        || workspace.is_discovering()
                        || workspace.preparing.borrow().is_some()
                }) {
                    Ok(())
                } else {
                    Err("nothing is running".into())
                }
            }),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_RUN),
            "stop",
            "Stop",
            CommandId::literal(COMMAND_STOP),
            None,
            30,
        )?;
        cx.toolbar_item(
            "projects.stop",
            "Stop",
            Some("square"),
            CommandId::literal(COMMAND_STOP),
            None,
            70,
        )?;
        cx.toolbar_item_in("projects.stop", BUTTONS_BUILD)?;
        cx.key_binding("ctrl-f2", CommandId::literal(COMMAND_STOP), None)?;
        Self::contribute_configurations(cx, &workspace)
    }
}

impl ProjectsModule {
    /// The configurations dialog, the commands that choose the active
    /// configurations, and their toolbar selectors and Run menu items.
    fn contribute_configurations(
        cx: &mut ActivationContext<'_>,
        workspace: &Rc<ProjectWorkspace>,
    ) -> Result<(), ActivationError> {
        use configurations::Kind;
        cx.view(
            ViewId::literal(VIEW_CONFIGURATIONS),
            "Build and Run Configurations",
            ViewLocation::Dialog,
            0,
            Rc::new(configuration_view::ConfigurationsView::new(Rc::clone(
                workspace,
            ))),
        )?;
        let selectors = [
            (
                Kind::Build,
                COMMAND_SELECT_BUILD,
                "Build Configuration",
                "build-configuration",
                34,
            ),
            (
                Kind::Run,
                COMMAND_SELECT_RUN,
                "Run Configuration",
                "run-configuration",
                36,
            ),
        ];
        for (kind, command, title, item, order) in selectors {
            let chosen = Rc::clone(workspace);
            cx.register_command(
                CommandDefinition::new(CommandId::literal(command), title, move |cx| {
                    let name = match cx.args.and_then(|args| args.get("name")) {
                        Some(serde_json::Value::String(name)) => Some(name.clone()),
                        Some(serde_json::Value::Null) if kind == Kind::Run => None,
                        _ => {
                            return Err(CommandError::InvalidArguments(
                                "missing string `name`".into(),
                            ));
                        }
                    };
                    chosen.choose(kind, name, cx)
                })
                .available_when(move |_, services, _| {
                    services
                        .get::<ProjectWorkspace>()
                        .ok_or("project service unavailable")?
                        .configurations_available(kind)
                })
                .choices(move |_, services| {
                    services
                        .get::<ProjectWorkspace>()
                        .map(|workspace| workspace.choices(kind))
                        .unwrap_or_default()
                })
                .choices_changed_by(CommandId::literal(COMMAND_EDIT_CONFIGURATIONS)),
            )?;
            cx.menu_item(
                MenuId::literal(MENU_RUN),
                item,
                title,
                CommandId::literal(command),
                None,
                400 + order,
            )?;
            cx.toolbar_item(
                &format!("projects.{item}"),
                title,
                None,
                CommandId::literal(command),
                None,
                order,
            )?;
            cx.toolbar_item_in(&format!("projects.{item}"), BUTTONS_BUILD)?;
        }
        let edited = Rc::clone(workspace);
        cx.register_command(
            CommandDefinition::new(
                CommandId::literal(COMMAND_EDIT_CONFIGURATIONS),
                "Edit Configurations…",
                move |cx| {
                    edited.reload(cx);
                    cx.shell.show_view(ViewId::literal(VIEW_CONFIGURATIONS));
                    Ok(())
                },
            )
            .available_when(|_, services, _| {
                services
                    .get::<ProjectWorkspace>()
                    .ok_or("project service unavailable")?
                    .configurations_available(Kind::Build)
            }),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_RUN),
            "edit-configurations",
            "Edit Configurations…",
            CommandId::literal(COMMAND_EDIT_CONFIGURATIONS),
            None,
            438,
        )?;
        cx.key_binding(
            "alt-shift-f10",
            CommandId::literal(COMMAND_EDIT_CONFIGURATIONS),
            None,
        )?;
        for (command, words) in [
            (COMMAND_OPEN, &["import", "project"] as &[_]),
            (COMMAND_BUILD, &["compile"] as &[_]),
            (COMMAND_RUN, &["start", "launch"] as &[_]),
            (COMMAND_STOP, &["kill", "cancel"] as &[_]),
            (
                COMMAND_EDIT_CONFIGURATIONS,
                &["arguments", "environment"] as &[_],
            ),
            (
                "projects.show-problems",
                &["errors", "warnings", "diagnostics"] as &[_],
            ),
            ("projects.show-health", &["diagnose"] as &[_]),
        ] {
            cx.command_keywords(&CommandId::literal(command), words)?;
        }
        Ok(())
    }
}

impl retrowork_platform::ModuleResource for ProjectWorkspace {
    fn shutdown(&self) {
        drop(self.begin_shutdown());
    }

    fn begin_shutdown(&self) -> Option<retrowork_platform::ShutdownWorker> {
        self.preparing.borrow_mut().take();
        let mut state = self.state.borrow_mut();
        state.pending = None;
        state.active = Session::default();
        state.others.clear();
        self.argument_writer
            .borrow_mut()
            .take()
            .map(argument_save::Writer::finish)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn result(outcome: TaskOutcome) -> TaskResult {
        TaskResult {
            action: &STANDARD_ACTIONS[0],
            target: "app".into(),
            outcome,
            verification: None,
            duration: Duration::from_millis(1250),
        }
    }

    fn problem(severity: Severity) -> Diagnostic {
        Diagnostic {
            severity,
            message: "m".into(),
            location: None,
            end: None,
            details: Default::default(),
        }
    }

    #[test]
    fn incomplete_cargo_verification_overrides_a_successful_exit_in_the_summary() {
        let mut result = result(TaskOutcome::Exited(0));
        result.verification = Some(VerificationOutcome::Incomplete);
        assert_eq!(summary(&result, &[]), "Build app: incomplete after 1.2 s");
    }

    #[test]
    fn summary_names_the_outcome_and_counts_problems() {
        assert_eq!(
            summary(&result(TaskOutcome::Exited(0)), &[]),
            "Build app: succeeded after 1.2 s"
        );
        assert_eq!(
            summary(
                &result(TaskOutcome::Exited(101)),
                &[
                    problem(Severity::Error),
                    problem(Severity::Note),
                    problem(Severity::Warning),
                    problem(Severity::Error)
                ]
            ),
            "Build app: failed (exit code 101) after 1.2 s; 2 errors, 1 warning"
        );
        assert_eq!(
            summary(
                &result(TaskOutcome::Signalled(9)),
                &[problem(Severity::Warning)]
            ),
            "Build app: failed (signal 9) after 1.2 s; 0 errors, 1 warning"
        );
        assert_eq!(
            summary(&result(TaskOutcome::Cancelled), &[]),
            "Build app: cancelled after 1.2 s"
        );
    }

    #[test]
    fn typed_directories_are_resolved_and_checked() {
        let directory = tempfile::tempdir().unwrap();
        let canonical = directory.path().canonicalize().unwrap();
        assert_eq!(
            resolve_directory(&format!("  {}  ", directory.path().display())).unwrap(),
            canonical
        );
        assert!(
            resolve_directory("")
                .unwrap_err()
                .contains("type the directory")
        );
        let file = directory.path().join("file");
        fs::write(&file, "").unwrap();
        assert!(
            resolve_directory(&file.display().to_string())
                .unwrap_err()
                .contains("is not a directory")
        );
        if let Some(home) = std::env::var_os("HOME") {
            assert_eq!(
                resolve_directory("~").unwrap(),
                PathBuf::from(home).canonicalize().unwrap()
            );
        }
        assert!(resolve_directory("~nobody-in-particular").is_err());
    }

    #[test]
    fn target_kinds_and_severities_have_labels() {
        assert_eq!(TargetKind::BuildScript.label(), "build script");
        assert_eq!(TargetKind::Other("custom".into()).label(), "custom");
        assert_eq!(Severity::Note.label(), "note");
    }
}
