//! Keeps open projects as their files are.
//!
//! A work beside the files tells when some of them change. The window notes what has to
//! be read again and starts that at the end of a turn, one read at a time for each
//! project.

mod boundaries;
mod read;
mod watch;

pub(crate) use boundaries::{CargoBoundaries, FindBoundaries, cargo_package_boundaries};
pub(crate) use read::{ProjectRead, ReadProject};
pub(crate) use watch::{WatchProject, output_folders};

use retrowork_host::work::Told;

use super::*;
use read::Model;
use watch::{Follow, WatchPaths};

/// What has to be read again, as flags.
pub(crate) type Changes = u16;
/// The files and folders.
const TREE: Changes = 1;
/// What the build tool tells.
const DISCOVER: Changes = 2;
/// What others make of that, such as a language server.
const ANALYSIS: Changes = 4;
/// All of it, because the user asked for it.
const MANUAL: Changes = 8;
/// Which package the saved files belong to that are not known yet.
const CARGO_INPUTS: Changes = 16;
const FULL: Changes = TREE | DISCOVER | ANALYSIS;

/// The effect to apply once discovery knows whether a file belongs to this project.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CargoSourceChange {
    Open,
    Changed,
    Saved,
}

/// Saves and other disk changes keep their original order through the ownership probe.
#[derive(Default)]
pub(super) struct PendingCargoSource {
    pub(super) revision: u64,
    pub(super) save_revision: u64,
}

pub(super) struct CargoDocument {
    pub(super) owned: bool,
    published: u64,
}

/// How a project is kept as its files are. Dropping this ends what goes on for it.
#[derive(Default)]
pub(super) struct Refresh {
    /// Tells changes, unless it has failed.
    watch: Option<Running<Follow>>,
    /// Reads the project, or a part of it.
    running: Option<Running>,
    /// What is to be read again.
    wanted: Changes,
    /// Counts the models that the window has taken over.
    published: u64,
    pub(super) cargo_sources: BTreeMap<PathBuf, PendingCargoSource>,
    /// Targeted ownership answers for documents still open in the editor.
    pub(super) cargo_documents: BTreeMap<PathBuf, CargoDocument>,
    pub(super) cargo_inputs_error: Option<String>,
    /// Generated packages awaiting a fresh provider model.
    created: Vec<PathBuf>,
    pub(super) error: Option<String>,
}

impl Refresh {
    /// Starts to watch the files of the project `id`, which was just read.
    pub(super) fn watching(id: u64, watch: WatchProject, cx: &CommandContext<'_>) -> Self {
        let watch = cx.services.host().start(watch, move |told, cx| {
            let Some(workspace) = cx.services.get::<ProjectWorkspace>() else {
                return;
            };
            let mut state = workspace.state.borrow_mut();
            let Some(session) = state.session_mut(id) else {
                return;
            };
            match told {
                Told::Event(changes) => session.refresh.wanted |= changes,
                Told::Ended(ended) => {
                    session.refresh.watch = None;
                    if let Err(reason) = ended {
                        let message = format!("Project changes are not noticed any more: {reason}");
                        cx.shell.output().append(message, Tone::Warning);
                    }
                }
            }
        });
        Self {
            watch: Some(watch),
            ..Self::default()
        }
    }

    pub(super) fn has_current_cargo_document(&self, path: &Path) -> bool {
        self.cargo_documents
            .get(path)
            .is_some_and(|document| document.published == self.published)
    }

    /// Has the tree read again.
    pub(super) fn want_tree(&mut self) {
        self.wanted |= TREE;
    }

    /// Finds out which packages the files in `cargo_sources` belong to, if there are any.
    pub(super) fn want_cargo_inputs(&mut self) {
        if !self.cargo_sources.is_empty() {
            self.wanted |= CARGO_INPUTS;
        }
    }

    /// Has `changes` read again, with what else changes in the next moment.
    fn look(&mut self, changes: Changes) {
        if !(self.watch.as_ref()).is_some_and(|watch| watch.send(Follow::Look(changes))) {
            self.wanted |= changes;
        }
    }

    /// Reports generated packages whose reload cannot finish.
    pub(super) fn report_unfinished_creations(
        &mut self,
        reason: &str,
        cx: &mut CommandContext<'_>,
    ) {
        for directory in self.created.drain(..) {
            report_creation_reload_failure(&directory, reason, cx);
        }
    }
}

/// What a project was like when the window had it read again.
struct Asked {
    changes: Changes,
    manifest_revision: u64,
    published: u64,
    navigation_revision: u64,
}

impl State {
    pub(super) fn session_mut(&mut self, id: u64) -> Option<&mut Session> {
        if self.active.id == id {
            Some(&mut self.active)
        } else {
            self.others.get_mut(&id)
        }
    }
}

impl Session {
    pub(super) fn publish_model(&mut self, mut model: Model, cx: &mut CommandContext<'_>) -> bool {
        let current = self.current.as_mut().expect("open project");
        // Reopening can change the session's name while provider discovery runs.
        model.project.name.clone_from(&current.project.name);
        let changed = *current.project != model.project;
        if changed {
            for unit in &current.project.units {
                if let Some(next) = model.project.unit(&unit.id) {
                    for target in &unit.targets {
                        if !next
                            .targets
                            .iter()
                            .any(|candidate| candidate.id == target.id)
                        {
                            cx.shell.output().append(
                                format!(
                                    "Removed target {} ({}) from {}",
                                    target.name,
                                    target.kind.label(),
                                    unit.name
                                ),
                                Tone::Warning,
                            );
                        }
                    }
                } else {
                    cx.shell
                        .output()
                        .append(format!("Removed package {}", unit.name), Tone::Warning);
                }
            }
            for run in &self.configured.set.runs {
                if run.missing_target(&current.project).is_none()
                    && let Some(reason) = run.missing_target(&model.project)
                {
                    let message = configured::kept(&reason);
                    cx.shell.output().append(message, Tone::Warning);
                }
            }
            if current.project.workspace != model.project.workspace {
                self.collapsed.retain(|id| !packages::starts_collapsed(id));
                self.dependency_page = None;
                if self
                    .selected
                    .as_deref()
                    .and_then(|id| id.split_once('/'))
                    .is_some_and(|(_, local)| packages::starts_collapsed(local))
                {
                    self.selected = Some(format!("p{}/project", self.id));
                    self.scope = Scope::Project;
                }
            }
            current.project = Arc::new(model.project);
        }
        self.refresh.published += 1;
        for document in cx.shell.documents() {
            if let Some(path) = document.backing_file()
                && self.paths.manifests.get(path).is_some_and(|old| {
                    !path.starts_with(&current.project.root)
                        && model.paths.manifests.get(path) != Some(old)
                })
                && let Some(editor) = document.provider.session()
            {
                self.former_manifest_tabs
                    .insert(document.id, (path.to_owned(), editor.revision()));
            }
        }
        self.paths = model.paths;
        self.changed_manifest_links.clear();
        self.discovered_revision = self.manifest_revision;
        let facts_changed = self.configured.facts != model.facts;
        self.configured.facts = model.facts;
        self.refresh.error = None;
        self.follow_paths();
        changed || facts_changed
    }

    /// Tells the watch where the files of the project are now.
    fn follow_paths(&self) {
        if let (Some(watch), Some(current)) = (&self.refresh.watch, &self.current) {
            watch.send(Follow::Paths(WatchPaths::new(
                &current.project,
                &self.paths,
                current.provider.as_deref(),
                &self.configured.facts,
            )));
        }
    }

    /// Shows a tree that was read after the last change. The rows of what moved
    /// stay as they were: selected and open. If a closed folder hides the selected
    /// one, that folder is selected.
    pub(super) fn show_tree(&mut self, navigation: navigation::Navigation) {
        self.navigation.replace(navigation);
        let project = Arc::clone(&self.current.as_ref().expect("open project").project);
        for (source, destination) in std::mem::take(&mut self.moved) {
            let new_id = |id: &str| navigation::moved_id(id, &project.root, &source, &destination);
            self.collapsed = (std::mem::take(&mut self.collapsed).into_iter())
                .map(|id| new_id(&id).unwrap_or(id))
                .collect();
            let row = self.selected.as_deref().and_then(|row| row.split_once('/'));
            let Some(id) = row.and_then(|(_, id)| new_id(id)) else {
                continue;
            };
            let is_disk = navigation::is_disk_id(&id);
            let path = navigation::file_id_path(&id).unwrap_or_default();
            let local = (path.ancestors())
                .map(|path| match is_disk {
                    true => navigation::disk_id(path),
                    false => navigation::file_id(path),
                })
                .find(|id| self.navigation.contains(id));
            let local = local.as_deref().unwrap_or(PROJECT_NODE);
            self.selected = Some(format!("p{}/{local}", self.id));
        }
    }

    /// Keeps the state of the rows of modules, and of those below them, that get
    /// other ids.
    fn follow_modules(&mut self, moved: &[(String, String)]) {
        let new_id = |id: &str| {
            moved.iter().find_map(|(old, new)| {
                let below = id.strip_prefix(old.as_str())?;
                (below.is_empty() || below.starts_with('/')).then(|| format!("{new}{below}"))
            })
        };
        self.collapsed = (std::mem::take(&mut self.collapsed).into_iter())
            .map(|id| new_id(&id).unwrap_or(id))
            .collect();
        let row = self.selected.as_deref().and_then(|row| row.split_once('/'));
        if let Some(id) = row.and_then(|(_, id)| new_id(id)) {
            self.selected = Some(format!("p{}/{id}", self.id));
        }
    }

    /// Whether a file operation has the file or folder of the selected row now.
    fn is_selection_busy(&self, shell: &Shell) -> bool {
        let project = &self.current.as_ref().expect("open project").project;
        let row = self.selected.as_deref().and_then(|row| row.split_once('/'));
        let path = row.and_then(|(_, id)| navigation::file_id_path(id));
        path.is_some_and(|path| shell.path_reserved(&project.root.join(path)))
    }

    pub(super) fn reconcile_selection(&mut self, cx: &mut CommandContext<'_>) {
        // It can be on its way to another path, of which the notice comes later.
        if self.is_selection_busy(cx.shell) {
            return;
        }
        let project = &self.current.as_ref().expect("open project").project;
        let exists = match &self.scope {
            Scope::Project => self
                .selected
                .as_deref()
                .and_then(|id| id.split_once('/'))
                .is_none_or(|(_, id)| {
                    id == PROJECT_NODE || id == "targets" || self.navigation.contains(id)
                }),
            scope => project.contains_scope(scope),
        };
        if !exists {
            self.scope = Scope::Project;
            self.selected = Some(format!("p{}/project", self.id));
            cx.shell
                .output()
                .append("The selected project item was removed", Tone::Warning);
        }
    }

    /// Has all read again, with what else changes in the next moment.
    pub(super) fn request_refresh(&mut self) {
        self.refresh.look(FULL);
    }

    /// Has the folders read again after they were changed from here.
    pub(super) fn files_changed(&mut self) {
        // A read that is under way may still have the old files.
        self.navigation.revision += 1;
        self.refresh.look(TREE);
    }

    /// What has to be read to know the project as it is now.
    pub(super) fn read_again(&self, discovers: bool) -> ReadProject {
        let current = self.current.as_ref().expect("open project");
        ReadProject {
            project: Arc::clone(&current.project),
            facts: self.configured.facts.clone(),
            discovers,
            roots: self.configured.roots.clone(),
            shown: self.navigation.shown(),
        }
    }

    /// Starts to read what has changed.
    fn start_reading(&mut self, cx: &mut CommandContext<'_>) {
        let id = self.id;
        let changes = std::mem::take(&mut self.refresh.wanted);
        if changes & CARGO_INPUTS != 0 {
            self.refresh.wanted = changes & !CARGO_INPUTS;
            self.refresh.running = Some(self.find_boundaries(cx));
            return;
        }
        if changes & MANUAL != 0 {
            cx.shell
                .trace_mut()
                .record("project.reload_started", id.to_string());
            cx.shell.set_status("Reloading project…");
        }
        let asked = Asked {
            changes,
            manifest_revision: self.manifest_revision,
            published: self.refresh.published,
            navigation_revision: self.navigation.revision,
        };
        let question = self.read_again(changes & DISCOVER != 0);
        self.refresh.running = Some(cx.services.host().ask(question, move |read, cx| {
            if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
                workspace.finish_reading(id, &asked, read, cx);
            }
        }));
    }

    /// Finds out which packages have the folders of saved files.
    fn find_boundaries(&self, cx: &CommandContext<'_>) -> Running {
        let (id, published) = (self.id, self.refresh.published);
        let paths: Vec<_> = self.refresh.cargo_sources.keys().cloned().collect();
        let folders = (paths.iter())
            .flat_map(|path| self.unscanned_cargo_parents(path))
            .map(Path::to_owned)
            .collect();
        (cx.services.host()).ask(FindBoundaries(folders), move |found, cx| {
            if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
                workspace.found_boundaries(id, published, paths, found, cx);
            }
        })
    }
}

impl ProjectWorkspace {
    /// Reloads the original workspace and reports whether Cargo included the new package.
    pub fn refresh_after_creation(
        &self,
        root: &Path,
        directory: PathBuf,
        cx: &mut CommandContext<'_>,
    ) {
        let mut state = self.state.borrow_mut();
        let id = std::iter::once(&state.active)
            .chain(state.others.values())
            .find(|session| {
                session
                    .current
                    .as_ref()
                    .is_some_and(|current| current.project.root == root)
            })
            .map(|session| session.id);
        let Some(session) = id.and_then(|id| state.session_mut(id)) else {
            report_creation_reload_failure(&directory, "the workspace is no longer open", cx);
            return;
        };
        session.refresh.created.push(directory);
        // A read already in flight may predate Cargo's manifest and files.
        session.manifest_revision += 1;
        let id = session.id;
        drop(state);
        let _ = self.reload_project(Some(id));
    }

    /// Reads the trees again that had what moved, or have it now. The next ones
    /// show it as it was shown before.
    pub(super) fn follow_moved(&self, source: &Path, destination: &Path) {
        let mut state = self.state.borrow_mut();
        let State { active, others, .. } = &mut *state;
        for session in std::iter::once(active).chain(others.values_mut()) {
            let Some(current) = &session.current else {
                continue;
            };
            let project = Arc::clone(&current.project);
            let root = &project.root;
            if source.starts_with(root) || destination.starts_with(root) {
                session.navigation.moved(root, source, destination);
                (session.moved).push((source.to_owned(), destination.to_owned()));
                session.files_changed();
            }
            let modules = self.moved_modules(&project, source, destination);
            session.follow_modules(&modules);
        }
    }

    /// Has the folders of the project `id` read again after they were changed from here.
    pub(super) fn files_changed(&self, id: u64) {
        if let Some(session) = self.state.borrow_mut().session_mut(id) {
            session.files_changed();
        }
    }

    /// Reads a project again, the active one without an `id`.
    pub(super) fn reload_project(&self, id: Option<u64>) -> Result<(), CommandError> {
        let mut state = self.state.borrow_mut();
        let id = id.unwrap_or(state.active.id);
        let session = state
            .session_mut(id)
            .filter(|session| session.current.is_some())
            .ok_or_else(|| CommandError::failed("no project is open"))?;
        session.refresh.wanted |= FULL | MANUAL;
        self.shared.look();
        Ok(())
    }

    /// Starts to read what has changed in the open projects. The active one waits while
    /// a launch prepares, which reads the project itself.
    pub(super) fn read_changed(&self, cx: &mut CommandContext<'_>) {
        let is_launching = self.preparing.borrow().is_some();
        let mut state = self.state.borrow_mut();
        let State { active, others, .. } = &mut *state;
        let active = (!is_launching).then_some(active);
        for session in active.into_iter().chain(others.values_mut()) {
            let refresh = &session.refresh;
            if session.current.is_some() && refresh.wanted != 0 && refresh.running.is_none() {
                session.start_reading(cx);
            }
        }
    }

    fn found_boundaries(
        &self,
        id: u64,
        published: u64,
        paths: Vec<PathBuf>,
        found: Result<CargoBoundaries, String>,
        cx: &mut CommandContext<'_>,
    ) {
        let resolution = {
            let mut state = self.state.borrow_mut();
            let Some(session) = state.session_mut(id) else {
                return;
            };
            session.refresh.running = None;
            let boundaries = match found {
                Ok(boundaries) => boundaries,
                Err(reason) => {
                    let reason = format!("Cannot resolve saved Cargo inputs: {reason}");
                    if session.refresh.cargo_inputs_error.as_ref() != Some(&reason) {
                        cx.shell.output().append(&reason, Tone::Warning);
                    }
                    session.refresh.cargo_inputs_error = Some(reason);
                    return;
                }
            };
            if session.refresh.published != published {
                // A launch can take over a new model during the search.
                session.refresh.want_cargo_inputs();
                return;
            }
            let mut saved = 0;
            let mut resolved_save = false;
            for path in paths {
                let Some(change) = session.refresh.cargo_sources.remove(&path) else {
                    continue;
                };
                let Some(owned) = session.cargo_input_owner(&path, &boundaries) else {
                    session.refresh.cargo_sources.insert(path, change);
                    continue;
                };
                resolved_save |= change.save_revision != 0;
                if cx.shell.documents().iter().any(|tab| {
                    tab.backing_file() == Some(path.as_path())
                        || tab.opened_paths().any(|alias| alias == path)
                }) {
                    session
                        .refresh
                        .cargo_documents
                        .insert(path, CargoDocument { owned, published });
                }
                if owned {
                    session.verification.changed_source_revision = session
                        .verification
                        .changed_source_revision
                        .max(change.revision);
                    saved = saved.max(change.save_revision);
                }
            }
            session.refresh.cargo_inputs_error = None;
            session.refresh.want_cargo_inputs();
            resolved_save.then(|| {
                (
                    Arc::clone(&session.current.as_ref().expect("open project").project),
                    (saved != 0).then_some(saved),
                )
            })
        };
        if let Some((project, revision)) = resolution {
            cx.shell.trace_mut().record(
                "project.cargo_save_resolved",
                project.root.display().to_string(),
            );
            self.cargo_save_resolved(project, revision, cx);
        }
    }

    /// Takes over a project that was read again, unless it has changed since then.
    fn finish_reading(
        &self,
        id: u64,
        asked: &Asked,
        read: Result<ProjectRead, String>,
        cx: &mut CommandContext<'_>,
    ) {
        let (previous, project, analysis) = {
            let mut state = self.state.borrow_mut();
            let active = state.active.id == id;
            let Some(session) = state.session_mut(id) else {
                return;
            };
            session.refresh.running = None;
            if session.manifest_revision != asked.manifest_revision
                || session.refresh.published != asked.published
                || active && self.preparing.borrow().is_some()
            {
                session.refresh.wanted |= asked.changes;
                return;
            }
            let ProjectRead { model, facts, tree } = match read {
                Ok(read) => read,
                Err(reason) => {
                    let reason = format!("Cannot start project reload: {reason}");
                    session.refresh.report_unfinished_creations(&reason, cx);
                    report_failure(session, reason, cx);
                    return;
                }
            };
            let current = session.current.as_ref().expect("open project");
            let previous = Arc::clone(&current.project);
            let was_unhealthy = session.refresh.error.is_some();
            let mut analysis = false;
            if session.navigation.revision == asked.navigation_revision {
                session.show_tree(navigation::Navigation::of(&previous.root, tree));
            } else {
                session.refresh.want_tree();
            }
            match model {
                Ok(Some(model)) => {
                    analysis = session.publish_model(model, cx)
                        || was_unhealthy
                        || asked.changes & ANALYSIS != 0;
                }
                Ok(None) => {}
                Err(reason) => {
                    if let Some(facts) = facts
                        && facts != session.configured.facts
                    {
                        session.configured.facts = facts;
                        session.follow_paths();
                        analysis = true;
                    }
                    report_failure(session, reason, cx);
                }
            }
            session.reconcile_selection(cx);
            session.refresh.want_cargo_inputs();
            let project = &session.current.as_ref().expect("open project").project;
            if session.refresh.error.is_none() {
                cx.shell
                    .trace_mut()
                    .record("project.refreshed", &project.name);
                if active && (was_unhealthy || asked.changes & MANUAL != 0) {
                    cx.shell.set_status(format!("Reloaded {}", project.name));
                }
            } else if active && asked.changes & MANUAL != 0 {
                let failure = format!("Reload failed for {} · Project Health", project.name);
                (cx.shell).set_failure(failure, ViewId::literal(VIEW_HEALTH));
            }
            if asked.changes & DISCOVER != 0 {
                for directory in std::mem::take(&mut session.refresh.created) {
                    if let Some(reason) = &session.refresh.error {
                        report_creation_reload_failure(&directory, reason, cx);
                    } else {
                        report_creation(project, &directory, cx);
                    }
                }
            }
            (previous, Arc::clone(project), analysis)
        };
        if analysis {
            self.update_dependency_workspaces(cx);
            self.project_refreshed(&previous, &project, cx);
        }
    }

    /// Changes when files of an open project were added, removed or renamed, or the
    /// project itself. By then it was read again.
    pub fn files_revision(&self) -> u64 {
        let state = self.state.borrow();
        let sessions = std::iter::once(&state.active).chain(state.others.values());
        sessions.map(|session| session.refresh.published).sum()
    }

    /// Observes successful discovery that may change workspace analysis.
    pub fn observe_refresh(
        &self,
        cx: &mut ActivationContext<'_>,
        observer: RefreshObserver,
    ) -> Result<(), ActivationError> {
        self.refresh_observers
            .register(cx, &format!("refresh:{}", cx.module()), observer)
    }

    pub(super) fn project_refreshed(
        &self,
        previous: &Project,
        project: &Project,
        cx: &mut CommandContext<'_>,
    ) {
        let members = previous
            .units
            .iter()
            .chain(&project.units)
            .filter_map(|unit| unit.manifest.parent().map(Path::to_owned))
            .collect();
        for observer in self.refresh_observers.values() {
            observer(&project.root, &members, cx);
        }
    }
}

/// Tells whether the build tool has taken a new package into the workspace.
fn report_creation(project: &Project, directory: &Path, cx: &mut CommandContext<'_>) {
    let is_member = (project.units.iter()).any(|unit| unit.manifest.parent() == Some(directory));
    let directory = directory.display();
    let (message, tone) = if is_member {
        (
            format!("Created workspace member {directory}"),
            Tone::Normal,
        )
    } else {
        let message = format!(
            "Cargo did not include the new package in this workspace. Created {directory}."
        );
        (message, Tone::Warning)
    };
    cx.shell
        .trace_mut()
        .record("project.creation_reloaded", &message);
    cx.shell.output().append(&message, tone);
    cx.shell.set_status(message);
}

fn report_creation_reload_failure(directory: &Path, reason: &str, cx: &mut CommandContext<'_>) {
    let message = format!(
        "Created {}, but reload did not finish: {reason}. Open the workspace if needed and use Project > Reload Project.",
        directory.display()
    );
    cx.shell
        .trace_mut()
        .record("project.creation_refresh_failed", &message);
    cx.shell.report_failure(message);
}

pub(super) fn report_failure(session: &mut Session, reason: String, cx: &mut CommandContext<'_>) {
    let reason: String = reason.chars().take(1024).collect();
    if session.refresh.error.as_ref() != Some(&reason) {
        let name = &session.current.as_ref().expect("open project").project.name;
        let message = format!("Cannot reload {name}: {reason}");
        cx.shell
            .trace_mut()
            .record("project.refresh_failed", &message);
        cx.shell.output().append(&message, Tone::Error);
    }
    session.refresh.error = Some(reason);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Tools, WorkspaceDetails};
    use retrowork_host::{
        files::{Files, Guarded},
        work::Works,
    };
    use retrowork_platform::Platform;
    use std::{
        fs,
        sync::{Mutex, mpsc},
        time::{Duration, Instant},
    };

    #[test]
    fn a_refresh_started_before_reopening_keeps_the_sessions_new_name() {
        let mut platform = Platform::builder().build();
        platform
            .services()
            .inbox()
            .try_post(Box::new(|cx| {
                let original = Project {
                    root: PathBuf::from("/workspace"),
                    name: "workspace".into(),
                    provider: "cargo".into(),
                    units: Vec::new(),
                    workspace: None,
                };
                let model = Model {
                    project: Project {
                        workspace: Some(WorkspaceDetails::default()),
                        ..original.clone()
                    },
                    paths: discovery::ProjectPaths::default(),
                    facts: serde_json::Value::Null,
                };
                let mut session = Session {
                    current: Some(ProjectSession {
                        project: Arc::new(Project {
                            name: "Team Workspace".into(),
                            ..original
                        }),
                        provider: None,
                    }),
                    ..Session::default()
                };

                assert!(session.publish_model(model, cx));
                let current = session.current.unwrap();
                assert_eq!(current.project.name, "Team Workspace");
                assert!(current.project.workspace.is_some());
            }))
            .unwrap();
        assert_eq!(platform.pump(), 1);
    }

    struct CargoSourceTest(PathBuf);

    impl Module for CargoSourceTest {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled(
                "test.cargo-sources",
                "Cargo Sources Test",
                Version::new(1, 0, 0),
            )
            .depends_on(Dependency::literal(MODULE_ID, "^0.1"))
        }

        fn works(&self, works: &mut Works) {
            share_provider(works, Arc::new(TestProvider("cargo")));
        }

        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            let workspace = cx.require_service::<ProjectWorkspace>()?;
            let root = self.0.clone();
            workspace.state.borrow_mut().active.current = Some(ProjectSession {
                project: Arc::new(Project {
                    workspace: None,
                    provider: "cargo".into(),
                    name: "sample".into(),
                    root: root.clone(),
                    units: Vec::new(),
                }),
                provider: None,
            });
            workspace.observe_cargo_saves(
                cx,
                Rc::new(|_, revision, cx| {
                    if let Some(revision) = revision {
                        cx.shell
                            .trace_mut()
                            .record("test.owned-cargo-save", revision.to_string());
                    }
                }),
            )?;
            cx.command(
                CommandId::literal("test.complete-cargo-check"),
                "Complete Cargo Check",
                move |cx| {
                    let run = workspace
                        .begin_save_check(&root, "cargo check", None)
                        .unwrap();
                    let outcome = if cx.args == Some(&serde_json::json!("cancel")) {
                        VerificationOutcome::Cancelled
                    } else {
                        VerificationOutcome::Passed
                    };
                    assert!(workspace.finish_verification(
                        run,
                        outcome,
                        [],
                        CompilerInputs::default()
                    ));
                    Ok(())
                },
            )
        }
    }

    /// Saves a file in a folder that was not looked at before. The search for its
    /// package waits until it is told whether it succeeds.
    fn queue_cargo_save(root: &Path) -> (Platform, mpsc::Sender<bool>) {
        let path = root.join("unscanned/source.rs");
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(&path, "// original\n").unwrap();
        let (decide, decided) = mpsc::channel();
        let decided = Mutex::new(decided);
        let files = Guarded::disk();
        files.set_guard(move |_, path| {
            if path.ends_with("unscanned/Cargo.toml") {
                let succeeds = decided.lock().unwrap().recv();
                assert!(succeeds.unwrap_or(true), "worker unavailable");
            }
            Ok(())
        });
        let mut platform = Platform::builder()
            .files(Arc::new(files))
            .module(retrowork_editor::EditorModule)
            .module(ProjectsModule::default())
            .module(CargoSourceTest(root.to_owned()))
            .build();
        platform
            .execute(&CommandId::literal("test.complete-cargo-check"), None)
            .unwrap();
        fs::write(&path, "// changed\n").unwrap();
        platform.shell_mut().document_save_finished(path, true);
        platform.flush_requests().unwrap();
        assert!(cargo_test_status(&platform, "source ownership pending"));
        (platform, decide)
    }

    fn cargo_test_status(platform: &Platform, text: &str) -> bool {
        platform
            .contributions()
            .status_items(platform.shell())
            .any(|label| label.starts_with("Cargo:") && label.contains(text))
    }

    fn wait_for_owned_save(platform: &mut Platform) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !platform
            .shell()
            .trace()
            .since(0)
            .iter()
            .any(|event| event.kind == "test.owned-cargo-save" && event.detail == "1")
        {
            assert!(
                Instant::now() < deadline,
                "the unresolved save was not delivered"
            );
            platform.wait(Duration::from_millis(20));
            platform.pump();
        }
    }

    #[test]
    fn a_check_started_after_a_queued_save_stays_current_when_ownership_resolves() {
        let root = tempfile::tempdir().unwrap();
        let (mut platform, search) = queue_cargo_save(root.path());
        platform
            .execute(&CommandId::literal("test.complete-cargo-check"), None)
            .unwrap();
        assert!(cargo_test_status(&platform, "source ownership pending"));
        search.send(true).unwrap();
        wait_for_owned_save(&mut platform);
        assert!(cargo_test_status(&platform, "Check passed"));
        assert!(!cargo_test_status(&platform, "source ownership pending"));
        assert!(!cargo_test_status(&platform, "saved sources changed"));
    }

    #[test]
    fn a_lost_lookup_preserves_the_save_for_reload() {
        check_ownership_failure_recovery(false);
    }

    #[test]
    fn a_lookup_failure_after_a_cancelled_check_opens_its_reload_action() {
        check_ownership_failure_recovery(true);
    }

    fn check_ownership_failure_recovery(cancel_check: bool) {
        let root = tempfile::tempdir().unwrap();
        let (mut platform, search) = queue_cargo_save(root.path());
        if cancel_check {
            platform
                .execute(
                    &CommandId::literal("test.complete-cargo-check"),
                    Some(&serde_json::json!("cancel")),
                )
                .unwrap();
            assert!(cargo_test_status(&platform, "Check cancelled"));
        }
        search.send(false).unwrap();
        platform.settle(Duration::from_secs(5));
        assert!(cargo_test_status(
            &platform,
            "Cargo: Source ownership lookup failed"
        ));
        assert!(
            !platform
                .shell()
                .trace()
                .since(0)
                .iter()
                .any(|event| event.kind == "test.owned-cargo-save")
        );
        platform
            .execute(&CommandId::literal("projects.show-cargo-status"), None)
            .unwrap();
        assert_eq!(
            platform.shell().active_view(ViewLocation::Bottom),
            Some(&ViewId::literal(VIEW_HEALTH))
        );
        let health = ViewId::literal(VIEW_HEALTH);
        let Some(ViewContent::Tree(tree)) = platform.view_content(&health) else {
            panic!("expected Project Health");
        };
        let failure = tree
            .roots
            .iter()
            .find(|row| row.label.contains("worker unavailable"))
            .unwrap();
        let action = format!("{}/action", failure.id);
        assert!(
            tree.roots
                .iter()
                .any(|row| row.id == action && row.label.contains("Reload Project"))
        );
        // From now on, all goes well.
        drop(search);
        platform
            .view_event(
                &retrowork_platform::ViewTarget::View(health),
                ViewEvent::TreeActivate(action),
            )
            .unwrap();
        wait_for_owned_save(&mut platform);
        assert!(!cargo_test_status(
            &platform,
            "Source ownership lookup failed"
        ));
        assert!(cargo_test_status(&platform, "saved sources changed"));
    }

    /// Has this id.
    struct TestProvider(&'static str);

    impl ProjectProvider for TestProvider {
        fn id(&self) -> &'static str {
            self.0
        }

        fn name(&self) -> &'static str {
            "Test"
        }

        fn actions(&self) -> &'static [ActionDefinition] {
            &[]
        }

        fn detect(&self, files: &Files, directory: &Path) -> bool {
            files.is_file(&directory.join(".cargo/config.toml"))
        }

        fn discovery_inputs(&self, project: &Project) -> Vec<PathBuf> {
            vec![project.root.join(".cargo/config.toml")]
        }

        fn configuration_facts(
            &self,
            project: &Project,
            _: &mut Tools<'_>,
        ) -> Result<serde_json::Value, String> {
            let input = project.root.join("rustup-settings.toml");
            if !input.exists() {
                return Ok(serde_json::Value::Null);
            }
            let selection = fs::read_to_string(&input).unwrap();
            if selection == "before" {
                fs::write(&input, "after").unwrap();
            }
            Ok(serde_json::json!({"selection": selection, "input": input}))
        }

        fn configuration_inputs(&self, facts: &serde_json::Value) -> Vec<PathBuf> {
            facts["input"]
                .as_str()
                .map(PathBuf::from)
                .into_iter()
                .collect()
        }

        fn discovery(&self, directory: &Path) -> task::ProcessSpec {
            task::ProcessSpec::new("/bin/true", directory)
        }

        fn parse_discovery(
            &self,
            _: &Files,
            directory: &Path,
            _: &task::Captured,
        ) -> Result<Project, String> {
            Ok(Project {
                workspace: None,
                name: "Catch-up".into(),
                provider: self.id().into(),
                root: directory.to_owned(),
                units: Vec::new(),
            })
        }

        fn availability(&self, _: &Project, _: &ActionId, _: &Scope) -> Result<(), String> {
            Err("no actions".into())
        }

        fn plan(&self, _: &Project, _: &Request<'_>) -> Result<task::ProcessSpec, String> {
            Err("no actions".into())
        }

        fn interpret(&self, _: &Files, _: &Project, _: &task::OutputLine) -> Vec<Interpretation> {
            Vec::new()
        }
    }

    const WATCHED: &str = "watch-test";

    /// Has the provider of [`watched_project`], and records when it was read again.
    struct WatchTestModule;

    impl Module for WatchTestModule {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.watch", "Watch Test", Version::new(1, 0, 0))
                .depends_on(Dependency::literal(MODULE_ID, "^0.1"))
        }

        fn works(&self, works: &mut Works) {
            share_provider(works, Arc::new(TestProvider(WATCHED)));
        }

        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.require_service::<ProjectRegistry>()?
                .register(cx, Arc::new(TestProvider(WATCHED)))?;
            cx.require_service::<ProjectWorkspace>()?.observe_refresh(
                cx,
                Rc::new(|root, _, cx| {
                    cx.shell
                        .trace_mut()
                        .record("test.workspace_refreshed", root.display().to_string());
                }),
            )
        }
    }

    fn watched_project(root: &Path) {
        config::ProjectConfig::new("Catch-up".into(), WATCHED.into(), Vec::new())
            .create(retrowork_platform::here().files(), root)
            .unwrap();
    }

    #[test]
    fn initial_watch_revalidates_facts_changed_before_the_first_stamp() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        fs::create_dir(root.join(".cargo")).unwrap();
        fs::write(root.join(".cargo/config.toml"), "").unwrap();
        fs::write(root.join("rustup-settings.toml"), "before").unwrap();
        watched_project(&root);
        let mut platform = Platform::builder()
            .module(retrowork_editor::EditorModule)
            .module(ProjectsModule::default())
            .module(WatchTestModule)
            .build();
        platform
            .execute(
                &CommandId::literal(COMMAND_OPEN),
                Some(&serde_json::json!({ "directory": root })),
            )
            .unwrap();
        let workspace = platform.services().get::<ProjectWorkspace>().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while workspace.with_project_facts(&root, |facts| facts["selection"] == "after")
            != Some(true)
        {
            assert!(
                Instant::now() < deadline,
                "watch registration never refreshed the old selection"
            );
            platform.wait(Duration::from_millis(20));
            platform.pump();
        }
    }

    #[test]
    fn watch_reinstallation_catches_up_after_manual_reload() {
        use retrowork_platform::ViewTarget;

        fn settle(platform: &mut Platform, what: &str, ready: impl Fn(&Platform) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !ready(platform) {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                platform.wait(Duration::from_millis(20));
                platform.pump();
            }
        }

        fn tree_lists(platform: &Platform, name: &str) -> bool {
            let Some(ViewContent::Tree(tree)) = platform.view_content(&ViewId::literal(VIEW_TREE))
            else {
                return false;
            };
            tree.visible().iter().any(|(_, node)| node.label == name)
        }

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let src = root.join("src");
        let cargo = root.join(".cargo");
        let config = cargo.join("config.toml");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&cargo).unwrap();
        fs::write(&config, "[build]\nrustflags = []\n").unwrap();
        fs::write(src.join("original.rs"), "").unwrap();
        watched_project(&root);
        let files = Guarded::disk();
        let mut platform = Platform::builder()
            .files(Arc::new(files.clone()))
            .module(retrowork_editor::EditorModule)
            .module(ProjectsModule::default())
            .module(WatchTestModule)
            .build();
        platform
            .execute(
                &CommandId::literal(COMMAND_OPEN),
                Some(&serde_json::json!({ "directory": root })),
            )
            .unwrap();
        let recorded = |platform: &Platform, after, kind| {
            platform
                .shell()
                .trace()
                .since(after)
                .iter()
                .any(|event| event.kind == kind)
        };
        settle(&mut platform, "the initial watch and read", |platform| {
            recorded(platform, 0, "project.refreshed")
        });
        platform
            .view_event(
                &ViewTarget::View(ViewId::literal(VIEW_TREE)),
                ViewEvent::TreeToggle("p1/file:src".into()),
            )
            .unwrap();
        settle(&mut platform, "the expanded directory", |platform| {
            tree_lists(platform, "original.rs")
        });

        let workspace = platform.services().get::<ProjectWorkspace>().unwrap();
        let original = workspace.project().unwrap();
        for (file, edit_config) in [("source-only.rs", false), ("new-config.rs", true)] {
            let watched = root.clone();
            let paused = files.pause(move |_, path| path == watched);
            // The system lets go of a folder that is moved, also when it comes back.
            let moved = [Some(&src), edit_config.then_some(&cargo)];
            for folder in moved.into_iter().flatten() {
                fs::rename(folder, root.join("away")).unwrap();
                fs::rename(root.join("away"), folder).unwrap();
            }
            paused.wait(Duration::from_secs(10));

            let mark = platform.shell().trace().last_seq();
            platform
                .execute(&CommandId::literal(COMMAND_RELOAD), None)
                .unwrap();
            settle(
                &mut platform,
                "manual reload to notify analysis",
                |platform| recorded(platform, mark, "test.workspace_refreshed"),
            );
            let mark = platform.shell().trace().last_seq();
            if edit_config {
                fs::write(&config, "[build]\nrustflags = [\"--cfg\", \"gap\"]\n").unwrap();
            }
            fs::write(src.join(file), "").unwrap();
            assert!(!tree_lists(&platform, file));

            drop(paused);
            settle(&mut platform, "the post-registration read", |platform| {
                tree_lists(platform, file)
            });
            assert!(recorded(&platform, mark, "project.refreshed"));
            assert_eq!(
                recorded(&platform, mark, "test.workspace_refreshed"),
                edit_config
            );
            assert_eq!(workspace.project().unwrap(), original);
        }
    }
}
