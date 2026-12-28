//! The configurations of each open project: which are in effect, which are
//! active, and how changes are checked, stored and announced.

use super::*;
use configurations::{Kind, Local, Set};
use serde_json::{Value, json};

/// The text of a shared file, `None` when there is no file, or why it cannot
/// be read.
pub(crate) type SharedRead = Result<Option<String>, String>;

/// Why a change is refused that was made from an older version of the shared file.
const CHANGED_ON_DISK: &str = ".retrowork/project.toml changed on disk, so nothing was saved. The dialog shows its new content now; make the change again.";

/// Tells the user why a run configuration cannot run now, and that it is kept.
pub(crate) fn kept(reason: &str) -> String {
    format!("{}: {reason}. It is kept.", config::CONFIG_PATH)
}

/// A shared file that is not in effect.
pub(crate) struct Unusable {
    read: SharedRead,
    /// The reason and what is in effect instead.
    pub(crate) message: String,
}

/// The configurations of one open project and where they are stored.
#[derive(Default)]
pub(crate) struct Configured {
    /// The last valid configurations; actions use these.
    pub(crate) set: Set,
    /// Provider values that build settings are checked against.
    pub(crate) facts: Value,
    pub(crate) local: Local,
    /// The local state file; `None` keeps local state in memory only.
    pub(crate) local_path: Option<PathBuf>,
    /// The shared text that was last in effect, or that the project opened
    /// with. `None` for a project without shared metadata.
    pub(crate) text: Option<String>,
    /// The shared file on disk, if it is not in effect.
    pub(crate) error: Option<Unusable>,
}

impl Configured {
    /// The configurations of a newly discovered project. Problems with the
    /// stored files are returned to be reported; the defaults are then in
    /// effect.
    pub(crate) fn open(
        config: &config::ProjectConfig,
        text: Option<String>,
        project: &Project,
        provider: Option<&dyn ProjectProvider>,
        facts: Value,
        local_folder: Option<&Path>,
    ) -> (Self, Vec<String>) {
        let mut problems = Vec::new();
        let (set, error) = match Set::read(config, project, provider, &facts) {
            Ok(set) => {
                let missing = set
                    .runs
                    .iter()
                    .filter_map(|run| run.missing_target(project));
                problems.extend(missing.map(|reason| kept(&reason)));
                (set, None)
            }
            Err(reason) => {
                let error = format!(
                    "{}: {reason}. The default configurations are in effect.",
                    config::CONFIG_PATH
                );
                problems.push(error.clone());
                let builds = provider.map_or_else(Vec::new, |provider| {
                    provider.default_build_configurations(project)
                });
                let set = Set {
                    builds,
                    runs: Vec::new(),
                };
                let error = Unusable {
                    read: Ok(text.clone()),
                    message: error,
                };
                (set, Some(error))
            }
        };
        let local_path = local_folder.map(|folder| Local::path(folder, &project.root));
        let local = match &local_path {
            Some(path) => {
                let (local, problem) = Local::load(path, &project.root);
                problems.extend(problem);
                local
            }
            None => Local {
                root: project.root.clone(),
                ..Local::default()
            },
        };
        let configured = Self {
            set,
            facts,
            local,
            local_path,
            text,
            error,
        };
        (configured, problems)
    }

    /// Whether `read` is in effect already, or was already reported as unusable.
    fn is_known(&self, read: &SharedRead) -> bool {
        match &self.error {
            Some(unusable) => unusable.read == *read,
            None => read.as_ref().is_ok_and(|text| *text == self.text),
        }
    }

    /// The active build configuration: the chosen one, or the first.
    pub(crate) fn active_build(&self) -> Option<&BuildConfiguration> {
        (self.local.active_build.as_deref())
            .and_then(|name| self.set.build(name))
            .or_else(|| self.set.builds.first())
    }

    /// `build` with the environment values of this machine added.
    pub(crate) fn effective_build(&self, build: &BuildConfiguration) -> BuildConfiguration {
        let mut effective = build.clone();
        if let Some(local) = self.local.build_environment.get(&build.name) {
            effective.environment.extend(local.clone());
        }
        effective
    }

    /// The environment of `run`, with the values of this machine added.
    pub(crate) fn run_environment(&self, run: &RunConfiguration) -> BTreeMap<String, String> {
        let mut environment = run.environment.clone();
        if let Some(local) = self.local.run_environment.get(&run.name) {
            environment.extend(local.clone());
        }
        environment
    }

    /// Names of the variables whose values come from this machine, for
    /// `build` and `run`. Their values are not shown.
    pub(crate) fn local_names(&self, build: Option<&str>, run: Option<&str>) -> BTreeSet<String> {
        let build = build.and_then(|name| self.local.build_environment.get(name));
        let run = run.and_then(|name| self.local.run_environment.get(name));
        (build.into_iter().chain(run))
            .flat_map(|environment| environment.keys().cloned())
            .collect()
    }

    /// Where `run` launches: the directory of this machine, the shared one
    /// under `root`, or `None` for the root.
    pub(crate) fn working_directory(&self, run: &RunConfiguration, root: &Path) -> Option<PathBuf> {
        (self.local.run_directory.get(&run.name).cloned())
            .or_else(|| run.working_directory.as_ref().map(|path| root.join(path)))
    }

    fn save_local(&self) -> Result<(), String> {
        match &self.local_path {
            Some(path) => self.local.save(path),
            None => Ok(()),
        }
    }
}

/// A change to the configurations of the active project. It edits copies
/// and returns a description for the status bar, or why it cannot apply.
pub(crate) type Change<'a> =
    dyn FnOnce(&mut Set, &mut Local, &Project) -> Result<String, String> + 'a;

impl State {
    /// What Run starts without a run configuration: what is selected in
    /// Projects, with its project, such as `bin app (workspace)`.
    fn selection(&self) -> Option<String> {
        let current = self.active.current.as_ref()?;
        Some(ProjectWorkspace::scope_label(
            &current.project,
            &self.active.scope,
        ))
    }
}

impl Session {
    /// Why run configuration `name` cannot run now, if its target is missing.
    fn missing_target(&self, name: &str) -> Option<String> {
        let project = &self.current.as_ref()?.project;
        self.configured.set.run(name)?.missing_target(project)
    }
}

impl ProjectWorkspace {
    /// Returns an extension's local setting for an open project at exactly `root`.
    pub fn local_setting(&self, root: &Path, key: &str) -> Option<String> {
        let state = self.state.borrow();
        let session = state.session_for_root(root)?;
        session.configured.local.extensions.get(key).cloned()
    }

    /// Persists a local extension setting before making it effective and
    /// notifying observers. A stale root or a failed write leaves it unchanged.
    pub fn set_local_setting(
        &self,
        root: &Path,
        key: &str,
        value: String,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        {
            let mut state = self.state.borrow_mut();
            let session = &mut state.active;
            if !session
                .current
                .as_ref()
                .is_some_and(|current| current.project.root == root)
            {
                return Err(CommandError::failed("the active project changed"));
            }
            let configured = &mut session.configured;
            let mut local = configured.local.clone();
            local.extensions.insert(key.to_owned(), value);
            if let Some(path) = &configured.local_path {
                local.save(path).map_err(CommandError::Failed)?;
            }
            configured.local = local;
        }
        self.configurations_changed(cx);
        Ok(())
    }

    /// Rereads the shared file of the active project and applies it if it
    /// changed since it was applied or reported. Returns whether it changed.
    pub(crate) fn reload(&self, cx: &mut CommandContext<'_>) -> bool {
        let read = {
            let state = self.state.borrow();
            let session = &state.active;
            let Some(current) = &session.current else {
                return false;
            };
            let read = config::ProjectConfig::read_optional_text(&current.project.root);
            if session.configured.is_known(&read) {
                return false;
            }
            read
        };
        self.apply_shared(read, cx);
        true
    }

    /// Puts the shared file of the active project, as `read`, in effect. A
    /// file that cannot be used leaves the last valid name and configurations
    /// in effect; the error is reported and kept until the file is fixed.
    pub(super) fn apply_shared(&self, read: SharedRead, cx: &mut CommandContext<'_>) {
        let changed = {
            let mut state = self.state.borrow_mut();
            let session = &mut state.active;
            let Some(ProjectSession { project, provider }) = &mut session.current else {
                return;
            };
            let configured = &mut session.configured;
            let result = (|| {
                let config = match read.clone()? {
                    Some(text) => config::ProjectConfig::parse(&text)?,
                    None if configured.text.is_none() => config::ProjectConfig::new(
                        project.name.clone(),
                        project.provider.clone(),
                        Vec::new(),
                    ),
                    None => return Err(config::LOST_CONFIGURATION.to_owned()),
                };
                if config.provider != project.provider {
                    return Err(format!(
                        "it names the provider `{}`, but the project is open with `{}`; close the project and open the folder again to change it",
                        config.provider, project.provider
                    ));
                }
                let set = Set::read(&config, project, provider.as_deref(), &configured.facts)?;
                Ok((config.name, set))
            })();
            match result {
                Ok((name, set)) => {
                    if project.name != name {
                        Arc::make_mut(project).name = name;
                    }
                    for run in &set.runs {
                        if !configured.set.runs.contains(run)
                            && let Some(reason) = run.missing_target(project)
                        {
                            cx.shell.output().append(kept(&reason), Tone::Warning);
                        }
                    }
                    let changed = set != configured.set;
                    configured.set = set;
                    configured.text = read.expect("valid shared text was read");
                    configured.error = None;
                    changed
                }
                Err(reason) => {
                    let message = format!(
                        "{}: {reason}. The last valid configurations stay in effect.",
                        config::CONFIG_PATH
                    );
                    cx.shell
                        .trace_mut()
                        .record("configuration.invalid", &message);
                    let report = config::unusable(&project.root, &message);
                    cx.shell.output().append(&report, Tone::Warning);
                    cx.shell.set_status(report);
                    configured.error = Some(Unusable { read, message });
                    false
                }
            }
        };
        if changed {
            cx.shell.trace_mut().record("configuration.reloaded", "");
            self.configurations_changed(cx);
        }
    }

    /// Applies `change` to the configurations of the active project, checks
    /// the result, writes the shared file and the local state, and puts it in
    /// effect. If the shared file changed since the user saw it, its new content
    /// is put in effect instead and the change is refused. A configuration renamed
    /// as `renamed` keeps its place in the file. On error nothing changes, in
    /// the files or in effect, unless putting back this machine's state also
    /// fails; then the error says so and what is in effect matches the files.
    pub(crate) fn change(
        &self,
        cx: &mut CommandContext<'_>,
        renamed: Option<(Kind, &str, &str)>,
        change: Box<Change<'_>>,
    ) -> Result<(), CommandError> {
        let changed_on_disk = self.reload(cx);
        let description = {
            let mut state = self.state.borrow_mut();
            let session = &mut state.active;
            let ProjectSession { project, provider } = (session.current.as_ref())
                .ok_or_else(|| CommandError::failed("no project is open"))?;
            let shared = project.root.join(config::CONFIG_PATH);
            if let Some(reason) = cx.shell.file_reservation_reason(&shared, None) {
                return Err(CommandError::failed(reason));
            }
            let configured = &mut session.configured;
            if let Some(error) = &configured.error {
                return Err(CommandError::Failed(format!(
                    "Fix the file first. {}",
                    error.message
                )));
            }
            if changed_on_disk {
                cx.shell.set_status(CHANGED_ON_DISK);
                return Err(CommandError::failed(CHANGED_ON_DISK));
            }
            let (mut set, mut local) = (configured.set.clone(), configured.local.clone());
            let description =
                change(&mut set, &mut local, project).map_err(CommandError::Failed)?;
            set.check(project, provider.as_deref(), &configured.facts)
                .map_err(CommandError::Failed)?;
            // This machine's state is written first: if the shared file then
            // cannot be written, the state it replaced is written back.
            let previous = configured.local.clone();
            let local_changed = local != configured.local;
            if local_changed {
                configured.local = local;
                if let Err(error) = configured.save_local() {
                    // The file is replaced atomically, so it still holds `previous`.
                    configured.local = previous;
                    return Err(CommandError::Failed(error));
                }
            }
            if set != configured.set {
                let written = configurations::write_shared(
                    project,
                    configured.text.as_deref(),
                    &configured.set,
                    &set,
                    renamed,
                );
                match written {
                    Ok(text) => configured.text = Some(text),
                    Err(error) => {
                        if local_changed {
                            let written = std::mem::replace(&mut configured.local, previous);
                            if let Err(restore) = configured.save_local() {
                                // What is in effect follows what is stored.
                                configured.local = written;
                                return Err(CommandError::Failed(format!(
                                    "{error}; this machine's state was already saved and could not be put back: {restore}"
                                )));
                            }
                        }
                        return Err(CommandError::Failed(error));
                    }
                }
            }
            configured.set = set;
            description
        };
        cx.shell
            .trace_mut()
            .record("configuration.changed", &description);
        cx.shell.set_status(description);
        self.configurations_changed(cx);
        Ok(())
    }

    /// Makes the configuration `name` of `kind` the active one; `None`
    /// chooses the selected target instead of a run configuration.
    pub(crate) fn choose(
        &self,
        kind: Kind,
        name: Option<String>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.reload(cx);
        let description = {
            let mut state = self.state.borrow_mut();
            if let (Kind::Run, Some(name)) = (kind, &name)
                && let Some(reason) = state.active.missing_target(name)
            {
                return Err(CommandError::Failed(reason));
            }
            let selection = state.selection().unwrap_or_else(|| "No project".into());
            let configured = &mut state.active.configured;
            let previous = configured.local.clone();
            let description = match (kind, name) {
                (Kind::Build, Some(name)) if configured.set.build(&name).is_some() => {
                    configured.local.active_build = Some(name.clone());
                    format!("Build configuration: {name}")
                }
                (Kind::Run, Some(name)) if configured.set.run(&name).is_some() => {
                    configured.local.active_run = Some(name.clone());
                    format!("Run configuration: {name}")
                }
                (Kind::Run, None) => {
                    configured.local.active_run = None;
                    format!("Run configuration follows the selection: {selection}")
                }
                (_, name) => {
                    return Err(CommandError::Failed(format!(
                        "there is no such configuration: {}",
                        name.unwrap_or_default()
                    )));
                }
            };
            if let Err(error) = configured.save_local() {
                configured.local = previous;
                return Err(CommandError::Failed(error));
            }
            description
        };
        cx.shell
            .trace_mut()
            .record("configuration.selected", &description);
        cx.shell.set_status(description);
        if kind == Kind::Build {
            self.configurations_changed(cx);
        }
        Ok(())
    }

    /// The configurations a selector of `kind` offers, with the active one
    /// marked, and run choices that cannot start marked with the reason. A run
    /// configuration whose target is missing is not offered.
    pub(crate) fn choices(&self, kind: Kind) -> Vec<Choice> {
        let state = self.state.borrow();
        let session = &state.active;
        let configured = &session.configured;
        let choice = |name: &str, selected, unavailable| Choice {
            id: name.to_owned(),
            label: name.to_owned(),
            args: json!({ "name": name }),
            selected,
            unavailable,
        };
        match kind {
            Kind::Build => {
                let active = configured.active_build().map(|build| build.name.as_str());
                (configured.set.builds.iter())
                    .map(|build| choice(&build.name, Some(build.name.as_str()) == active, None))
                    .collect()
            }
            Kind::Run => {
                let active = configured.local.active_run.as_deref();
                let default = Choice {
                    id: "selected-target".into(),
                    label: (state.selection()).map_or_else(
                        || "No project".into(),
                        |selection| format!("Selection: {selection}"),
                    ),
                    args: json!({ "name": null }),
                    selected: active.is_none(),
                    unavailable: Self::supported_in(session, &ActionId::RUN, &session.scope).err(),
                };
                let present = (configured.set.runs.iter())
                    .filter(|run| session.missing_target(&run.name).is_none());
                let configured_runs = present.map(|run| {
                    let unavailable = Self::configured_launch(session, run)
                        .and_then(|(action, launch)| {
                            Self::supported_in(session, &action, &launch.scope)
                        })
                        .err();
                    choice(&run.name, Some(run.name.as_str()) == active, unavailable)
                });
                std::iter::once(default).chain(configured_runs).collect()
            }
        }
    }

    /// Why the active project offers no configurations of `kind`, if it
    /// offers none.
    pub(crate) fn configurations_available(&self, kind: Kind) -> Result<(), String> {
        let state = self.state.borrow();
        let session = &state.active;
        let project = &(session.current.as_ref())
            .ok_or("no project is open; use File > Open Folder")?
            .project;
        if session.configured.set.builds.is_empty() {
            return Err(format!("{} has no build configurations", project.name));
        }
        if kind == Kind::Run
            && !project.units.iter().any(|unit| {
                unit.targets
                    .iter()
                    .any(|target| launchable(project, &unit.id, target))
            })
        {
            return Err(format!("{} has nothing to launch", project.name));
        }
        Ok(())
    }

    /// The active build configuration of the active project, with the
    /// environment values of this machine included.
    pub fn build_configuration(&self) -> Option<BuildConfiguration> {
        let state = self.state.borrow();
        let configured = &state.active.configured;
        configured
            .active_build()
            .map(|build| configured.effective_build(build))
    }

    /// The build configuration in effect for files under `path`: the
    /// active one of the open project with the deepest root above `path`,
    /// with the environment values of this machine included.
    pub fn build_configuration_at(&self, path: &Path) -> Option<BuildConfiguration> {
        self.build_configuration_in(|root| path.starts_with(root))
    }

    /// The active build configuration of the project at exactly this root.
    /// A separate workspace inside an open project has its own configuration.
    pub fn build_configuration_for_root(&self, root: &Path) -> Option<BuildConfiguration> {
        self.build_configuration_in(|project| project == root)
    }

    fn build_configuration_in(
        &self,
        matches: impl Fn(&Path) -> bool,
    ) -> Option<BuildConfiguration> {
        let state = self.state.borrow();
        let session = std::iter::once(&state.active)
            .chain(state.others.values())
            .filter(|session| {
                (session.current.as_ref()).is_some_and(|current| matches(&current.project.root))
            })
            .max_by_key(|session| {
                session
                    .current
                    .as_ref()
                    .map_or(0, |current| current.project.root.as_os_str().len())
            })?;
        let configured = &session.configured;
        configured
            .active_build()
            .map(|build| configured.effective_build(build))
    }

    /// Calls `observer` whenever the build configuration in effect may have
    /// changed: a project opened or closed, another one became active, or
    /// one was edited. The registration ends when the observing module stops.
    pub fn observe_configurations(
        &self,
        cx: &mut ActivationContext<'_>,
        observer: Rc<dyn Fn(&mut CommandContext<'_>)>,
    ) -> Result<(), ActivationError> {
        let key = cx.module().to_string();
        self.observers.register(cx, &key, observer)
    }

    /// Tells every observer that configurations may have changed.
    pub(crate) fn configurations_changed(&self, cx: &mut CommandContext<'_>) {
        self.update_dependency_workspaces(cx);
        self.follow_project_settings(cx);
        for observer in self.observers.values() {
            observer(cx);
        }
    }

    /// Makes the active project's settings file the platform's project
    /// settings, or none when no project is open.
    pub(crate) fn follow_project_settings(&self, cx: &mut CommandContext<'_>) {
        if let Some(settings) = cx.services.get::<Settings>() {
            let root = self.project().map(|project| project.root.clone());
            settings.set_project(root.as_deref(), cx.shell);
        }
    }
}

/// Whether a run configuration can launch `target`.
pub(crate) fn launchable(project: &Project, unit: &str, target: &Target) -> bool {
    matches!(
        target.kind,
        TargetKind::Binary | TargetKind::Example | TargetKind::Test
    ) && !project.workspace.as_ref().is_some_and(|workspace| {
        workspace
            .non_executable_examples
            .contains(&(unit.into(), target.id.clone()))
    })
}
