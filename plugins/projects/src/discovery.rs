//! Finds out, beside the files, which project a folder has.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};

use retrowork_host::{
    RawPath,
    files::Files,
    place::Place,
    task::{self, ProcessSpec},
    work::{Cancellation, Link, Lost, Work},
};
use retrowork_platform::document_file;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    DISCOVERY_TIMEOUT, MAX_DISCOVERY_BYTES, Project, ProjectProvider, Tools,
    config::{self, CONFIG_PATH, LogicalRoot, ProjectConfig},
    navigation::{self, Shown, Tree},
    refresh::{
        boundaries::{CargoBoundaries, cargo_package_boundaries},
        watch::WatchProject,
    },
    works::{self, FILES_ONLY},
};
/// The paths by which a project knows its files, by the files that they lead to.
pub(crate) type PathBindings = BTreeMap<RawPath, BTreeSet<PathBuf>>;

/// The files that a project was read from.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct ProjectPaths {
    pub(crate) manifests: PathBindings,
    pub(crate) targets: PathBindings,
    /// The packages in its folders, also those that are no members.
    pub(crate) cargo_boundaries: CargoBoundaries,
}

/// What opening may do with a folder that has no project metadata. Existing
/// metadata is always used as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum OpenMode {
    /// Returns to a project of the last session: never writes metadata, and refuses a
    /// folder whose provider needs it.
    Reopen,
    /// Returns in the same way to one of the recent projects, which leaves their list
    /// when it is no project any more.
    Recent,
    /// Opens a folder the user chose: creates metadata only if its provider
    /// needs it.
    Folder,
    /// Opens a project that was just generated and always creates metadata.
    Created,
}

/// Opens a folder as a project.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct OpenFolder {
    /// The path as the user typed it or as it was known before.
    pub(crate) folder: RawPath,
    pub(crate) mode: OpenMode,
    /// The folders of the projects that are open.
    pub(crate) open: BTreeSet<PathBuf>,
    /// The ids of the providers that can open it.
    pub(crate) providers: Vec<String>,
    /// The row that was selected in the project last.
    pub(crate) selected: Option<String>,
}

/// The folder gets a configuration as soon as the window answers with [`GoOn`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Creates;

/// Lets [`OpenFolder`] go on. From here on the window waits for its answer.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct GoOn;

/// The answer of [`OpenFolder`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Looked {
    /// The folder without links, or the path that a missing one would have. `None` if
    /// nobody looked.
    pub(crate) folder: Option<RawPath>,
    pub(crate) found: Result<Found, Refused>,
}

/// What a folder has.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Found {
    /// A project that is open already.
    Open,
    New(Box<NewProject>),
}

/// All that a window needs to show a project.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct NewProject {
    pub(crate) project: Project,
    pub(crate) paths: ProjectPaths,
    /// What the provider learned about the tools.
    #[serde(with = "retrowork_host::json")]
    pub(crate) facts: Value,
    /// The text of its configuration, if there is one.
    pub(crate) configuration: Option<String>,
    pub(crate) watch: WatchProject,
    pub(crate) tree: Tree,
}

/// Why a folder was not opened.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Refused {
    /// It is not there.
    Missing(String),
    /// It is no project, and was not to become one.
    NoProject,
    Failed(String),
}

impl fmt::Display for Refused {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Missing(reason) | Self::Failed(reason) => reason,
            Self::NoProject => config::MISSING_CONFIGURATION,
        })
    }
}

impl From<String> for Refused {
    fn from(reason: String) -> Self {
        Self::Failed(reason)
    }
}

impl Work for OpenFolder {
    const NAME: &'static str = "open a folder";
    type Request = GoOn;
    type Event = Creates;
    type Answer = Looked;

    fn run(self, place: &Place, link: &Link<GoOn, Creates>) -> Looked {
        let files = place.files();
        let folder = match absolute(&self.folder) {
            Ok(folder) => folder,
            Err(reason) => {
                return Looked {
                    folder: None,
                    found: Err(reason.into()),
                };
            }
        };
        match existing(files, &folder) {
            Ok(folder) => Looked {
                found: self.look(&folder, place, link),
                folder: Some(folder.into()),
            },
            Err(refused) => Looked {
                folder: Some(future_path(files, &folder).into()),
                found: Err(refused),
            },
        }
    }

    fn lost(lost: Lost) -> Looked {
        Looked {
            folder: None,
            found: Err(Refused::Failed(lost.into())),
        }
    }
}

/// The absolute path for what a user typed.
fn absolute(folder: &Path) -> Result<PathBuf, String> {
    let expanded = match folder.strip_prefix("~") {
        Ok(rest) => {
            let home = std::env::var_os("HOME").ok_or("HOME is not set, so `~` is unknown")?;
            Path::new(&home).join(rest)
        }
        Err(_) => folder.to_owned(),
    };
    std::path::absolute(expanded)
        .map_err(|error| format!("cannot resolve {}: {error}", folder.display()))
}

/// The path of a folder without links.
fn existing(files: &Files, folder: &Path) -> Result<PathBuf, Refused> {
    let shown = folder.display();
    if !files.is_dir(folder) {
        return Err(Refused::Missing(format!("{shown} is not a directory")));
    }
    let found = files.canonicalize(folder);
    let found = found.map_err(|error| format!("cannot open {shown}: {error}"))?;
    if found.to_str().is_none() {
        return Err(format!("cannot open {shown}: its path is not valid UTF-8").into());
    }
    Ok(found)
}

/// The path that a missing folder has once it is there.
fn future_path(files: &Files, folder: &Path) -> PathBuf {
    (folder.ancestors().skip(1))
        .find_map(|above| {
            let missing = folder.strip_prefix(above).expect("an ancestor");
            Some(files.canonicalize(above).ok()?.join(missing))
        })
        .unwrap_or_else(|| folder.to_owned())
}

/// Who opens a folder.
struct Chosen<'a> {
    /// The provider, if the project needs one.
    provider: Option<&'a Arc<dyn ProjectProvider>>,
    /// Whether the folder gets a configuration.
    creates: bool,
}

impl OpenFolder {
    fn look(
        self,
        folder: &Path,
        place: &Place,
        link: &Link<GoOn, Creates>,
    ) -> Result<Found, Refused> {
        // Going to an open project must not depend on its build tool.
        if self.open.contains(folder) {
            return Ok(Found::Open);
        }
        let (files, stop) = (place.files(), link.over());
        let mut text = ProjectConfig::read_text(files, folder)?;
        let configured = (text.as_deref().map(ProjectConfig::parse))
            .transpose()
            .map_err(|reason| format!("{CONFIG_PATH}: {reason}"))?;
        let Chosen { provider, creates } = self.choose(place, folder, configured.as_ref())?;
        let (mut project, paths) = match provider {
            Some(provider) => {
                let found = discover(place, provider.as_ref(), folder, stop);
                found.map_err(|reason| {
                    if stop.is_cancelled() {
                        return reason;
                    }
                    with_tools(place, stop, |tools| {
                        provider.describe_discovery_failure(folder, reason, tools)
                    })
                })?
            }
            None => (files_only(folder), ProjectPaths::default()),
        };
        let config = configured.unwrap_or_else(|| ProjectConfig::of(&project));
        if creates {
            if !link.tell(Creates) || link.requests().recv().is_err() {
                return Err("opening it was cancelled".to_owned().into());
            }
            text = Some(config.create(files, folder)?);
        }
        project.name = config.name;
        let provider = provider.map(Arc::as_ref);
        let mut watch = WatchProject::new(files, &project, &paths, provider);
        let shown = Shown {
            selected: (self.selected.as_deref())
                .map(|selected| navigation::restored_id(&project, selected).into_owned()),
            ..Shown::default()
        };
        let roots = roots_of(&project, provider, config.roots);
        let tree = Tree::read(files, folder, roots, &shown);
        let mut facts = Value::Null;
        if let Some(provider) = provider {
            facts = with_tools(place, stop, |tools| {
                provider.configuration_facts(&project, tools)
            })?;
            watch.include_configuration(files, provider, &facts);
        }
        Ok(Found::New(Box::new(NewProject {
            project,
            paths,
            facts,
            configuration: text,
            watch,
            tree,
        })))
    }

    fn choose<'a>(
        &self,
        place: &'a Place,
        folder: &Path,
        config: Option<&ProjectConfig>,
    ) -> Result<Chosen<'a>, Refused> {
        let installed = self.providers.iter();
        let mut matching: Vec<_> = installed
            .filter_map(|id| works::provider(place, id).ok())
            .filter(|provider| match config {
                Some(config) => config.provider == provider.id(),
                None => provider.detect(place.files(), folder),
            })
            .collect();
        let mut creates = config.is_none();
        if creates && self.mode != OpenMode::Created {
            if matching.iter().any(|it| it.opens_without_configuration()) {
                matching.retain(|it| it.opens_without_configuration());
                creates = false;
            } else if self.mode != OpenMode::Folder {
                return Err(Refused::NoProject);
            }
        }
        if config.map_or(matching.is_empty(), |config| config.provider == FILES_ONLY) {
            return Ok(Chosen {
                provider: None,
                creates,
            });
        }
        match (&*matching, config) {
            ([provider], _) => Ok(Chosen {
                provider: Some(provider),
                creates,
            }),
            (_, Some(config)) => Err(format!(
                "{CONFIG_PATH} names the project provider `{}`, which is not installed",
                config.provider
            )
            .into()),
            (several, None) => {
                let ids: Vec<_> = several.iter().map(|provider| provider.id()).collect();
                Err(format!(
                    "more than one project provider matches this folder ({}); name one of them in {CONFIG_PATH}",
                    ids.join(", ")
                )
                .into())
            }
        }
    }
}

/// A project without a build tool.
fn files_only(folder: &Path) -> Project {
    let name = folder.file_name().unwrap_or_default();
    Project {
        workspace: None,
        provider: FILES_ONLY.into(),
        name: name.to_string_lossy().into(),
        root: folder.to_owned(),
        units: Vec::new(),
    }
}

/// The files and folders that Projects shows for a project: those that are
/// `configured`, or else the usual ones.
pub(crate) fn roots_of(
    project: &Project,
    provider: Option<&dyn ProjectProvider>,
    configured: Vec<LogicalRoot>,
) -> Vec<LogicalRoot> {
    if !configured.is_empty() {
        return configured;
    }
    match provider {
        Some(provider) => provider.logical_roots(project),
        None => config::conventional_roots(project),
    }
}

/// Lets a provider ask its tools. Each question has the same limits, and none goes on
/// after `stop`.
pub(crate) fn with_tools<T>(
    place: &Place,
    stop: &Cancellation,
    act: impl FnOnce(&mut Tools<'_>) -> T,
) -> T {
    let mut query = |spec: &ProcessSpec| {
        task::capture_with_cancel(place, spec, MAX_DISCOVERY_BYTES, DISCOVERY_TIMEOUT, stop)
    };
    act(&mut Tools::new(place.files(), &mut query))
}

/// Has a provider describe the project in `root`.
pub(crate) fn discover(
    place: &Place,
    provider: &dyn ProjectProvider,
    root: &Path,
    stop: &Cancellation,
) -> Result<(Project, ProjectPaths), String> {
    let files = place.files();
    let mut project = with_tools(place, stop, |tools| {
        let spec = provider.prepare_discovery(root, tools)?;
        let captured = tools.query(&spec)?;
        let mut project = provider.parse_discovery(files, root, &captured)?;
        project.validate(provider.id())?;
        if project.root != root {
            return Err(format!(
                "select the build workspace root: {}",
                project.root.display()
            ));
        }
        provider.enrich_discovery(&mut project, spec, tools);
        Ok(project)
    })?;
    let mut paths = ProjectPaths::default();
    let workspace_manifest = provider.workspace_manifest(root);
    for target in project.units.iter_mut().flat_map(|unit| &mut unit.targets) {
        if let Some(source) = &mut target.source {
            let backing = document_file::identity(files, source);
            if workspace_manifest.is_some() || backing != *source {
                (paths.targets.entry(backing.as_path().into()))
                    .or_default()
                    .insert(source.clone());
            }
            // Under another path nobody could open it.
            if backing.to_str().is_some() {
                *source = backing;
            }
        }
    }
    let manifests = project.units.iter().map(|unit| unit.manifest.clone());
    for path in (workspace_manifest.into_iter().chain(manifests))
        .filter(|path| provider.affects_discovery(path))
    {
        let backing = document_file::identity(files, &path);
        (paths.manifests.entry(backing.into()))
            .or_default()
            .insert(path);
    }
    if project.provider == "cargo" {
        paths.cargo_boundaries = cargo_package_boundaries(files, &project, &paths, stop);
    }
    Ok((project, paths))
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::symlink};

    use retrowork_platform::here;

    use super::*;

    #[test]
    fn typed_paths_become_absolute() {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            assert_eq!(absolute(Path::new("~")).unwrap(), home);
            assert_eq!(absolute(Path::new("~/a/b")).unwrap(), home.join("a/b"));
        }
        let working = std::env::current_dir().unwrap();
        for relative in ["~nobody-in-particular", "a/b"] {
            assert_eq!(
                absolute(Path::new(relative)).unwrap(),
                working.join(relative)
            );
        }
        assert_eq!(absolute(Path::new("/a")).unwrap(), Path::new("/a"));
    }

    #[test]
    fn a_folder_is_known_by_its_real_path_also_before_it_exists() {
        let here = here();
        let files = here.files();
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        fs::create_dir(root.join("real")).unwrap();
        symlink(root.join("real"), root.join("link")).unwrap();
        assert_eq!(
            existing(files, &root.join("link")).unwrap(),
            root.join("real")
        );
        let missing = root.join("link/later/app");
        let refused = existing(files, &missing).unwrap_err();
        assert!(matches!(&refused, Refused::Missing(_)));
        assert!(
            refused
                .to_string()
                .ends_with("later/app is not a directory")
        );
        assert_eq!(future_path(files, &missing), root.join("real/later/app"));
        fs::write(root.join("file"), "").unwrap();
        assert!(existing(files, &root.join("file")).is_err());
    }
}
