//! Saves the editor revisions chosen for a project action before starting its process.

use std::collections::VecDeque;

use super::{actions::*, refresh::CargoSourceChange, *};
use crate::{
    ActionId, Project, ProjectProvider, VerificationOutcome,
    discovery::PathBindings,
    links::{CheckLinks, CheckedLinks, LaunchDocuments},
    refresh::{boundaries::CargoBoundaries, read::ProjectRead},
};
use retrowork_platform::{
    Document, DocumentId, DocumentObserver, Question,
    document_session::{DocumentSession, SaveStatus, SourceEvent},
};

/// The text approved for one file. The display path may be a workspace alias.
struct SourceRevision {
    session: DocumentSession,
    path: PathBuf,
    display: PathBuf,
    guards: Vec<PathBuf>,
    revision: u64,
    waited: bool,
}

/// An approved request that owns no process until its files settle.
pub(super) struct PendingLaunch {
    pub(super) action: ActionId,
    launch: Launch,
    requested: RequestedAction,
    sources: BTreeMap<DocumentId, SourceRevision>,
    queued: VecDeque<DocumentId>,
    waiting: BTreeMap<PathBuf, DocumentId>,
    /// What is asked for it now. Dropping the launch ends that.
    asking: Option<Asking>,
    /// The checked paths of a launch that only waits for its configuration.
    checked: Option<(Aliases, Option<BTreeSet<PathBuf>>)>,
    manifest_phase: bool,
}

/// What a launch has asked for.
enum Asking {
    Links(#[expect(dead_code, reason = "ends the work with the launch")] Running),
    Project(#[expect(dead_code, reason = "ends the work with the launch")] Running),
}

impl PendingLaunch {
    pub(super) fn origin(&self) -> Option<u64> {
        self.requested.session
    }

    pub(super) fn verification(&self) -> Option<verification::VerificationRequest> {
        self.requested.verification(&self.launch.scope)
    }

    pub(super) fn preparation_stage(&self) -> &'static str {
        if matches!(self.asking, Some(Asking::Project(_))) {
            "refreshing Cargo metadata"
        } else if !self.waiting.is_empty() {
            "waiting for saves"
        } else {
            "checking workspace paths"
        }
    }
}

/// Canonical backing files indexed by their candidate workspace paths.
type Aliases = BTreeMap<(DocumentId, PathBuf), PathBuf>;

/// What a launch does with its links once they are checked.
enum AliasStep {
    Select,
    Admit,
}

/// What a launch was like when it had its links checked.
struct AskedLinks {
    step: AliasStep,
    revision: u64,
    candidates: Aliases,
    documents: LaunchDocuments,
}

fn manifest_changed() -> CommandError {
    CommandError::failed("The manifest was saved during preparation; request the action again")
}

fn link_changed(path: &Path) -> CommandError {
    CommandError::failed(format!(
        "{} no longer points to the same file. Reopen the workspace path and retry",
        path.display()
    ))
}

impl LaunchDocuments {
    fn capture(shell: &Shell) -> Self {
        let mut snapshot = Self::default();
        for tab in shell.documents() {
            let paths = tab
                .backing_file()
                .into_iter()
                .chain(tab.opened_paths())
                .chain(shell.pending_save_path(tab.id));
            if tab.provider.session().is_some_and(|session| {
                let status = session.status();
                status.dirty || status.saving
            }) {
                snapshot.unsaved_paths.extend(
                    tab.backing_file()
                        .into_iter()
                        .chain(shell.pending_save_path(tab.id))
                        .map(Path::to_owned),
                );
            }
            snapshot.open_paths.extend(paths.map(Path::to_owned));
        }
        snapshot
    }
}

impl ProjectWorkspace {
    pub(super) fn save_before_launch(
        &self,
        action: ActionId,
        launch: Launch,
        requested: RequestedAction,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if !action.is_debug()
            && ![ActionId::BUILD, ActionId::RUN, ActionId::TEST].contains(&action)
            && !requested.provider.reads_sources(&action)
        {
            return self.start_requested(&action, &launch, requested, cx);
        }
        let pending = PendingLaunch {
            action,
            launch,
            requested,
            sources: BTreeMap::new(),
            queued: VecDeque::new(),
            waiting: BTreeMap::new(),
            asking: None,
            checked: None,
            manifest_phase: true,
        };
        let verification = pending.verification();
        // Nobody tells of a change that another computer makes in a shared folder.
        self.shared.look();
        self.check_links(pending, AliasStep::Select, cx)
            .inspect_err(|error| self.launch_failed(verification, error))
    }

    fn launch_failed(
        &self,
        request: Option<verification::VerificationRequest>,
        error: &CommandError,
    ) {
        self.record_verification(
            request,
            VerificationOutcome::LaunchFailed(error.to_string()),
            None,
        );
    }

    /// Saves the manifests first, then the sources of the refreshed workspace. If
    /// the user wants that, it asks before each of the two.
    fn select_files(
        &self,
        mut pending: PendingLaunch,
        aliases: &Aliases,
        eligible: Option<&BTreeSet<PathBuf>>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.check_origin(&pending)?;
        let stale = self.manifest_needs_refresh();
        if stale && !pending.manifest_phase {
            return Err(manifest_changed());
        }
        let sources = cx.shell.documents().iter().filter_map(|tab| {
            Some((
                tab.id,
                self.unsaved_source(&pending.requested, cx.shell, tab, aliases, eligible)?,
            ))
        });
        let mut selected = BTreeMap::new();
        for (id, source) in sources {
            let manifest = pending
                .requested
                .provider
                .affects_discovery(&source.display);
            if pending.manifest_phase {
                if let Some(approved) = pending.sources.get(&id) {
                    return Err(approved.changed());
                }
                if manifest
                    && (eligible.is_some()
                        || !stale
                        || known_manifest(&pending.requested.project, &source.display))
                {
                    selected.insert(id, source);
                }
            } else if manifest {
                return Err(source
                    .error("the manifest changed during preparation. Request the action again"));
            } else {
                selected.insert(id, source);
            }
        }
        if pending.manifest_phase && selected.is_empty() {
            pending.manifest_phase = false;
            if stale || !pending.sources.is_empty() {
                return self.refresh_launch(pending, cx);
            }
            return self.check_links(pending, AliasStep::Select, cx);
        }
        if selected.is_empty() {
            return self.admit_launch(pending, aliases, eligible, cx);
        }
        if pending.manifest_phase
            && let Some(root) = pending
                .requested
                .provider
                .workspace_manifest(&pending.requested.project.root)
            && selected.values().any(|source| source.display == root)
        {
            selected.retain(|_, source| source.display == root);
        }
        if !self.ask_before_saving.get() {
            return self.save_selected(pending, selected, cx);
        }
        let files = selected
            .values()
            .map(|source| {
                source
                    .display
                    .strip_prefix(&pending.requested.project.root)
                    .unwrap_or(&source.display)
                    .display()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        let question = Question {
            kind: if pending.manifest_phase {
                "save-manifests-before-launch"
            } else {
                "save-before-launch"
            },
            title: format!(
                "Save {} before {}?",
                if pending.manifest_phase {
                    "workspace manifests"
                } else {
                    "files"
                },
                pending.requested.definition.title
            ),
            detail: format!(
                "{} needs the editor changes on disk. Files to save or wait for:\n{files}",
                pending.requested.project.name
            ),
            agree: "Save and Continue",
            enter: retrowork_platform::Answer::Agree,
        };
        let title = question.title.clone();
        cx.confirm_action(question, move |cx| {
            let workspace = cx
                .services
                .get::<ProjectWorkspace>()
                .ok_or_else(|| CommandError::failed("Projects is unavailable"))?;
            let verification = pending.verification();
            (workspace.save_selected(pending, selected, cx))
                .inspect_err(|error| workspace.launch_failed(verification, error))
        })
        .map_err(CommandError::failed)?;
        cx.shell.set_status(title);
        Ok(())
    }

    /// Goes on with the launch once `selected` are on disk.
    fn save_selected(
        &self,
        mut pending: PendingLaunch,
        selected: BTreeMap<DocumentId, SourceRevision>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.available_on(&pending.action, &pending.launch.scope)
            .map_err(CommandError::failed)?;
        for (id, mut source) in selected {
            let tab = cx.shell.document(id);
            let status = source.check(cx.shell, tab)?;
            if status.saving {
                source.waited = true;
                pending.waiting.insert(save_path(cx.shell, id, &source), id);
            } else if status.dirty {
                pending.queued.push_back(id);
            }
            pending.sources.insert(id, source);
        }
        self.advance_launch(pending, cx)
    }

    fn owns_path(&self, project: &Project, path: &Path) -> bool {
        ownership(project, path).is_some_and(|depth| self.has_priority(path, depth))
    }

    fn has_priority(&self, path: &Path, depth: usize) -> bool {
        self.state
            .borrow()
            .others
            .values()
            .filter_map(|session| session.current.as_ref())
            .all(|other| ownership(&other.project, path).is_none_or(|other| other <= depth))
    }

    fn owns_backing_file(
        &self,
        project: &Project,
        tab: DocumentId,
        path: &Path,
        revision: u64,
    ) -> bool {
        let state = self.state.borrow();
        let active = &state.active;
        self.owns_path(project, path)
            && (active
                .former_manifest_tabs
                .get(&tab)
                .map(|(file, saved_revision)| (file.as_path(), *saved_revision))
                != Some((path, revision))
                || active.paths.manifests.contains_key(path)
                || project
                    .units
                    .iter()
                    .flat_map(|unit| &unit.targets)
                    .any(|target| target.source.as_deref() == Some(path)))
    }

    /// Applies ownership to both the canonical file and the paths used to open it.
    fn unsaved_source(
        &self,
        requested: &RequestedAction,
        shell: &Shell,
        tab: &Document,
        aliases: &Aliases,
        eligible: Option<&BTreeSet<PathBuf>>,
    ) -> Option<SourceRevision> {
        let project = &requested.project;
        let provider = requested.provider.as_ref();
        let session = tab.provider.session()?;
        let revision = session.revision();
        let status = session.status();
        let backing = tab.backing_file();
        let destination = shell.pending_save_path(tab.id);
        if status.saving
            && let Some(path) = destination.filter(|path| provider.affects_discovery(path))
            && eligible.is_none_or(|paths| paths.contains(path))
            && ownership(project, path)
                .or_else(|| eligible.map(|_| 0))
                .is_some_and(|depth| self.has_priority(path, depth))
        {
            return Some(SourceRevision {
                session,
                path: path.to_owned(),
                display: path.to_owned(),
                guards: Vec::new(),
                revision,
                waited: true,
            });
        }
        let tab_aliases = aliases
            .range((tab.id, PathBuf::new())..)
            .take_while(|((id, _), _)| *id == tab.id)
            .map(|((_, path), _)| path.as_path());
        let workspace_path = tab_aliases
            .clone()
            .chain(backing.filter(|path| self.owns_backing_file(project, tab.id, path, revision)))
            .filter(|path| {
                !provider.affects_discovery(path)
                    || eligible.is_none_or(|paths| paths.contains(*path))
            })
            .min_by_key(|path| !provider.affects_discovery(path));
        let (path, display) = if let Some(display) = workspace_path {
            (backing.unwrap_or(display), display)
        } else {
            let destination = destination.filter(|path| {
                self.owns_path(project, path)
                    && (!provider.affects_discovery(path)
                        || eligible.is_none_or(|paths| paths.contains(*path)))
            })?;
            (destination, destination)
        };
        (status.dirty || status.saving).then(|| SourceRevision {
            revision,
            session,
            path: path.to_owned(),
            display: display.to_owned(),
            guards: tab_aliases.map(Path::to_owned).collect(),
            waited: status.saving,
        })
    }

    /// Admits at most one new write. Only its completion, or a save already
    /// outstanding at approval, may resume this request.
    fn advance_launch(
        &self,
        mut pending: PendingLaunch,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.check_origin(&pending)?;
        if !pending.manifest_phase && self.manifest_needs_refresh() {
            return Err(manifest_changed());
        }
        while pending.waiting.is_empty() {
            let Some(id) = pending.queued.pop_front() else {
                let step = match pending.manifest_phase {
                    true => AliasStep::Select,
                    false => AliasStep::Admit,
                };
                return self.check_links(pending, step, cx);
            };
            let source = pending.sources.get_mut(&id).expect("queued revision");
            let tab = cx.shell.document(id);
            let status = source.check(cx.shell, tab)?;
            if !status.saving {
                if !status.dirty {
                    continue;
                }
                let provider = tab.expect("checked open tab").provider.clone();
                let event = SourceEvent::SaveForLaunch {
                    document: id,
                    through: source.guards.clone(),
                };
                provider
                    .handle(event.into(), cx)
                    .map_err(|error| source.save_error(&error.to_string()))?;
            }
            source.waited = true;
            pending.waiting.insert(save_path(cx.shell, id, source), id);
        }
        cx.shell.trace_mut().record(
            "launch.waiting-for-saves",
            pending.requested.definition.title,
        );
        cx.shell
            .set_status("Waiting for files to save before launching…");
        *self.preparing.borrow_mut() = Some(pending);
        Ok(())
    }

    fn check_origin(&self, pending: &PendingLaunch) -> Result<(), CommandError> {
        if !self
            .project()
            .is_some_and(|project| Arc::ptr_eq(&project, &pending.requested.project))
        {
            return Err(CommandError::failed(
                "The active project changed; request the action again",
            ));
        }
        Ok(())
    }

    fn manifest_needs_refresh(&self) -> bool {
        let state = self.state.borrow();
        state.active.manifest_revision != state.active.discovered_revision
    }

    /// Starts the launch when the window knows the configuration that the project has on
    /// the disk now.
    fn admit_launch(
        &self,
        mut pending: PendingLaunch,
        aliases: &Aliases,
        eligible: Option<&BTreeSet<PathBuf>>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if !self.shared.is_looking() {
            return self.start_checked(pending, aliases, eligible, cx);
        }
        pending.checked = Some((aliases.clone(), eligible.cloned()));
        *self.preparing.borrow_mut() = Some(pending);
        self.shared.when_looked(cx, |cx| {
            let Some(workspace) = cx.services.get::<ProjectWorkspace>() else {
                return;
            };
            let Some(mut pending) = workspace.take_pending_if(|it| it.checked.is_some()) else {
                return;
            };
            let verification = pending.verification();
            let (aliases, eligible) = pending.checked.take().expect("checked above");
            let started = workspace.start_checked(pending, &aliases, eligible.as_ref(), cx);
            if let Err(error) = started {
                workspace.launch_failed(verification, &error);
                report_blocked(error, cx);
            }
        });
        Ok(())
    }

    /// Validates all tabs once against the current provider model before spawn.
    fn start_checked(
        &self,
        pending: PendingLaunch,
        aliases: &Aliases,
        eligible: Option<&BTreeSet<PathBuf>>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if self.manifest_needs_refresh() {
            return Err(manifest_changed());
        }
        self.check_origin(&pending)?;
        self.available_on(&pending.action, &pending.launch.scope)
            .map_err(CommandError::failed)?;
        if !pending.requested.frozen {
            let current = self.requested_action(&pending.action, &pending.launch)?;
            if !current.same_configuration(&pending.requested) {
                return Err(CommandError::failed(
                    "The launch configuration changed; request the action again",
                ));
            }
        }
        let mut checked = 0;
        for tab in cx.shell.documents() {
            if let Some(source) = pending.sources.get(&tab.id) {
                checked += 1;
                let status = source.check(cx.shell, Some(tab))?;
                if source
                    .guards
                    .iter()
                    .any(|path| aliases.get(&(tab.id, path.clone())) != Some(&source.path))
                {
                    return Err(source.changed());
                }
                if status.dirty || status.saving {
                    return Err(source.changed());
                }
            } else if let Some(source) =
                self.unsaved_source(&pending.requested, cx.shell, tab, aliases, eligible)
            {
                return Err(source
                    .error("has new unsaved changes. Request the action again to include them"));
            }
        }
        if checked != pending.sources.len() {
            return Err(CommandError::failed(
                "An approved file was closed; request the action again",
            ));
        }

        self.start_requested(&pending.action, &pending.launch, pending.requested, cx)
    }

    /// Has the project read again, because it decides which files belong to it.
    fn refresh_launch(
        &self,
        mut pending: PendingLaunch,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let state = self.state.borrow();
        let revision = state.active.manifest_revision;
        let navigation_revision = state.active.navigation.revision;
        let question = state.active.read_again(true);
        drop(state);
        let asked = cx.services.host().ask(question, move |read, cx| {
            if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
                workspace.finish_refresh(revision, navigation_revision, read, cx);
            }
        });
        pending.asking = Some(Asking::Project(asked));
        cx.shell.set_status("Refreshing the project manifests…");
        *self.preparing.borrow_mut() = Some(pending);
        Ok(())
    }

    fn finish_refresh(
        &self,
        revision: u64,
        navigation_revision: u64,
        read: Result<ProjectRead, String>,
        cx: &mut CommandContext<'_>,
    ) {
        let Some(mut pending) = self.preparing.borrow_mut().take() else {
            return;
        };
        pending.asking = None;
        let verification = pending.verification();
        let finish = || {
            self.check_origin(&pending)?;
            let previous = pending.requested.project.clone();
            {
                let mut state = self.state.borrow_mut();
                let active = &mut state.active;
                if active.manifest_revision != revision {
                    return Err(CommandError::failed(
                        "The manifest was saved again during discovery; request the action again",
                    ));
                }
                let read = read.and_then(|read| Ok((read.model?, read.tree)));
                let (model, tree) = read.map_err(|reason| {
                    refresh::report_failure(active, reason.clone(), cx);
                    CommandError::failed(format!(
                        "Cannot refresh project manifests: {reason}. Fix the manifest and retry"
                    ))
                })?;
                if let Some(model) = model {
                    active.publish_model(model, cx);
                }
                if active.navigation.revision == navigation_revision {
                    active.show_tree(navigation::Navigation::of(&previous.root, tree));
                }
                active.reconcile_selection(cx);
                let current = active.current.as_ref().expect("checked project");
                pending.requested.project = Arc::clone(&current.project);
            }
            self.project_refreshed(&previous, &pending.requested.project, cx);
            self.check_links(pending, AliasStep::Select, cx)
        };
        if let Err(error) = finish() {
            self.launch_failed(verification, &error);
            report_blocked(error, cx);
        }
    }

    /// Checks the links of the workspace before they can tell which files belong to it.
    fn check_links(
        &self,
        mut pending: PendingLaunch,
        step: AliasStep,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.check_origin(&pending)?;
        let candidates = self.alias_candidates(&pending, cx.shell, &PathBindings::new(), None);
        let state = self.state.borrow();
        let revision = state.active.manifest_revision;
        let paths = state.active.paths.clone();
        let changed = state.active.changed_manifest_links.clone();
        drop(state);
        if candidates.is_empty()
            && paths.manifests.is_empty()
            && paths.targets.is_empty()
            && changed.is_empty()
        {
            return self.after_aliases(pending, step, &candidates, None, cx);
        }
        let documents = LaunchDocuments::capture(cx.shell);
        let aliases = candidates.iter();
        let check = CheckLinks {
            provider: pending.requested.provider.id().into(),
            root: pending.requested.project.root.clone(),
            aliases: aliases
                .map(|((_, alias), backing)| (alias.clone(), backing.clone()))
                .collect(),
            paths,
            changed,
            documents: documents.clone(),
        };
        let asked = AskedLinks {
            step,
            revision,
            candidates,
            documents,
        };
        let checking = cx.services.host().ask(check, move |checked, cx| {
            if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
                workspace.links_checked(asked, checked, cx);
            }
        });
        pending.asking = Some(Asking::Links(checking));
        cx.shell
            .set_status("Checking workspace paths before launching…");
        *self.preparing.borrow_mut() = Some(pending);
        Ok(())
    }

    /// Goes on with checked links, unless the open files have changed since then.
    fn links_checked(
        &self,
        asked: AskedLinks,
        checked: Result<CheckedLinks, String>,
        cx: &mut CommandContext<'_>,
    ) {
        let Some(mut pending) = self.preparing.borrow_mut().take() else {
            return;
        };
        pending.asking = None;
        let verification = pending.verification();
        let result = (|| {
            self.check_origin(&pending)?;
            let checked = checked.map_err(CommandError::failed)?;
            let documents = LaunchDocuments::capture(cx.shell);
            if asked.revision != self.state.borrow().active.manifest_revision
                || asked.documents.unsaved_paths != documents.unsaved_paths
                || checked.eligible.is_some() && asked.documents.open_paths != documents.open_paths
                || asked.candidates
                    != self.alias_candidates(&pending, cx.shell, &PathBindings::new(), None)
            {
                return Err(CommandError::failed(
                    "The open workspace files changed; request the action again",
                ));
            }
            let mut blocked = None;
            for (path, backing) in &checked.moved_manifests {
                let displaced = cx.shell.documents().iter().find(|tab| {
                    tab.backing_file() == Some(backing)
                        && (pending.sources.contains_key(&tab.id)
                            || tab.provider.session().is_some_and(|document| {
                                let status = document.status();
                                status.dirty || status.saving
                            }))
                });
                self.retire_link(displaced.map(|tab| tab.id), backing, path, cx.shell);
                if displaced.is_some() || !pending.manifest_phase {
                    blocked = Some(path);
                }
            }
            if let Some((path, backing)) = &checked.moved_target {
                self.retire_link(None, backing, path, cx.shell);
                blocked = Some(path);
            }
            if let Some(path) = blocked {
                return Err(link_changed(path));
            }
            if let Some((path, backing)) = &checked.moved_alias {
                let document = (asked.candidates.iter())
                    .find(|((_, alias), file)| alias == path && *file == backing)
                    .map(|((document, _), _)| *document);
                self.retire_link(document, backing, path, cx.shell);
                return Err(link_changed(path));
            }
            let eligible = checked.eligible.as_ref();
            let aliases = self.alias_candidates(&pending, cx.shell, &checked.resolved, eligible);
            self.after_aliases(pending, asked.step, &aliases, eligible, cx)
        })();
        if let Err(error) = result {
            self.launch_failed(verification, &error);
            report_blocked(error, cx);
        }
    }

    fn alias_candidates(
        &self,
        pending: &PendingLaunch,
        shell: &Shell,
        replacements: &PathBindings,
        eligible: Option<&BTreeSet<PathBuf>>,
    ) -> Aliases {
        let project = &pending.requested.project;
        let state = self.state.borrow();
        let mut aliases = BTreeMap::new();
        for tab in shell.documents() {
            let Some(path) = tab.backing_file() else {
                continue;
            };
            let Some(document) = tab.provider.session() else {
                continue;
            };
            let status = document.status();
            if !pending.sources.contains_key(&tab.id) && !status.dirty && !status.saving {
                continue;
            }
            let provider = pending.requested.provider.as_ref();
            let manifests = state.active.paths.manifests.get(path).into_iter().flatten();
            let targets = state.active.paths.targets.get(path).into_iter().flatten();
            let remembered = tab.opened_paths().filter(|alias| {
                !state.active.changed_manifest_links.contains(*alias)
                    && !state
                        .active
                        .paths
                        .targets
                        .iter()
                        .chain(&state.active.paths.manifests)
                        .any(|(backing, paths)| **backing != *path && paths.contains(*alias))
            });
            let resolved = replacements.get(path).into_iter().flatten();
            for alias in manifests
                .chain(resolved)
                .map(PathBuf::as_path)
                .chain(remembered)
            {
                let member = eligible.is_some_and(|members| members.contains(alias));
                let manifest = provider.affects_discovery(alias);
                let depth = ownership(project, alias);
                if (alias != path || member && depth.is_none())
                    && depth
                        .or(member.then_some(0))
                        .is_some_and(|depth| self.has_priority(alias, depth))
                    && (manifest && (eligible.is_none() || member)
                        || !manifest && !pending.manifest_phase)
                {
                    aliases.insert((tab.id, alias.to_owned()), path.to_owned());
                }
            }
            if !pending.manifest_phase
                && self.owns_backing_file(project, tab.id, path, document.revision())
            {
                for alias in targets {
                    aliases.insert((tab.id, alias.clone()), path.to_owned());
                }
            }
        }
        aliases
    }

    /// Invalidates discovery before a retry can use a manifest or target link that moved.
    fn retire_link(&self, tab: Option<DocumentId>, backing: &Path, alias: &Path, shell: &Shell) {
        let displaced = tab.and_then(|id| {
            let document = shell.document(id)?.provider.session()?;
            Some((id, document.revision()))
        });
        let mut state = self.state.borrow_mut();
        let State { active, others, .. } = &mut *state;
        for session in std::iter::once(active).chain(others.values_mut()) {
            let removed = session
                .paths
                .manifests
                .get_mut(backing)
                .is_some_and(|paths| paths.remove(alias));
            if !removed && !session.changed_manifest_links.contains(alias) {
                if let Some(paths) = session.paths.targets.get_mut(backing)
                    && paths.remove(alias)
                {
                    if paths.is_empty() {
                        session.paths.targets.remove(backing);
                    }
                    session.manifest_revision += 1;
                }
                continue;
            }
            if session
                .paths
                .manifests
                .get(backing)
                .is_some_and(BTreeSet::is_empty)
            {
                session.paths.manifests.remove(backing);
            }
            session.former_manifest_tabs.retain(|id, (path, _)| {
                shell.document(*id).and_then(Document::backing_file) == Some(path.as_path())
            });
            if let Some((tab, revision)) = displaced {
                session
                    .former_manifest_tabs
                    .insert(tab, (backing.to_owned(), revision));
            }
            session.changed_manifest_links.insert(alias.to_owned());
            session.manifest_revision += 1;
        }
    }

    fn after_aliases(
        &self,
        pending: PendingLaunch,
        step: AliasStep,
        aliases: &Aliases,
        eligible: Option<&BTreeSet<PathBuf>>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.check_origin(&pending)?;
        match step {
            AliasStep::Select => self.select_files(pending, aliases, eligible, cx),
            AliasStep::Admit => self.admit_launch(pending, aliases, eligible, cx),
        }
    }

    fn take_pending_if(
        &self,
        matches: impl FnOnce(&PendingLaunch) -> bool,
    ) -> Option<PendingLaunch> {
        let mut waiting = self.preparing.borrow_mut();
        if waiting.as_ref().is_some_and(matches) {
            waiting.take()
        } else {
            None
        }
    }
}

impl SourceRevision {
    fn check(&self, shell: &Shell, tab: Option<&Document>) -> Result<SaveStatus, CommandError> {
        let status = self.session.status();
        let same_tab = tab.and_then(|tab| tab.provider.session()).as_ref() == Some(&self.session);
        let pending_path = tab.and_then(|tab| shell.pending_save_path(tab.id));
        if !same_tab
            || (pending_path != Some(self.path.as_path()) && self.session.path() != self.path)
            || self.session.revision() != self.revision
        {
            return Err(self.changed());
        }
        if !status.saving {
            if self.waited
                && let Some(error) = &status.error
            {
                return Err(self.save_error(error));
            }
            if let Some(conflict) = &status.external {
                let conflict = conflict.message(true);
                return Err(self.error(&format!("{conflict}. Resolve the disk conflict and retry")));
            }
            if shell.edit_file_reserved(&self.path, self.session.file_identity()) {
                return Err(self.error("has a workspace edit in progress. Wait for it and retry"));
            }
        }
        Ok(status)
    }

    fn changed(&self) -> CommandError {
        self.error("changed after launch was requested. Request the action again")
    }

    fn save_error(&self, error: &str) -> CommandError {
        self.error(&format!(
            "could not be saved ({error}). Fix the problem and retry"
        ))
    }

    fn error(&self, reason: &str) -> CommandError {
        CommandError::failed(format!(
            "Launch stopped. {}: {reason}",
            self.display.display()
        ))
    }
}

/// The completion names the write destination for Save As and the current path for Save.
fn save_path(shell: &Shell, id: DocumentId, source: &SourceRevision) -> PathBuf {
    shell
        .pending_save_path(id)
        .map_or_else(|| source.session.path(), Path::to_owned)
}

/// Matches workspace contents, including external member roots and target sources.
pub(super) fn ownership(project: &Project, path: &Path) -> Option<usize> {
    std::iter::once(project.root.as_path())
        .chain(
            project
                .units
                .iter()
                .filter_map(|unit| unit.manifest.parent()),
        )
        .filter(|root| path.starts_with(root))
        .map(|root| root.components().count())
        .chain(
            project
                .units
                .iter()
                .flat_map(|unit| &unit.targets)
                .filter(|target| target.source.as_deref() == Some(path))
                .map(|_| path.components().count()),
        )
        .max()
}

impl Session {
    fn declares_cargo_input(&self, path: &Path) -> bool {
        self.paths.targets.contains_key(path) || self.paths.manifests.contains_key(path)
    }

    fn cargo_package_root(&self, path: &Path, include_workspace: bool) -> Option<&Path> {
        let project = &self.current.as_ref()?.project;
        project
            .units
            .iter()
            .filter_map(|unit| unit.manifest.parent())
            .chain(include_workspace.then_some(project.root.as_path()))
            .filter(|root| path.starts_with(root))
            .max_by_key(|root| root.components().count())
    }

    fn is_cargo(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|open| open.project.provider == "cargo")
    }

    fn cargo_input_root(&self, path: &Path) -> Option<&Path> {
        let unknown_inputs = self.verification.inputs_may_be_missing();
        if !unknown_inputs && !verification::is_cargo_input(path) {
            return None;
        }
        let include_workspace =
            unknown_inputs || path.extension().is_none_or(|extension| extension != "rs");
        let root = self.cargo_package_root(path, include_workspace)?;
        let relative = path.strip_prefix(root).expect("path is in package");
        (!relative.starts_with("target")
            && !relative
                .components()
                .any(|part| matches!(part.as_os_str().to_str(), Some(".git" | ".retrowork"))))
        .then_some(root)
    }

    fn cargo_parents<'a>(path: &'a Path, root: &'a Path) -> impl Iterator<Item = &'a Path> {
        path.ancestors()
            .skip(1)
            .take_while(move |folder| *folder != root && folder.starts_with(root))
    }

    pub(super) fn unscanned_cargo_parents<'a>(
        &'a self,
        path: &'a Path,
    ) -> impl Iterator<Item = &'a Path> {
        self.cargo_input_root(path)
            .into_iter()
            .flat_map(move |root| Self::cargo_parents(path, root))
            .filter(|folder| !self.paths.cargo_boundaries.contains_key(*folder))
    }

    /// Known declarations and compiler inputs override package ancestry. Every intervening
    /// directory must be accounted for before ancestry alone establishes ownership.
    pub(super) fn cargo_input_owner(&self, path: &Path, probed: &CargoBoundaries) -> Option<bool> {
        if !self.is_cargo() {
            return Some(false);
        }
        if self.declares_cargo_input(path) || self.verification.contains_input(path) {
            return Some(true);
        }
        let Some(root) = self.cargo_input_root(path) else {
            return Some(false);
        };
        let mut known = true;
        for folder in Self::cargo_parents(path, root) {
            match probed
                .get(folder)
                .or_else(|| self.paths.cargo_boundaries.get(folder))
            {
                Some(true) => return Some(false),
                Some(false) => {}
                None => known = false,
            }
        }
        known.then_some(true)
    }

    /// Uses only published discovery and compiler evidence.
    pub(super) fn owns_cargo_input(&self, path: &Path) -> bool {
        self.cargo_input_owner(path, &CargoBoundaries::new())
            .or_else(|| {
                self.refresh
                    .cargo_documents
                    .get(path)
                    .map(|document| document.owned)
            })
            == Some(true)
    }
}

impl ProjectWorkspace {
    /// Finds open Cargo projects already known to own this input or its verified aliases.
    pub fn cargo_projects_for_source(&self, path: &Path, aliases: &[PathBuf]) -> Vec<Arc<Project>> {
        let state = self.state.borrow();
        std::iter::once(&state.active)
            .chain(state.others.values())
            .filter(|session| {
                std::iter::once(path)
                    .chain(aliases.iter().map(PathBuf::as_path))
                    .any(|file| session.owns_cargo_input(file))
            })
            .filter_map(|session| session.current.as_ref())
            .map(|open| Arc::clone(&open.project))
            .collect()
    }

    /// Reports the latest owned save's original revision, if any, after resolving ownership.
    pub fn observe_cargo_saves(
        &self,
        cx: &mut ActivationContext<'_>,
        observer: CargoSaveObserver,
    ) -> Result<(), ActivationError> {
        self.cargo_save_observers
            .register(cx, &format!("cargo-save:{}", cx.module()), observer)
    }

    pub(super) fn cargo_save_resolved(
        &self,
        project: Arc<Project>,
        revision: Option<u64>,
        cx: &mut CommandContext<'_>,
    ) {
        for observer in self.cargo_save_observers.values() {
            let project = Arc::clone(&project);
            let _ = observer.call_with(cx, |observe, cx| observe(project, revision, cx));
        }
    }

    fn update_cargo_sources<'a>(
        &self,
        paths: impl IntoIterator<Item = &'a Path> + Clone,
        change: CargoSourceChange,
        cx: &mut CommandContext<'_>,
    ) {
        let saved = {
            let mut state = self.state.borrow_mut();
            let State { active, others, .. } = &mut *state;
            let mut saved = Vec::new();
            for session in std::iter::once(active).chain(others.values_mut()) {
                let mut uncertain = Vec::new();
                let owned = paths.clone().into_iter().any(|path| {
                    match session.cargo_input_owner(path, &CargoBoundaries::new()) {
                        Some(owned) => owned && change != CargoSourceChange::Open,
                        None => {
                            uncertain.push(path);
                            false
                        }
                    }
                });
                let revision =
                    if change != CargoSourceChange::Open && (owned || !uncertain.is_empty()) {
                        session.verification.source_revision += 1;
                        session.verification.source_revision
                    } else {
                        0
                    };
                if owned {
                    session.verification.changed_source_revision = revision;
                    if change == CargoSourceChange::Saved {
                        saved.push((
                            Arc::clone(&session.current.as_ref().expect("open project").project),
                            revision,
                        ));
                    }
                    continue;
                }
                let mut queued = false;
                for path in uncertain {
                    if change == CargoSourceChange::Open
                        && session.refresh.has_current_cargo_document(path)
                    {
                        continue;
                    }
                    let pending = session
                        .refresh
                        .cargo_sources
                        .entry(path.to_owned())
                        .or_insert_with(|| {
                            queued = true;
                            Default::default()
                        });
                    if revision != 0 {
                        pending.revision = revision;
                    }
                    if change == CargoSourceChange::Saved {
                        pending.save_revision = revision;
                    }
                }
                if queued || (revision != 0 && session.refresh.cargo_inputs_error.is_some()) {
                    session.refresh.want_cargo_inputs();
                }
            }
            saved
        };
        for (project, revision) in saved {
            self.cargo_save_resolved(project, Some(revision), cx);
        }
    }
}

impl ProjectWorkspace {
    /// Finds out to which Cargo packages the open documents belong.
    fn follow_cargo_documents(&self, cx: &mut CommandContext<'_>) {
        {
            let state = self.state.borrow();
            if !std::iter::once(&state.active)
                .chain(state.others.values())
                .any(Session::is_cargo)
            {
                return;
            }
        }
        let paths: BTreeSet<_> = cx
            .shell
            .documents()
            .iter()
            .flat_map(|tab| {
                tab.backing_file()
                    .into_iter()
                    .chain(tab.opened_paths())
                    .map(Path::to_owned)
            })
            .collect();
        {
            let mut state = self.state.borrow_mut();
            let State { active, others, .. } = &mut *state;
            for session in std::iter::once(active).chain(others.values_mut()) {
                session
                    .refresh
                    .cargo_documents
                    .retain(|path, _| paths.contains(path));
            }
        }
        self.update_cargo_sources(
            paths.iter().map(PathBuf::as_path),
            CargoSourceChange::Open,
            cx,
        );
    }

    /// Has the configurations read at once whose file was just saved.
    fn configuration_saved(&self, path: &Path, aliases: &[PathBuf]) {
        let state = self.state.borrow();
        let mut projects = std::iter::once(&state.active)
            .chain(state.others.values())
            .filter_map(Session::project);
        if projects.any(|project| {
            let shared = project.root.join(config::CONFIG_PATH);
            shared == path || aliases.contains(&shared)
        }) {
            self.shared.look();
        }
    }
}

/// Whether the path can affect this project's discovered model.
fn is_manifest(project: &Project, provider: &dyn ProjectProvider, path: &Path) -> bool {
    provider.affects_discovery(path) && ownership(project, path).is_some()
}

/// The root and previously discovered member manifests remain eligible while the model is stale.
fn known_manifest(project: &Project, path: &Path) -> bool {
    path.parent() == Some(project.root.as_path())
        || project
            .units
            .iter()
            .any(|unit| unit.manifest.parent() == path.parent())
}

pub(super) fn report_blocked(error: CommandError, cx: &mut CommandContext<'_>) {
    let message = error.to_string();
    cx.shell.trace_mut().record("launch.blocked", &message);
    cx.shell.report_failure(message);
}

impl DocumentObserver for ProjectWorkspace {
    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        self.update_coverage(cx);
        self.mark_tests(cx);
        self.follow(cx);
        self.mark_problems(cx.shell);
        self.follow_problems(cx.shell);
        self.follow_cargo_documents(cx);
        self.read_changed(cx);
    }

    fn document_reloaded(&self, path: &Path, cx: &mut CommandContext<'_>) {
        self.update_cargo_sources([path], CargoSourceChange::Changed, cx);
    }

    fn files_moved(&self, source: &Path, destination: &Path, _cx: &mut CommandContext<'_>) {
        self.follow_moved(source, destination);
    }

    fn workspace_files_edited(&self, paths: &[PathBuf], cx: &mut CommandContext<'_>) {
        self.update_cargo_sources(
            paths.iter().map(PathBuf::as_path),
            CargoSourceChange::Changed,
            cx,
        );
    }

    fn document_save_finished(
        &self,
        path: &Path,
        aliases: &[PathBuf],
        succeeded: bool,
        cx: &mut CommandContext<'_>,
    ) {
        if succeeded {
            self.keep_places(path, cx.shell);
            self.configuration_saved(path, aliases);
            self.update_cargo_sources(
                std::iter::once(path).chain(aliases.iter().map(PathBuf::as_path)),
                CargoSourceChange::Saved,
                cx,
            );
            let mut state = self.state.borrow_mut();
            let State { active, others, .. } = &mut *state;
            for session in std::iter::once(active).chain(others.values_mut()) {
                if let Some(current) = &session.current
                    && current.provider.as_ref().is_some_and(|provider| {
                        session.paths.manifests.contains_key(path)
                            || provider
                                .discovery_inputs(&current.project)
                                .iter()
                                .any(|input| input == path || aliases.contains(input))
                            || std::iter::once(path)
                                .chain(aliases.iter().map(PathBuf::as_path))
                                .any(|name| is_manifest(&current.project, provider.as_ref(), name))
                    })
                {
                    session.manifest_revision += 1;
                    session.request_refresh();
                }
            }
        } else if let Some(tab) = cx
            .shell
            .documents()
            .iter()
            .find(|tab| tab.backing_file() == Some(path))
            && let Some(alias) = tab
                .provider
                .session()
                .and_then(|session| session.status().changed_alias)
        {
            self.retire_link(Some(tab.id), path, &alias, cx.shell);
        }
        let Some(mut pending) = self.take_pending_if(|pending| pending.waiting.contains_key(path))
        else {
            return;
        };
        let verification = pending.verification();
        let id = pending.waiting.remove(path).expect("matched completion");
        let result = (|| {
            let source = &pending.sources[&id];
            let status = source.check(cx.shell, cx.shell.document(id))?;
            if status.saving {
                pending.waiting.insert(save_path(cx.shell, id, source), id);
            } else if status.dirty {
                pending.queued.push_front(id);
            }
            self.advance_launch(pending, cx)
        })();
        if let Err(error) = result {
            self.launch_failed(verification, &error);
            report_blocked(error, cx);
        }
    }
}
