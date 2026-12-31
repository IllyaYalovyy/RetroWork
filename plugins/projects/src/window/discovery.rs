//! Opens folders as projects, each with a session of its own.

use retrowork_host::work::Told;

use super::*;
pub(super) use crate::discovery::{OpenMode, ProjectPaths};
use crate::{
    ProjectProvider,
    discovery::{Creates, Found, GoOn, Looked, NewProject, OpenFolder, Refused},
};
use configurations::{Local, ReadLocal};
use configured::Configured;

/// How many packages a project may have for all of them to be open in the tree
/// from the start. The names of more than these would not fit on the screen with
/// all their targets between them.
const OPEN_UNITS: usize = 5;

/// What the user can do after a folder did not open.
const RECOVERY: &str =
    "Fix this and choose Retry Discovery in Project Health, or use File > Open Folder again.";

/// The folder that is being opened. There is only one at a time.
pub(super) struct Discovery {
    /// Names the failure in Project Health, should this fail.
    generation: u64,
    pub(super) directory: PathBuf,
    mode: OpenMode,
    /// The failure that this replaces when it ends.
    retry: Option<u64>,
    step: Step,
}

/// What a folder is called, or its path if it has no name.
pub(super) fn folder_name(folder: &Path) -> String {
    folder.file_name().map_or_else(
        || folder.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// What opening a folder waits for. Dropping it ends that.
enum Step {
    /// Looks at the folder.
    Looking(Running<GoOn>),
    /// Makes the configuration of the project, which cannot be stopped any more.
    Creating(#[expect(dead_code, reason = "ends the work when the window closes")] Running<GoOn>),
    /// Reads what this computer keeps for the project.
    Reading(#[expect(dead_code, reason = "ends the work when the window closes")] Running),
}

/// What this computer keeps for a project, or why it cannot be read.
type LocalRead = Result<Local, String>;

impl ProjectWorkspace {
    /// Starts to open the folder that the user typed.
    pub(super) fn open(&self, text: &str, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(CommandError::failed("type the directory of a project"));
        }
        self.open_folder(text.into(), cx)
    }

    /// Opens a folder as a project. `~` is the home folder of the user, and a path that
    /// is not absolute starts at the working folder. This fails while another one is
    /// being opened.
    pub fn open_folder(
        &self,
        folder: PathBuf,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        files::show_tree(cx.shell);
        self.open_directory(folder, OpenMode::Folder, None, cx)
    }

    /// Makes a configuration for a project that was just generated, and opens it. Its
    /// files stay if that fails.
    pub fn import_created(&self, directory: PathBuf, cx: &mut CommandContext<'_>) {
        files::show_tree(cx.shell);
        if let Err(error) = self.open_directory(directory.clone(), OpenMode::Created, None, cx) {
            self.report_creation_open_failure(&directory, &error.to_string(), cx);
        }
    }

    /// Starts to open a folder. `retry` is the failure in Project Health that is tried
    /// again.
    pub(super) fn open_directory(
        &self,
        directory: PathBuf,
        mode: OpenMode,
        retry: Option<u64>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if self.is_discovering() {
            return Err(CommandError::failed("project discovery is already running"));
        }
        let shown = directory.display().to_string();
        cx.shell.set_status(format!("Opening project {shown}…"));
        cx.shell.trace_mut().record("project.discovering", shown);
        let providers = self.registry.providers();
        let look = OpenFolder {
            folder: directory.as_path().into(),
            mode,
            open: self.open_roots(),
            providers: providers.iter().map(|it| it.id().to_owned()).collect(),
            selected: self.restoring_selection().flatten(),
        };
        let looking = cx.services.host().start(look, |told, cx| {
            let Some(workspace) = cx.services.get::<ProjectWorkspace>() else {
                return;
            };
            match told {
                Told::Event(Creates) => workspace.let_create(),
                Told::Ended(looked) => workspace.looked(looked, cx),
            }
        });
        let mut state = self.state.borrow_mut();
        state.next_discovery += 1;
        state.open_error = None;
        state.pending = Some(Discovery {
            generation: state.next_discovery,
            directory,
            mode,
            retry,
            step: Step::Looking(looking),
        });
        Ok(())
    }

    /// The folders of all open projects.
    fn open_roots(&self) -> BTreeSet<PathBuf> {
        let state = self.state.borrow();
        (std::iter::once(&state.active).chain(state.others.values()))
            .filter_map(|session| Some(session.project()?.root.clone()))
            .collect()
    }

    /// Lets the folder get its configuration. From here on this comes to its end.
    fn let_create(&self) {
        let mut state = self.state.borrow_mut();
        if let Some(mut pending) = state.pending.take() {
            if let Step::Looking(looking) = pending.step {
                looking.send(GoOn);
                pending.step = Step::Creating(looking);
            }
            state.pending = Some(pending);
        }
    }

    /// Stops opening a folder, if one is being opened and this is still possible.
    /// Returns whether one is.
    pub(super) fn stop_discovery(&self, cx: &mut CommandContext<'_>) -> bool {
        let mut state = self.state.borrow_mut();
        let Some(pending) = &state.pending else {
            return false;
        };
        if !matches!(pending.step, Step::Looking(_)) {
            cx.shell.set_status("Finishing opening the folder");
            return true;
        }
        let stopped = state.pending.take().expect("checked above");
        drop(state);
        let directory = &stopped.directory;
        if stopped.mode == OpenMode::Created {
            self.report_creation_open_failure(directory, "opening was cancelled", cx);
        } else {
            cx.shell.set_status("Project discovery cancelled");
        }
        cx.shell
            .trace_mut()
            .record("project.cancelled", directory.display().to_string());
        self.stop_restoring(cx);
        true
    }

    /// Goes on with what the folder has.
    fn looked(&self, looked: Looked, cx: &mut CommandContext<'_>) {
        let Some(mut pending) = self.state.borrow_mut().pending.take() else {
            return;
        };
        // Recent Projects knows a missing folder by its former path.
        if let Some(folder) = looked.folder
            && (looked.found.is_ok() || pending.mode != OpenMode::Recent)
        {
            pending.directory = folder.into();
        }
        match looked.found {
            Ok(Found::Open) => {
                self.has_opened(&pending);
                self.focus(&pending.directory, cx);
                self.restore_next(cx);
            }
            Ok(Found::New(new)) => self.read_local(pending, *new, cx),
            Err(refused) => {
                self.refused(&pending, &refused, cx);
                self.restore_next(cx);
            }
        }
    }

    /// Reads what this computer keeps for a new project, and then shows it.
    fn read_local(&self, mut pending: Discovery, new: NewProject, cx: &mut CommandContext<'_>) {
        let root = new.project.root.clone();
        let path = (self.local_state.as_deref()).map(|folder| Local::path(folder, &root));
        let kept = self.kept_local.borrow().get(&root).cloned();
        if let Some(local) = kept {
            return self.opened(&pending, new, path, Ok(local), cx);
        }
        let Some(path) = path else {
            let local = Local {
                root,
                ..Local::default()
            };
            return self.opened(&pending, new, None, Ok(local), cx);
        };
        let read = ReadLocal {
            path: path.clone(),
            root,
        };
        let reading = cx.services.own_host().ask(read, move |local, cx| {
            let Some(workspace) = cx.services.get::<ProjectWorkspace>() else {
                return;
            };
            let pending = workspace.state.borrow_mut().pending.take();
            if let Some(pending) = pending {
                workspace.opened(&pending, new, Some(path), local, cx);
            }
        });
        pending.step = Step::Reading(reading);
        self.state.borrow_mut().pending = Some(pending);
    }

    /// Shows a project that was found.
    fn opened(
        &self,
        pending: &Discovery,
        new: NewProject,
        local_path: Option<PathBuf>,
        local: LocalRead,
        cx: &mut CommandContext<'_>,
    ) {
        let id = &new.project.provider;
        let provider = (self.registry.providers().into_iter()).find(|it| it.id() == id);
        if provider.is_none() && id != works::FILES_ONLY {
            let reason = format!("the project provider `{id}` is not installed any more");
            self.refused(pending, &reason.into(), cx);
        } else {
            let restoring = self.restoring_selection();
            self.has_opened(pending);
            self.install(new, provider, local_path, local, restoring, cx);
        }
        self.restore_next(cx);
    }

    /// Remembers a project that is open now, and forgets its earlier failures.
    fn has_opened(&self, pending: &Discovery) {
        if self.restoring_selection().is_none() {
            self.remember(&pending.directory);
        }
        self.forget_failures(pending);
    }

    /// Takes the earlier failures to open the same folder out of Project Health.
    fn forget_failures(&self, pending: &Discovery) {
        (self.state.borrow_mut().discovery_failures).retain(|failed| {
            Some(failed.generation) != pending.retry && failed.directory != pending.directory
        });
    }

    /// Tells why a folder was not opened.
    fn refused(&self, pending: &Discovery, refused: &Refused, cx: &mut CommandContext<'_>) {
        let directory = &pending.directory;
        if pending.mode == OpenMode::Recent {
            let problem = match refused {
                Refused::Missing(_) => Some("no longer exists"),
                Refused::NoProject => Some("is no longer a configured project"),
                Refused::Failed(_) => None,
            };
            if let Some(problem) = problem {
                self.forget_failures(pending);
                return self.forget_recent(directory, problem, cx);
            }
        }
        let reason = refused.to_string();
        self.record_discovery_failure(
            pending.generation,
            pending.retry,
            directory.clone(),
            pending.mode,
            &reason,
        );
        if self.restoring_selection().is_some() {
            self.skip_restored(directory, &reason, cx);
        } else if pending.mode == OpenMode::Created {
            self.report_creation_open_failure(directory, &reason, cx);
        } else {
            let directory = directory.display();
            self.report_open_error(
                format!("Cannot open {directory}:\n{reason}\n{RECOVERY}"),
                cx,
            );
        }
    }

    fn report_creation_open_failure(
        &self,
        directory: &Path,
        reason: &str,
        cx: &mut CommandContext<'_>,
    ) {
        self.report_open_error(
            format!(
                "Created {}, but could not open it:\n{reason}\n{RECOVERY}",
                directory.display()
            ),
            cx,
        );
    }

    fn report_open_error(&self, message: String, cx: &mut CommandContext<'_>) {
        cx.shell.trace_mut().record("project.failed", &message);
        cx.shell.report_failure(&message);
        self.state.borrow_mut().open_error = Some(message);
    }

    /// Goes to the project at `root`, which is open, unless it was closed meanwhile.
    fn focus(&self, root: &Path, cx: &mut CommandContext<'_>) {
        {
            let mut state = self.state.borrow_mut();
            let Some(id) = state.session_for_root(root).map(|session| session.id) else {
                return;
            };
            state.activate(id).expect("the existing session was found");
        }
        cx.shell.set_status("Project is already open");
        self.follow_project_settings(cx);
        let root = root.to_owned();
        self.shared.look();
        self.shared.when_looked(cx, move |cx| {
            let Some(workspace) = cx.services.get::<Self>() else {
                return;
            };
            let state = workspace.state.borrow();
            let session = state.session_for_root(&root);
            if let Some(unusable) = session.and_then(|it| it.configured.error.as_ref()) {
                cx.shell
                    .set_status(super::configuration_set::unusable(&root, &unusable.message));
            }
        });
    }

    /// Makes a new project the active one. `restoring` holds the saved selection when
    /// the project comes from the last session.
    fn install(
        &self,
        new: NewProject,
        provider: Option<Arc<dyn ProjectProvider>>,
        local_path: Option<PathBuf>,
        local: LocalRead,
        restoring: Option<Option<String>>,
        cx: &mut CommandContext<'_>,
    ) {
        let NewProject {
            project,
            paths,
            facts,
            configuration,
            watch,
            tree,
        } = new;
        let shared = project.root.join(config::CONFIG_PATH);
        self.shared.follow(&shared, configuration.clone());
        let (mut configured, mut problems) =
            Configured::open(configuration, &project, provider.as_deref(), facts);
        configured.local = local.unwrap_or_else(|problem| {
            problems.push(problem);
            Local {
                root: project.root.clone(),
                ..Local::default()
            }
        });
        configured.local_path = local_path;
        // After a restart, the window has brought back its tabs itself.
        self.reopen_tabs(&mut configured, restoring.is_none(), cx.shell);
        let message = format!(
            "Opened {} ({} {}, {})",
            project.name,
            project.units.len(),
            if project.units.len() == 1 {
                "unit"
            } else {
                "units"
            },
            provider
                .as_ref()
                .map_or("Files", |provider| provider.name())
        );
        cx.shell.trace_mut().record("project.opened", &project.name);
        cx.shell.set_status(message);
        for problem in problems {
            cx.shell.output().append(problem, Tone::Warning);
        }
        let navigation = navigation::Navigation::of(&project.root, tree);
        let mut collapsed = navigation.open_directories();
        if project.units.len() > OPEN_UNITS {
            collapsed.extend(project.units.iter().map(|unit| unit_node(&unit.id)));
        }
        let mut state = self.state.borrow_mut();
        state.next_id += 1;
        let id = state.next_id;
        let next = Session {
            collapsed,
            navigation,
            id,
            paths,
            refresh: refresh::Refresh::watching(id, watch, cx),
            current: Some(ProjectSession {
                project: Arc::new(project),
                provider,
            }),
            selected: Some(format!("p{id}/project")),
            configured,
            ..Session::default()
        };
        let previous = std::mem::replace(&mut state.active, next);
        if previous.current.is_some() {
            state.others.insert(previous.id, previous);
        }
        drop(state);
        if let Some(selected) = restoring {
            self.restored(id, selected, cx);
        }
        self.configurations_changed(cx);
    }
}
