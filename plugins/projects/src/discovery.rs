//! Project detection, initialization and opening independent sessions.

use super::*;
use retrowork_host::work::Cancellation;
use retrowork_platform::here;

/// Logical workspace paths grouped by canonical backing file.
pub(super) type PathBindings = BTreeMap<PathBuf, BTreeSet<PathBuf>>;

/// Logical paths grouped by the backing files used during discovery.
#[derive(Clone, Default)]
pub(super) struct ProjectPaths {
    pub manifests: PathBindings,
    pub targets: PathBindings,
    /// Package boundaries discovered on the worker, including nested projects outside membership.
    pub cargo_boundaries: refresh::CargoBoundaries,
}

/// How many packages a project may have for all of them to be open in the tree
/// from the start. The names of more than these would not fit on the screen with
/// all their targets between them.
const OPEN_UNITS: usize = 5;

/// Validated project data ready to become a workspace session.
struct Discovered {
    project: Project,
    paths: ProjectPaths,
    provider: Option<Arc<dyn ProjectProvider>>,
    watch: refresh::InitialWatch,
    navigation: navigation::Navigation,
    configured: configured::Configured,
    /// Problems with stored configurations, to report once opened.
    problems: Vec<String>,
}

/// What the worker found at the chosen folder.
enum Found {
    /// A project that was open when the search began, and its shared file now.
    Open {
        root: PathBuf,
        shared: configured::SharedRead,
    },
    New(Box<Discovered>),
}

/// What opening may do with a folder that has no project metadata. Existing
/// metadata is always used as it is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OpenMode {
    /// Returns to a known project: never writes metadata, and refuses a
    /// folder whose provider needs it.
    Reopen,
    /// Opens a folder the user chose: creates metadata only if its provider
    /// needs it.
    Folder,
    /// Opens a project that was just generated and always creates metadata.
    Created,
}

/// What the user can do after a folder did not open.
const RECOVERY: &str =
    "Fix this and choose Retry Discovery in Project Health, or use File > Open Folder again.";

/// The one provider that opens the folder, or what stands in the way.
fn only_provider(
    mut matches: Vec<Arc<dyn ProjectProvider>>,
    configured: Option<&config::ProjectConfig>,
) -> Result<Arc<dyn ProjectProvider>, String> {
    if matches.len() == 1 {
        return Ok(matches.remove(0));
    }
    let path = config::CONFIG_PATH;
    Err(match configured {
        Some(config) => format!(
            "{path} names the project provider `{}`, which is not installed",
            config.provider
        ),
        None => format!(
            "more than one project provider matches this folder ({}); name one of them in {path}",
            matches
                .iter()
                .map(|provider| provider.id())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })
}

/// Resolves what the user typed: `~` is the home directory and relative paths
/// start at the application's working directory.
fn absolute_directory(text: &str) -> Result<PathBuf, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("type the directory of a project".to_owned());
    }
    let expanded = match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            let home = std::env::var_os("HOME").ok_or("HOME is not set, so `~` is unknown")?;
            PathBuf::from(home).join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(text),
    };
    std::path::absolute(expanded).map_err(|error| format!("cannot resolve {text}: {error}"))
}

fn existing_directory(directory: &Path) -> Result<PathBuf, String> {
    if !directory.is_dir() {
        return Err(format!("{} is not a directory", directory.display()));
    }
    directory
        .canonicalize()
        .map_err(|error| format!("cannot open {}: {error}", directory.display()))
}

/// Canonicalizes the existing ancestor of a missing folder for later retry.
fn retry_directory(directory: &Path) -> PathBuf {
    for ancestor in directory.ancestors().skip(1) {
        if let Ok(root) = ancestor.canonicalize() {
            let remainder = directory
                .strip_prefix(ancestor)
                .expect("ancestor is a prefix");
            return root.join(remainder);
        }
    }
    directory.to_path_buf()
}

#[cfg(test)]
pub(super) fn resolve_directory(text: &str) -> Result<PathBuf, String> {
    existing_directory(&absolute_directory(text)?)
}

/// Queries and validates a provider model with the same limits for open and refresh.
pub(super) fn discover_project(
    provider: &dyn ProjectProvider,
    root: &Path,
    cancellation: &Cancellation,
) -> Result<(Project, ProjectPaths), String> {
    let mut query = |spec: &task::ProcessSpec| {
        task::capture_with_cancel(
            &here(),
            spec,
            MAX_DISCOVERY_BYTES,
            DISCOVERY_TIMEOUT,
            cancellation,
        )
    };
    let spec = provider.prepare_discovery(root, &mut query)?;
    let captured = query(&spec)?;
    let mut project = provider.parse_discovery(root, &captured)?;
    project.validate(provider.id())?;
    if project.root != root {
        return Err(format!(
            "select the build workspace root: {}",
            project.root.display()
        ));
    }
    provider.enrich_discovery(&mut project, spec, &mut query);
    let mut paths = ProjectPaths::default();
    let here = retrowork_platform::here();
    let workspace_manifest = provider.workspace_manifest(root);
    for target in project.units.iter_mut().flat_map(|unit| &mut unit.targets) {
        if let Some(source) = &mut target.source {
            let backing = retrowork_platform::document_file::identity(here.files(), source);
            if workspace_manifest.is_some() || backing != *source {
                paths
                    .targets
                    .entry(backing.clone())
                    .or_default()
                    .insert(source.clone());
            }
            *source = backing;
        }
    }
    for path in workspace_manifest
        .into_iter()
        .chain(project.units.iter().map(|unit| unit.manifest.clone()))
        .filter(|path| provider.affects_discovery(path))
    {
        let backing = retrowork_platform::document_file::identity(here.files(), &path);
        paths.manifests.entry(backing).or_default().insert(path);
    }
    if project.provider == "cargo" {
        paths.cargo_boundaries = refresh::cargo_package_boundaries(&project, &paths, cancellation);
    }
    Ok((project, paths))
}

/// Collects provider configuration choices with the discovery limits.
pub(super) fn configuration_facts(
    provider: &dyn ProjectProvider,
    project: &Project,
    cancellation: &Cancellation,
) -> Result<serde_json::Value, String> {
    provider.configuration_facts(project, &mut |spec| {
        task::capture_with_cancel(
            &here(),
            spec,
            MAX_DISCOVERY_BYTES,
            DISCOVERY_TIMEOUT,
            cancellation,
        )
    })
}

/// Refreshes provider facts with the same bounds when the project model cannot be read.
pub(super) fn refresh_configuration_facts(
    provider: &dyn ProjectProvider,
    project: &Project,
    previous: &serde_json::Value,
    cancellation: &Cancellation,
) -> Result<serde_json::Value, String> {
    provider.refresh_configuration_facts(project, previous, &mut |spec| {
        task::capture_with_cancel(
            &here(),
            spec,
            MAX_DISCOVERY_BYTES,
            DISCOVERY_TIMEOUT,
            cancellation,
        )
    })
}

impl ProjectWorkspace {
    /// Starts opening the directory the user typed. Discovery runs on a
    /// worker thread; its result arrives through the inbox.
    pub(super) fn open(&self, text: &str, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let directory = absolute_directory(text).map_err(CommandError::failed)?;
        self.open_folder(directory, cx)
    }

    /// Opens the folder at an absolute path as a project. This fails while another
    /// one is being opened.
    pub fn open_folder(
        &self,
        folder: PathBuf,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        files::show_tree(cx.shell);
        self.open_directory(folder, OpenMode::Folder, None, cx)
    }

    /// Creates metadata for a newly generated project and opens it through
    /// regular discovery. Its files remain available to Open Folder on failure.
    pub fn import_created(&self, directory: PathBuf, cx: &mut CommandContext<'_>) {
        files::show_tree(cx.shell);
        if let Err(error) = self.open_directory(directory.clone(), OpenMode::Created, None, cx) {
            self.report_creation_open_failure(&directory, &error.to_string(), cx);
        }
    }

    /// Starts discovery for an absolute path, optionally retrying a health entry.
    pub(super) fn open_directory(
        &self,
        mut directory: PathBuf,
        mode: OpenMode,
        retry: Option<u64>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if self.is_discovering() {
            return Err(CommandError::failed("project discovery is already running"));
        }
        let saved_selection = self.restoring_selection().flatten();
        let providers = self.registry.providers();
        let local_state = self.local_state.clone();
        let cancellation = Cancellation::default();
        let publication = Arc::new(AtomicU8::new(0));
        let (generation, open_roots) = {
            let mut state = self.state.borrow_mut();
            state.next_discovery += 1;
            let generation = state.next_discovery;
            state.open_error = None;
            state.pending = Some(Discovery {
                generation,
                directory: directory.clone(),
                retry,
                cancellation: cancellation.clone(),
                publication: publication.clone(),
            });
            let open_roots: BTreeSet<_> = std::iter::once(&state.active)
                .chain(state.others.values())
                .filter_map(|session| Some(session.current.as_ref()?.project.root.clone()))
                .collect();
            (generation, open_roots)
        };
        cx.shell
            .set_status(format!("Opening project {}…", directory.display()));
        cx.shell
            .trace_mut()
            .record("project.discovering", directory.display().to_string());

        let inbox = cx.services.inbox();
        let attempted = directory.clone();
        let spawned = std::thread::Builder::new()
            .name("project-discovery".into())
            .spawn(move || {
                let result = (|| {
                    directory = match existing_directory(&directory) {
                        Ok(root) => root,
                        Err(reason) => {
                            directory = retry_directory(&directory);
                            return Err(reason);
                        }
                    };
                    let directory = directory.clone();
                    // Focusing an open project must not depend on its build tool.
                    if open_roots.contains(&directory) {
                        return Ok(Found::Open {
                            shared: config::ProjectConfig::read_optional_text(&directory),
                            root: directory,
                        });
                    }
                    let mut text = config::ProjectConfig::read_optional_text(&directory)?;
                    let configured = text
                        .as_deref()
                        .map(config::ProjectConfig::parse)
                        .transpose()
                        .map_err(|reason| format!("{}: {reason}", config::CONFIG_PATH))?;
                    let mut matches: Vec<_> = providers
                        .into_iter()
                        .filter(|provider| match &configured {
                            Some(config) => config.provider == provider.id(),
                            None => provider.detect(&directory),
                        })
                        .collect();
                    let mut create = configured.is_none();
                    if create && mode != OpenMode::Created {
                        if matches.iter().any(|p| p.opens_without_configuration()) {
                            matches.retain(|p| p.opens_without_configuration());
                            create = false;
                        } else if mode == OpenMode::Reopen {
                            return Err(config::MISSING_CONFIGURATION.into());
                        }
                    }
                    let plain = configured.as_ref().map_or(matches.is_empty(), |config| {
                        config.provider == "projects.files"
                    });
                    let (mut project, paths, provider) = if plain {
                        (
                            Project {
                                workspace: None,
                                provider: "projects.files".into(),
                                name: directory
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into(),
                                root: directory.clone(),
                                units: Vec::new(),
                            },
                            ProjectPaths::default(),
                            None,
                        )
                    } else {
                        let provider = only_provider(matches, configured.as_ref())?;
                        let (project, paths) =
                            discover_project(provider.as_ref(), &directory, &cancellation)
                                .map_err(|reason| {
                                    if cancellation.is_cancelled() {
                                        return reason;
                                    }
                                    provider.describe_discovery_failure(
                                        &directory,
                                        reason,
                                        &mut |spec| {
                                            task::capture_with_cancel(
                                                &here(),
                                                spec,
                                                MAX_DISCOVERY_BYTES,
                                                DISCOVERY_TIMEOUT,
                                                &cancellation,
                                            )
                                        },
                                    )
                                })?;
                        (project, paths, Some(provider))
                    };
                    let config = configured.unwrap_or_else(|| {
                        config::ProjectConfig::new(
                            project.name.clone(),
                            project.provider.clone(),
                            Vec::new(),
                        )
                    });
                    if cancellation.is_cancelled() {
                        return Err("project discovery cancelled".into());
                    }
                    if create {
                        publication
                            .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
                            .map_err(|_| "project discovery cancelled".to_owned())?;
                        config.create(&directory)?;
                        text = Some(config::ProjectConfig::read_text(&directory)?);
                    }
                    project.name = config.name.clone();
                    let mut watch =
                        refresh::InitialWatch::capture(&project, &paths, provider.as_deref());
                    let suggested = provider.as_ref().map_or_else(
                        || config::conventional_roots(&project),
                        |provider| provider.logical_roots(&project),
                    );
                    let mut navigation = navigation::Navigation::new(&project, &config, suggested);
                    if let Some(selected) = &saved_selection {
                        navigation.read_selection(
                            &project.root,
                            &navigation::restored_id(&project, selected),
                        );
                    }
                    let facts = match &provider {
                        Some(provider) => {
                            configuration_facts(provider.as_ref(), &project, &cancellation)?
                        }
                        None => serde_json::Value::Null,
                    };
                    if let Some(provider) = &provider {
                        watch.include_configuration(provider.as_ref(), &facts);
                    }
                    let (configured, problems) = configured::Configured::open(
                        &config,
                        text,
                        &project,
                        provider.as_deref(),
                        facts,
                        local_state.as_deref(),
                    );
                    Ok(Found::New(Box::new(Discovered {
                        project,
                        paths,
                        provider,
                        watch,
                        navigation,
                        configured,
                        problems,
                    })))
                })();
                let _ = inbox.post_blocking(Box::new(move |cx| {
                    if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
                        workspace.discovered(generation, directory, mode, result, cx);
                    }
                }));
            });
        match spawned {
            Ok(worker) => {
                drop(worker);
                Ok(())
            }
            Err(error) => {
                let reason = format!("cannot start discovery: {error}");
                self.state.borrow_mut().pending = None;
                let directory =
                    existing_directory(&attempted).unwrap_or_else(|_| retry_directory(&attempted));
                self.record_discovery_failure(generation, retry, directory, mode, &reason);
                Err(CommandError::Failed(reason))
            }
        }
    }

    /// Installs a finished discovery as a new session, or reports why it
    /// failed. A discovery that reopens a project of the last session
    /// restores its selection, is reported as skipped when it fails, and
    /// starts the next one.
    fn discovered(
        &self,
        generation: u64,
        directory: PathBuf,
        mode: OpenMode,
        result: Result<Found, String>,
        cx: &mut CommandContext<'_>,
    ) {
        let mut state = self.state.borrow_mut();
        let Some(pending) = state
            .pending
            .as_ref()
            .filter(|pending| pending.generation == generation)
        else {
            return;
        };
        let retry = pending.retry;
        let cancelled = pending.cancellation.is_cancelled();
        state.pending = None;
        drop(state);
        let restoring = self.restoring_selection();
        if cancelled {
            if mode == OpenMode::Created {
                self.report_creation_open_failure(&directory, "opening was cancelled", cx);
            } else {
                cx.shell.set_status("Project discovery cancelled");
            }
            cx.shell
                .trace_mut()
                .record("project.cancelled", directory.display().to_string());
            self.stop_restoring(cx);
            return;
        }
        if let Err(reason) = &result {
            self.record_discovery_failure(generation, retry, directory.clone(), mode, reason);
        }
        match (result, restoring) {
            (Ok(found), restoring) => {
                let root = match &found {
                    Found::Open { root, .. } => root,
                    Found::New(discovered) => &discovered.project.root,
                };
                if restoring.is_none() {
                    self.remember(root);
                }
                self.state
                    .borrow_mut()
                    .discovery_failures
                    .retain(|failed| Some(failed.generation) != retry && failed.directory != *root);
                match found {
                    Found::Open { root, shared } => self.focus(&root, shared, cx),
                    Found::New(discovered) => self.install(*discovered, restoring, cx),
                }
            }
            (Err(reason), Some(_)) => self.skip_restored(&directory, &reason, cx),
            (Err(reason), None) => {
                if mode == OpenMode::Created {
                    self.report_creation_open_failure(&directory, &reason, cx);
                } else {
                    self.report_open_error(
                        format!("Cannot open {}:\n{reason}\n{RECOVERY}", directory.display()),
                        cx,
                    );
                }
            }
        }
        self.restore_next(cx);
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

    /// Activates the open project at `root` without discovering it again, and
    /// applies or reports its `shared` file. Does nothing if the project was
    /// closed in the meantime.
    fn focus(&self, root: &Path, shared: configured::SharedRead, cx: &mut CommandContext<'_>) {
        {
            let mut state = self.state.borrow_mut();
            let Some(id) = state.session_for_root(root).map(|session| session.id) else {
                return;
            };
            state.activate(id).expect("the existing session was found");
        }
        cx.shell.set_status("Project is already open");
        self.apply_shared(shared, cx);
        self.follow_project_settings(cx);
    }

    /// Makes a discovered project the active session. `restoring` holds the
    /// saved selection when the project comes from the last session.
    fn install(
        &self,
        discovered: Discovered,
        restoring: Option<Option<String>>,
        cx: &mut CommandContext<'_>,
    ) {
        let Discovered {
            project,
            paths,
            provider,
            watch,
            navigation,
            configured,
            problems,
        } = discovered;
        let mut state = self.state.borrow_mut();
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
        state.next_id += 1;
        let id = state.next_id;
        let mut collapsed = navigation.open_directories();
        if project.units.len() > OPEN_UNITS {
            collapsed.extend(project.units.iter().map(|unit| unit_node(&unit.id)));
        }
        let next = Session {
            collapsed,
            navigation,
            id,
            paths,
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
        self.watch_project(id, watch, cx);
        self.configurations_changed(cx);
    }
}
