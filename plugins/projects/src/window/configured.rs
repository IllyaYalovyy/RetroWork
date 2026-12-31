//! The configurations of each open project: which are in effect, which are
//! active, and how changes are checked, stored and announced.

use super::*;
use config::{CONFIG_PATH, LogicalRoot, ProjectConfig};
use configuration_set::{Set, SharedChange};
use configurations::{KeepLocal, Kind, Launched, Local, SaveLocal};
use retrowork_host::work::Told;
use serde_json::{Value, json};

use crate::{
    ActionId, BuildConfiguration, Project, ProjectProvider, Scope,
    window::configuration_set::launchable,
};

/// The text of a shared file, `None` when there is no file, or why it cannot
/// be read.
pub(crate) type SharedRead = Result<Option<String>, String>;

/// Tells the user why a configuration cannot run now, and that it is kept.
pub(crate) fn kept(reason: &str) -> String {
    format!("{CONFIG_PATH}: {reason}. It is kept.")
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
    /// The files and folders that Projects shows, if the shared file names them.
    pub(crate) roots: Vec<LogicalRoot>,
    /// Provider values that build settings are checked against.
    pub(crate) facts: Value,
    pub(crate) local: Local,
    /// The local state file; `None` keeps local state in memory only.
    pub(crate) local_path: Option<PathBuf>,
    /// The shared text that is in effect, or that the project opened with. `None` for a
    /// project without shared metadata.
    pub(crate) text: Option<String>,
    /// The shared file on disk, if it is not in effect.
    pub(crate) error: Option<Unusable>,
}

/// What a change of the configurations replaces, as long as it can be taken back.
struct Former {
    set: Set,
    text: Option<String>,
    local: Local,
    /// What the change has made of the choices for this computer.
    changed_local: Local,
}

impl Configured {
    /// The configurations of a new project whose shared file has this `text`, without
    /// what this computer keeps. Also returns the problems to report; the usual
    /// configurations are in effect when the file cannot be used.
    pub(crate) fn open(
        text: Option<String>,
        project: &Project,
        provider: Option<&dyn ProjectProvider>,
        facts: Value,
    ) -> (Self, Vec<String>) {
        let mut configured = Self {
            facts,
            text,
            ..Self::default()
        };
        let config = match &configured.text {
            Some(text) => ProjectConfig::parse(text),
            None => Ok(ProjectConfig::of(project)),
        };
        let set = config.and_then(|config| {
            configured.roots.clone_from(&config.roots);
            Set::read(&config, project, provider, &configured.facts)
        });
        let problems = match set {
            Ok(set) => {
                let missing = set.missing(project);
                let problems = missing.iter().map(|reason| kept(reason)).collect();
                configured.set = set;
                problems
            }
            Err(reason) => {
                let message =
                    format!("{CONFIG_PATH}: {reason}. The default configurations are in effect.");
                configured.set.builds = provider.map_or_else(Vec::new, |provider| {
                    provider.default_build_configurations(project)
                });
                configured.error = Some(Unusable {
                    read: Ok(configured.text.clone()),
                    message: message.clone(),
                });
                vec![message]
            }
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

    /// The variables of `launched`, with the values of this machine added.
    pub(crate) fn environment(&self, launched: Launched<'_>) -> BTreeMap<String, String> {
        let mut environment = launched.environment.clone();
        if let Some(local) = self.local.environments(launched.kind).get(launched.name) {
            environment.extend(local.clone());
        }
        environment
    }

    /// Names of the variables whose values come from this machine, for
    /// `build` and `launched`. Their values are not shown.
    pub(crate) fn local_names(
        &self,
        build: Option<&str>,
        launched: Option<Launched<'_>>,
    ) -> BTreeSet<String> {
        let build = build.map(|name| (Kind::Build, name));
        let launched = launched.map(|launched| (launched.kind, launched.name));
        (build.into_iter().chain(launched))
            .filter_map(|(kind, name)| self.local.environments(kind).get(name))
            .flat_map(|environment| environment.keys().cloned())
            .collect()
    }

    /// Where `launched` starts: the directory of this machine, the shared one
    /// under `root`, or `None` for the usual one.
    pub(crate) fn working_directory(&self, launched: Launched<'_>, root: &Path) -> Option<PathBuf> {
        (self.local.directory(launched.kind, launched.name).cloned())
            .or_else(|| launched.working_directory.map(|path| root.join(path)))
    }
}

/// A change to the configurations of the active project. It edits copies
/// and returns a description for the status bar, or why it cannot apply.
pub(crate) type Change<'a> =
    dyn FnOnce(&mut Set, &mut Local, &Project) -> Result<String, String> + 'a;

impl State {
    /// What Run and Test start without a configuration of their own: what is selected in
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
    /// Why the configuration `name` cannot run now, if it names what the project does not
    /// have.
    fn missing(&self, kind: Kind, name: &str) -> Option<String> {
        let project = &self.current.as_ref()?.project;
        let set = &self.configured.set;
        match kind {
            Kind::Build => None,
            Kind::Run => set.run(name)?.missing_target(project),
            Kind::Test => set.test(name)?.problem(project),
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

    /// Changes a local extension setting of the active project, whose root has to be
    /// `root`, and tells the observers. This counts at once, and the setting is saved.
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
            if session.project().is_none_or(|project| project.root != root) {
                return Err(CommandError::failed("the active project changed"));
            }
            let configured = &mut session.configured;
            configured.local.extensions.insert(key.to_owned(), value);
            self.keep_local(
                configured.local_path.as_deref(),
                &configured.local,
                cx.shell,
            );
        }
        self.configurations_changed(cx);
        Ok(())
    }

    /// Starts to follow the shared files of the open projects and to save what this
    /// computer keeps for them.
    pub(crate) fn keep_configurations(&self, cx: &ActivationContext<'_>) {
        self.shared.start(&cx.host(), |cx| {
            if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
                workspace.shared_changed(cx);
            }
        });
        if self.local_state.is_some() {
            let keeper = cx.own_host().start(KeepLocal, |told, cx| {
                if let Told::Event(reason) | Told::Ended(Err(reason)) = told {
                    tell_unsaved(&reason, cx.shell);
                }
            });
            self.local.replace(Some(keeper));
        }
    }

    /// Keeps what this computer has for a project while the window is open, and saves it in
    /// the file at `path`, if it has one.
    pub(crate) fn keep_local(&self, path: Option<&Path>, local: &Local, shell: &mut Shell) {
        (self.kept_local.borrow_mut()).insert(local.root.clone(), local.clone());
        let Some(path) = path else { return };
        let save = SaveLocal {
            path: path.to_owned(),
            local: local.clone(),
        };
        if !(self.local.borrow().as_ref()).is_some_and(|keeper| keeper.send(save)) {
            tell_unsaved("nothing saves them any more", shell);
        }
    }

    /// The shared file of the project at `root`, with what the window has changed.
    fn shared_text(&self, root: &Path) -> SharedRead {
        self.shared.text(&root.join(CONFIG_PATH)).transpose()
    }

    /// Puts the shared files in effect that other programs have changed.
    fn shared_changed(&self, cx: &mut CommandContext<'_>) {
        let changed: Vec<_> = {
            let state = self.state.borrow();
            let sessions = std::iter::once(&state.active).chain(state.others.values());
            sessions
                .filter_map(|session| {
                    let read = self.shared_text(&session.project()?.root);
                    (!session.configured.is_known(&read)).then_some((session.id, read))
                })
                .collect()
        };
        for (id, read) in changed {
            self.apply_shared(id, read, cx);
        }
    }

    /// Puts the shared file of a project, as `read`, in effect. A file that cannot be
    /// used leaves the last valid name and configurations in effect; the error is
    /// reported and kept until the file is fixed.
    fn apply_shared(&self, id: u64, read: SharedRead, cx: &mut CommandContext<'_>) {
        let changed = {
            let mut state = self.state.borrow_mut();
            let Some(session) = state.session_mut(id) else {
                return;
            };
            let Some(ProjectSession { project, provider }) = &mut session.current else {
                return;
            };
            let configured = &mut session.configured;
            let result = (|| {
                let config = match read.clone()? {
                    Some(text) => ProjectConfig::parse(&text)?,
                    None if configured.text.is_none() => ProjectConfig::of(project),
                    None => return Err(configuration_set::LOST_CONFIGURATION.to_owned()),
                };
                if config.provider != project.provider {
                    return Err(format!(
                        "it names the provider `{}`, but the project is open with `{}`; close the project and open the folder again to change it",
                        config.provider, project.provider
                    ));
                }
                let set = Set::read(&config, project, provider.as_deref(), &configured.facts)?;
                Ok((config, set))
            })();
            match result {
                Ok((config, set)) => {
                    let is_renamed = project.name != config.name;
                    if is_renamed {
                        Arc::make_mut(project).name = config.name;
                    }
                    if configured.roots != config.roots {
                        configured.roots = config.roots;
                        session.refresh.want_tree();
                    }
                    let known = configured.set.missing(project);
                    for reason in set.missing(project) {
                        if !known.contains(&reason) {
                            cx.shell.output().append(kept(&reason), Tone::Warning);
                        }
                    }
                    let is_right_again = configured.error.take().is_some();
                    if is_right_again {
                        let root = project.root.display();
                        let status = format!("The configuration of {root} is used again");
                        cx.shell.set_status(status);
                    }
                    let changed = is_renamed || is_right_again || set != configured.set;
                    configured.set = set;
                    configured.text = read.expect("valid shared text was read");
                    changed
                }
                Err(reason) => {
                    let message = format!(
                        "{CONFIG_PATH}: {reason}. The last valid configurations stay in effect."
                    );
                    cx.shell
                        .trace_mut()
                        .record("configuration.invalid", &message);
                    let report = configuration_set::unusable(&project.root, &message);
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

    /// Applies `change` to the configurations of the active project, checks the result
    /// and puts it in effect. The shared file and what this computer keeps are written
    /// afterwards; if the shared file cannot be, the user is told, and both are as
    /// before. A configuration renamed as `renamed` keeps its place in the file.
    pub(crate) fn change(
        &self,
        cx: &mut CommandContext<'_>,
        renamed: Option<(Kind, &str, &str)>,
        change: Box<Change<'_>>,
    ) -> Result<(), CommandError> {
        let description = {
            let mut state = self.state.borrow_mut();
            let session = &mut state.active;
            let id = session.id;
            let ProjectSession { project, provider } = (session.current.as_ref())
                .ok_or_else(|| CommandError::failed("no project is open"))?;
            let shared = project.root.join(CONFIG_PATH);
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
            let (mut set, mut local) = (configured.set.clone(), configured.local.clone());
            let description =
                change(&mut set, &mut local, project).map_err(CommandError::Failed)?;
            set.check(project, provider.as_deref(), &configured.facts)
                .map_err(CommandError::Failed)?;
            if set != configured.set {
                let shared_change = SharedChange {
                    empty: (ProjectConfig::of(project).to_text()).map_err(CommandError::Failed)?,
                    before: configured.set.clone(),
                    after: set.clone(),
                    renamed: renamed.map(|(kind, old, new)| (kind, old.into(), new.into())),
                };
                let former = Former {
                    set: configured.set.clone(),
                    text: configured.text.clone(),
                    local: configured.local.clone(),
                    changed_local: local.clone(),
                };
                (self.shared)
                    .change_or(
                        &shared,
                        move |text| shared_change.apply(text),
                        move |cx| {
                            if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
                                workspace.put_back(id, former, cx);
                            }
                        },
                    )
                    .map_err(CommandError::Failed)?;
                configured.text = self
                    .shared_text(&project.root)
                    .expect("the text that was just changed");
                configured.set = set;
            }
            if local != configured.local {
                configured.local = local;
                self.keep_local(
                    configured.local_path.as_deref(),
                    &configured.local,
                    cx.shell,
                );
            }
            description
        };
        cx.shell
            .trace_mut()
            .record("configuration.changed", &description);
        cx.shell.set_status(description);
        self.configurations_changed(cx);
        Ok(())
    }

    /// Gives a project the configurations again that it had before a change of its
    /// shared file, which could not be written. Choices that the user has made since
    /// then stay.
    fn put_back(&self, id: u64, former: Former, cx: &mut CommandContext<'_>) {
        {
            let mut state = self.state.borrow_mut();
            let Some(session) = state.session_mut(id) else {
                return;
            };
            let configured = &mut session.configured;
            configured.set = former.set;
            configured.text = former.text;
            let local = configured.local.clone();
            (configured.local).take_back(former.local, &former.changed_local);
            if configured.local != local {
                self.keep_local(
                    configured.local_path.as_deref(),
                    &configured.local,
                    cx.shell,
                );
            }
        }
        self.configurations_changed(cx);
    }

    /// Makes the configuration `name` of `kind` the active one; `None`
    /// chooses what is selected in Projects instead of a run or test configuration.
    pub(crate) fn choose(
        &self,
        kind: Kind,
        name: Option<String>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let description = {
            let mut state = self.state.borrow_mut();
            if let Some(reason) = name
                .as_ref()
                .and_then(|name| state.active.missing(kind, name))
            {
                return Err(CommandError::Failed(reason));
            }
            let selection = state.selection().unwrap_or_else(|| "No project".into());
            let configured = &mut state.active.configured;
            let word = match kind {
                Kind::Build => "Build",
                Kind::Run => "Run",
                Kind::Test => "Test",
            };
            let description = match &name {
                Some(name) if configured.set.has(kind, name) => {
                    format!("{word} configuration: {name}")
                }
                None if kind != Kind::Build => {
                    format!("{word} configuration follows the selection: {selection}")
                }
                _ => {
                    return Err(CommandError::Failed(format!(
                        "there is no such configuration: {}",
                        name.unwrap_or_default()
                    )));
                }
            };
            *configured.local.active_mut(kind) = name;
            self.keep_local(
                configured.local_path.as_deref(),
                &configured.local,
                cx.shell,
            );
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
    /// marked, and those that cannot start marked with the reason. The first run and test
    /// choice is what is selected in Projects. A configuration that names what the project
    /// does not have is not offered.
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
            Kind::Run | Kind::Test => {
                let active = configured.local.active(kind);
                let action = match kind {
                    Kind::Test => ActionId::TEST,
                    _ => ActionId::RUN,
                };
                let default = Choice {
                    id: "selected-target".into(),
                    label: (state.selection()).map_or_else(
                        || "No project".into(),
                        |selection| format!("Selection: {selection}"),
                    ),
                    args: json!({ "name": null }),
                    selected: active.is_none(),
                    unavailable: Self::supported_in(session, &action, &session.scope).err(),
                };
                let present = (configured.set.names(kind).into_iter())
                    .filter(|name| session.missing(kind, name).is_none());
                let own = present.map(|name| {
                    let launch = match kind {
                        Kind::Test => Self::configured_test(session, name),
                        _ => Self::configured_run(session, name),
                    };
                    let unavailable = launch
                        .and_then(|(action, launch)| {
                            Self::supported_in(session, &action, &launch.scope)
                        })
                        .err();
                    choice(name, Some(name) == active, unavailable)
                });
                std::iter::once(default).chain(own).collect()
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
        if kind == Kind::Test {
            return Self::supported_in(session, &ActionId::TEST, &Scope::Project);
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
            let _ = observer.call_with(cx, |observe, cx| observe(cx));
        }
    }

    /// Makes the active project's settings file the platform's project
    /// settings, or none when no project is open.
    pub(crate) fn follow_project_settings(&self, cx: &mut CommandContext<'_>) {
        if let Some(settings) = cx.services.get::<Settings>() {
            let root = self.project().map(|project| project.root.clone());
            settings.set_project(root.as_deref());
        }
    }
}

fn tell_unsaved(reason: &str, shell: &mut Shell) {
    shell.report_failure(format!(
        "The choices for this computer count only until RetroWork closes: {reason}"
    ));
}
