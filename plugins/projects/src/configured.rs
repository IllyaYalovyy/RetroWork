//! The configurations of each open project: which are in effect, which are
//! active, and how changes are checked, stored and announced.

use super::*;
use configurations::{Kind, Local, Set};
use serde_json::{Value, json};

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
    /// The last shared configuration text, if the project has shared metadata.
    pub(crate) text: Option<String>,
    /// Why the shared file on disk is not in effect, if it is not.
    pub(crate) error: Option<String>,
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
        let (set, error) = match Set::read(config, project, provider, &facts, Some(&mut problems)) {
            Ok(set) => (set, None),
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
    /// Names what Run starts without a run configuration, and its project when
    /// another open project has a package or target of the same name.
    fn selected_target_label(&self) -> String {
        let Some(current) = &self.active.current else {
            return "Selected target".into();
        };
        let project = &current.project;
        let name = ProjectWorkspace::describe(project, &self.active.scope);
        let has_twin = |other: &Project| match &self.active.scope {
            Scope::Project => false,
            Scope::Unit(_) => other.units.iter().any(|unit| unit.name == name),
            Scope::Target { .. } => other
                .units
                .iter()
                .flat_map(|unit| &unit.targets)
                .any(|target| target.label() == name),
        };
        let shared = self
            .others
            .values()
            .filter_map(|session| session.current.as_ref())
            .any(|other| has_twin(&other.project));
        if shared {
            format!("Selected target: {name} ({})", project.name)
        } else {
            format!("Selected target: {name}")
        }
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

    /// Rereads the shared file of the active project if its text changed.
    /// A file with errors leaves the last valid configurations in effect;
    /// the error is reported and kept until the file is fixed.
    pub(crate) fn reload(&self, cx: &mut CommandContext<'_>) {
        let changed = {
            let mut state = self.state.borrow_mut();
            let session = &mut state.active;
            if session.argument_saves.idle().is_err() {
                return;
            }
            let Some(ProjectSession { project, provider }) = &session.current else {
                return;
            };
            let configured = &mut session.configured;
            if provider.is_none() {
                return;
            }
            let read = config::ProjectConfig::read_optional_text(&project.root);
            if read.as_ref().is_ok_and(|text| *text == configured.text) {
                return;
            }
            let result = read.and_then(|text| {
                let text = text.ok_or(config::MISSING_CONFIGURATION)?;
                let config = config::ProjectConfig::parse(configured.text.insert(text))?;
                Set::read(
                    &config,
                    project,
                    provider.as_deref(),
                    &configured.facts,
                    None,
                )
            });
            match result {
                Ok(set) => {
                    let changed = set != configured.set;
                    configured.set = set;
                    configured.error = None;
                    session
                        .argument_saves
                        .configurations_changed(&configured.set, None);
                    changed
                }
                Err(reason) => {
                    let error = format!(
                        "{}: {reason}. The last valid configurations stay in effect.",
                        config::CONFIG_PATH
                    );
                    cx.shell.trace_mut().record("configuration.invalid", &error);
                    cx.shell.output().append(&error, Tone::Warning);
                    cx.shell.set_status(error.clone());
                    configured.error = Some(error);
                    false
                }
            }
        };
        if changed {
            cx.shell.trace_mut().record("configuration.reloaded", "");
            self.configurations_changed(cx);
        }
    }

    /// Applies `change` to the configurations of the active project after
    /// rereading its shared file, checks the result, writes the shared file
    /// and the local state, and puts it in effect. A configuration renamed
    /// as `renamed` keeps its place in the file. On error nothing changes, in
    /// the files or in effect, unless putting back this machine's state also
    /// fails; then the error says so and what is in effect matches the files.
    pub(crate) fn change(
        &self,
        cx: &mut CommandContext<'_>,
        renamed: Option<(Kind, &str, &str)>,
        change: Box<Change<'_>>,
    ) -> Result<(), CommandError> {
        self.state
            .borrow()
            .active
            .argument_saves
            .idle()
            .map_err(CommandError::Failed)?;
        self.reload(cx);
        let description = {
            let mut state = self.state.borrow_mut();
            let session = &mut state.active;
            let ProjectSession { project, provider } = (session.current.as_ref())
                .ok_or_else(|| CommandError::failed("no project is open"))?;
            let configured = &mut session.configured;
            if let Some(error) = &configured.error {
                return Err(CommandError::Failed(format!("Fix the file first. {error}")));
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
                if let Err(error) = configurations::write_shared(&project.root, &set, renamed) {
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
                configured.text = config::ProjectConfig::read_text(&project.root).ok();
            }
            configured.set = set;
            session
                .argument_saves
                .configurations_changed(&configured.set, renamed);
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
        self.state
            .borrow()
            .active
            .argument_saves
            .idle()
            .map_err(CommandError::Failed)?;
        self.reload(cx);
        let description = {
            let mut state = self.state.borrow_mut();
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
                    "Run configuration: Selected target".to_owned()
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
    /// marked.
    pub(crate) fn choices(&self, kind: Kind) -> Vec<Choice> {
        let state = self.state.borrow();
        let configured = &state.active.configured;
        let choice = |name: &str, selected| Choice {
            id: name.to_owned(),
            label: name.to_owned(),
            args: json!({ "name": name }),
            selected,
        };
        match kind {
            Kind::Build => {
                let active = configured.active_build().map(|build| build.name.as_str());
                (configured.set.builds.iter())
                    .map(|build| choice(&build.name, Some(build.name.as_str()) == active))
                    .collect()
            }
            Kind::Run => {
                let active = configured.local.active_run.as_deref();
                let default = Choice {
                    id: "selected-target".into(),
                    label: state.selected_target_label(),
                    args: json!({ "name": null }),
                    selected: active.is_none(),
                };
                std::iter::once(default)
                    .chain(
                        (configured.set.runs.iter())
                            .map(|run| choice(&run.name, Some(run.name.as_str()) == active)),
                    )
                    .collect()
            }
        }
    }

    /// Why the active project offers no configurations of `kind`, if it
    /// offers none.
    pub(crate) fn configurations_available(&self, kind: Kind) -> Result<(), String> {
        let state = self.state.borrow();
        let session = &state.active;
        let project = &(session.current.as_ref())
            .ok_or("no project is open; use File > Open Project")?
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
