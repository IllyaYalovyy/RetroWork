//! Package-scoped dependency actions share Projects task and editor ownership.

use super::{actions::*, *};
use retrowork_platform::{
    Question,
    document_file::{FileIdentity, file_identity, identity},
    document_session::DocumentSession,
};
use std::cell::OnceCell;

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
    pub fn confirm_dependency_action(
        &self,
        package: &DependencyPackage,
        definition: &'static ActionDefinition,
        lockfile: &Path,
        plan: impl Fn(&Unit, &serde_json::Value) -> Result<task::ProcessSpec, String> + 'static,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let launch = Launch::of(Scope::Unit(package.unit.clone()));
        let (files, action, spec) = self.dependency_plan(package, lockfile, definition, &plan)?;
        files.clean_documents(cx.shell)?;
        let typed = action.provider.typed(&spec);
        let detail = format!(
            "Working directory: {}\n{}",
            spec.cwd.display(),
            shown_command(&typed, &spec.cwd, &BTreeSet::new()),
        );
        let package = package.clone();
        let lockfile = lockfile.to_owned();
        cx.confirm_action(
            Question {
                kind: "dependency-command",
                title: definition.title.into(),
                detail,
                agree: "Run",
                enter: retrowork_platform::Answer::Agree,
            },
            move |cx| {
                let projects = cx
                    .services
                    .get::<ProjectWorkspace>()
                    .ok_or_else(|| CommandError::failed("Project service unavailable"))?;
                let (current_files, requested, current_spec) =
                    projects.dependency_plan(&package, &lockfile, definition, &plan)?;
                if spec != current_spec || files != current_files {
                    return Err(CommandError::failed(
                        "The package, toolchain or manifest changed. Request the action again.",
                    ));
                }
                let documents = current_files.clean_documents(cx.shell)?;
                let lease = cx
                    .shell
                    .reserve_edit(current_files.writes)
                    .ok_or_else(|| CommandError::failed("A workspace edit is in progress"))?;
                for document in documents {
                    document
                        .protect_edits(&lease)
                        .map_err(CommandError::failed)?;
                }
                let action = ActionId::new(definition.id)
                    .map_err(|error| CommandError::failed(error.to_string()))?;
                let prepared = PreparedAction::manifest_edit(current_spec, lease);
                projects.spawn_action(&action, &launch, requested, prepared, cx)
            },
        )
        .map_err(CommandError::failed)
    }

    fn dependency_plan(
        &self,
        package: &DependencyPackage,
        lockfile: &Path,
        definition: &'static ActionDefinition,
        plan: &impl Fn(&Unit, &serde_json::Value) -> Result<task::ProcessSpec, String>,
    ) -> Result<(ManifestFiles, RequestedAction, task::ProcessSpec), CommandError> {
        self.idle().map_err(CommandError::failed)?;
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
        let here = retrowork_platform::here();
        let files = here.files();
        let mut paths = BTreeSet::from([
            identity(files, &package.manifest),
            identity(files, lockfile),
        ]);
        if let Some(root) = current
            .provider
            .as_ref()
            .and_then(|provider| provider.workspace_manifest(&package.root))
        {
            paths.insert(identity(files, &root));
        }
        let writes = paths
            .into_iter()
            .map(|path| {
                let file = file_identity(files, &path);
                (path, file)
            })
            .collect();
        let manifests = session.paths.manifests.keys().cloned().collect();
        let files = ManifestFiles { writes, manifests };
        let requested = RequestedAction::manifest_action(current, definition)?;
        let spec = plan(unit, &session.configured.facts).map_err(CommandError::failed)?;
        Ok((files, requested, spec))
    }
}

/// Files the command may replace, and other workspace manifests it may read.
#[derive(PartialEq, Eq)]
struct ManifestFiles {
    writes: Vec<(PathBuf, Option<FileIdentity>)>,
    manifests: BTreeSet<PathBuf>,
}

impl ManifestFiles {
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
        let manifest_identities = OnceCell::new();
        for doc in shell.documents() {
            let Some(session) = doc.provider.session() else {
                continue;
            };
            let Some(path) = session.backing_path() else {
                continue;
            };
            let identity = session.file_identity();
            let written = self
                .writes
                .iter()
                .any(|(file, disk)| file == &path || (identity.is_some() && identity == *disk));
            let status = session.status();
            if (status.dirty || status.saving)
                && (written
                    || self.manifests.contains(&path)
                    || identity.is_some_and(|file| {
                        manifest_identities
                            .get_or_init(|| {
                                self.manifests
                                    .iter()
                                    .filter_map(|path| {
                                        file_identity(retrowork_platform::here().files(), path)
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .contains(&file)
                    }))
            {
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
