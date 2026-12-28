//! Package-scoped dependency actions share Projects task and editor ownership.

use super::{actions::*, *};
use retrowork_host::{
    place::Place,
    work::{self, Lost, Never},
};
use retrowork_platform::{
    Question,
    document_file::{FileIdentity, file_identity, identity},
    document_session::DocumentSession,
};
use serde::{Deserialize, Serialize};

/// A package selected through its Dependencies node in an open project session.
#[derive(Clone)]
pub struct DependencyPackage {
    session: u64,
    root: PathBuf,
    unit: String,
    manifest: PathBuf,
}

impl DependencyPackage {
    /// The selected package's name as known to the provider.
    pub fn name(&self) -> &str {
        &self.unit
    }

    /// The workspace directory containing shared build-tool files.
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl ProjectWorkspace {
    /// Captures the package under the selected Dependencies node for its provider.
    pub fn selected_dependency_package(&self, provider: &str) -> Result<DependencyPackage, String> {
        let state = self.state.borrow();
        let session = &state.active;
        let current = session
            .current
            .as_ref()
            .ok_or("Select a Dependencies node")?;
        let unit = session
            .selected
            .as_deref()
            .and_then(|node| node.split_once('/'))
            .and_then(|(_, node)| node.strip_prefix("package:"))
            .and_then(|node| node.strip_suffix("/dependencies"))
            .filter(|_| current.project.provider == provider)
            .and_then(|unit| current.project.unit(unit))
            .ok_or("Select a Dependencies node")?;
        Ok(DependencyPackage {
            session: session.id,
            root: current.project.root.clone(),
            unit: unit.id.clone(),
            manifest: unit.manifest.clone(),
        })
    }

    /// Previews a provider action and reserves its manifest and lockfile after consent.
    /// Build configurations and automatic source saves do not apply to this action.
    ///
    /// `asked` learns when the user is asked for the consent, or why the action cannot
    /// run. Nothing more happens if the user closes the present dialog before that, or
    /// if the returned handle is dropped.
    pub fn confirm_dependency_action(
        &self,
        package: &DependencyPackage,
        definition: &'static ActionDefinition,
        lockfile: &Path,
        plan: impl Fn(&Unit, &serde_json::Value) -> Result<task::ProcessSpec, String> + 'static,
        asked: impl FnOnce(Result<(), CommandError>, &mut CommandContext<'_>) + 'static,
        cx: &mut CommandContext<'_>,
    ) -> Result<Running<Never>, CommandError> {
        let action = DependencyAction {
            package: package.clone(),
            definition,
            lockfile: lockfile.to_owned(),
            plan: Box::new(plan),
        };
        let (requested, spec, find) = self.plan_dependency_action(&action)?;
        let typed = requested.provider.typed(&spec);
        let detail = format!(
            "Working directory: {}\n{}",
            spec.cwd.display(),
            shown_command(&typed, &spec.cwd, &BTreeSet::new()),
        );
        let question = Question {
            kind: "dependency-command",
            title: definition.title.into(),
            detail,
            agree: "Run",
            enter: retrowork_platform::Answer::Agree,
        };
        let dialog = cx.shell.active_view(ViewLocation::Dialog).cloned();
        Ok(cx.services.host().ask(find, move |found, cx| {
            if cx.shell.active_view(ViewLocation::Dialog) != dialog.as_ref() {
                return;
            }
            let confirm = |files: ManifestFiles, cx: &mut CommandContext<'_>| {
                files.clean_documents(cx.shell)?;
                cx.confirm_action(question, move |cx| action.agreed(spec, files, cx))
                    .map_err(CommandError::failed)
            };
            let found = found.map_err(CommandError::failed);
            let shown = found.and_then(|files| confirm(files, cx));
            asked(shown, cx);
        }))
    }

    /// Finds out how the action runs now, and what is to be known of its files.
    fn plan_dependency_action(
        &self,
        action: &DependencyAction,
    ) -> Result<(RequestedAction, task::ProcessSpec, FindManifests), CommandError> {
        self.idle().map_err(CommandError::failed)?;
        let package = &action.package;
        let state = self.state.borrow();
        let session = &state.active;
        let current = session
            .current
            .as_ref()
            .filter(|current| session.id == package.session && current.project.root == package.root)
            .and_then(|current| {
                let unit = current.project.unit(&package.unit)?;
                (unit.manifest == package.manifest).then_some((current, unit))
            });
        let Some((current, unit)) = current else {
            return Err(CommandError::failed(
                "The selected package changed. Request the action again.",
            ));
        };
        let provider = current.provider.as_ref();
        let workspace = provider.and_then(|it| it.workspace_manifest(&package.root));
        let manifests = session.paths.manifests.keys();
        let find = FindManifests {
            writes: [&package.manifest, &action.lockfile]
                .into_iter()
                .cloned()
                .chain(workspace)
                .collect(),
            reads: manifests.map(|path| path.to_path_buf()).collect(),
        };
        let requested = RequestedAction::manifest_action(current, action.definition)?;
        let spec = (action.plan)(unit, &session.configured.facts);
        Ok((requested, spec.map_err(CommandError::failed)?, find))
    }

    /// Starts an action that the user has agreed to, unless something is not as it was
    /// then.
    fn start_dependency_action(
        &self,
        action: &DependencyAction,
        agreed: (task::ProcessSpec, ManifestFiles),
        files: ManifestFiles,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (requested, spec, _) = self.plan_dependency_action(action)?;
        if spec != agreed.0 || !files.are(&agreed.1) {
            return Err(action.changed());
        }
        let documents = files.clean_documents(cx.shell)?;
        let writes = files.writes.into_iter().collect();
        let lease = (cx.shell.reserve_edit(writes))
            .ok_or_else(|| CommandError::failed("A workspace edit is in progress"))?;
        for document in documents {
            (document.protect_edits(&lease)).map_err(CommandError::failed)?;
        }
        let id = ActionId::new(action.definition.id)
            .map_err(|error| CommandError::failed(error.to_string()))?;
        let launch = Launch::of(Scope::Unit(action.package.unit.clone()));
        let prepared = PreparedAction::manifest_edit(spec, lease);
        self.spawn_action(&id, &launch, requested, prepared, cx)
    }
}

/// Plans the command for a package with what is known of the build tool.
type Plan = dyn Fn(&Unit, &serde_json::Value) -> Result<task::ProcessSpec, String>;

/// A command that changes the dependencies of a package.
struct DependencyAction {
    package: DependencyPackage,
    definition: &'static ActionDefinition,
    lockfile: PathBuf,
    plan: Box<Plan>,
}

impl DependencyAction {
    /// Looks at the files once more after the user has agreed to change them.
    fn agreed(
        self,
        spec: task::ProcessSpec,
        files: ManifestFiles,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let projects = workspace(cx)?;
        let (_, current, find) = projects.plan_dependency_action(&self)?;
        if spec != current {
            return Err(self.changed());
        }
        let looked = cx.services.host().ask(find, move |found, cx| {
            let started = found.map_err(CommandError::failed).and_then(|found| {
                workspace(cx)?.start_dependency_action(&self, (spec, files), found, cx)
            });
            if let Err(error) = started {
                cx.shell.report_failure(error.to_string());
            }
        });
        looked.detach();
        Ok(())
    }

    fn changed(&self) -> CommandError {
        CommandError::failed(
            "The package, toolchain or manifest changed. Request the action again.",
        )
    }
}

fn workspace(cx: &CommandContext<'_>) -> Result<Rc<ProjectWorkspace>, CommandError> {
    (cx.services.get::<ProjectWorkspace>())
        .ok_or_else(|| CommandError::failed("Project service unavailable"))
}

/// Asks for the files of a dependency command.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindManifests {
    /// Those that it may replace.
    writes: Vec<PathBuf>,
    /// Other manifests of the workspace, which it may read.
    reads: BTreeSet<PathBuf>,
}

impl work::Question for FindManifests {
    const NAME: &'static str = "find the files of a dependency command";
    type Answer = Result<ManifestFiles, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let files = place.files();
        let known = |path: PathBuf| {
            let file = file_identity(files, &path);
            (path, file)
        };
        let writes = self.writes.iter().map(|path| identity(files, path));
        Ok(ManifestFiles {
            writes: writes.map(known).collect(),
            reads: self.reads.into_iter().map(known).collect(),
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// The files of a dependency command by their paths without links, with what tells them
/// from others that are there later.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ManifestFiles {
    writes: BTreeMap<PathBuf, Option<FileIdentity>>,
    reads: BTreeMap<PathBuf, Option<FileIdentity>>,
}

impl ManifestFiles {
    /// Whether the command replaces the same files and reads the same paths as before.
    fn are(&self, before: &Self) -> bool {
        self.writes == before.writes && self.reads.keys().eq(before.reads.keys())
    }

    /// The open documents that the command may replace. Fails when one of the files has
    /// unsaved changes.
    fn clean_documents(&self, shell: &Shell) -> Result<Vec<DocumentSession>, CommandError> {
        for (path, file) in &self.writes {
            if let Some(reason) = shell.file_reservation_reason(path, *file) {
                return Err(CommandError::failed(format!(
                    "{}: {reason}",
                    path.display()
                )));
            }
        }
        let mut clean = Vec::new();
        for doc in shell.documents() {
            let Some(session) = doc.provider.session() else {
                continue;
            };
            let Some(path) = session.backing_path() else {
                continue;
            };
            let identity = session.file_identity();
            let is_among = |files: &BTreeMap<PathBuf, Option<FileIdentity>>| {
                files.contains_key(&path)
                    || identity.is_some() && files.values().any(|file| *file == identity)
            };
            let written = is_among(&self.writes);
            let status = session.status();
            if (status.dirty || status.saving) && (written || is_among(&self.reads)) {
                return Err(CommandError::failed(format!(
                    "Save or discard the edits in {} before running the dependency command",
                    path.display(),
                )));
            }
            if written {
                clean.push(session);
            }
        }
        Ok(clean)
    }
}
