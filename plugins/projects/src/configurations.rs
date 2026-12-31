//! Named build, run and test configurations: what they hold, and the choices and
//! values of one computer, which are kept outside the project. These are the active
//! configurations, secret environment values and absolute paths.

use std::{
    collections::BTreeMap,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use retrowork_host::{
    files::{Files, TemporaryFile},
    place::Place,
    work::{Link, Lost, Question, Told, Work},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::Digest as _;

const MAX_LOCAL_BYTES: u64 = 256 * 1024;

/// A named way to build a project, such as Debug or Release.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BuildConfiguration {
    /// Name that identifies the configuration, unique among the project's build configurations.
    pub name: String,
    /// Variables set for every tool and program run with this configuration.
    pub environment: BTreeMap<String, String>,
    /// Provider-owned settings by key, such as Cargo's `profile`, as the
    /// shared file holds them.
    #[serde(with = "retrowork_host::json")]
    pub settings: Map<String, Value>,
}

/// A named way to launch one target of a project.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct RunConfiguration {
    /// Name that identifies the configuration, unique among the project's run configurations.
    pub name: String,
    /// The unit, by id, whose target is launched.
    pub unit: String,
    /// The target, by id: a binary, an example or a test.
    pub target: String,
    /// Program arguments, or test harness arguments for a test.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<String>,
    /// Relative to the project root; the root when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    /// Variables set for the launched program, overriding the build configuration's.
    pub environment: BTreeMap<String, String>,
    /// The build configuration it always uses; the active one when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    /// Whether the program runs in a terminal of the window, where it can read
    /// what the user types. A test never does.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal: bool,
}

/// A named set of tests: the whole project, some of its units, one target, one module of
/// a target, or single tests by name.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct TestConfiguration {
    /// Name that identifies the configuration, unique among the project's test configurations.
    pub name: String,
    /// The units, by id, whose tests run. Those of the whole project without any.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub units: Vec<String>,
    /// The target, by id, of the only unit whose tests run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The module of the target whose tests run, as the provider names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    /// The only tests that run, by the names that a test run reports.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tests: Vec<String>,
    /// Features that the tests need besides those of the build configuration.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
    /// Arguments of the test harness.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<String>,
    /// Relative to the project root. The provider chooses one when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<PathBuf>,
    /// Variables set for the tests, overriding the build configuration's.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub environment: BTreeMap<String, String>,
    /// The build configuration it always uses; the active one when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
}

/// What run and test configurations have in common.
#[derive(Clone, Copy)]
pub(crate) struct Launched<'a> {
    pub(crate) kind: Kind,
    pub(crate) name: &'a str,
    pub(crate) arguments: &'a [String],
    pub(crate) working_directory: Option<&'a Path>,
    pub(crate) environment: &'a BTreeMap<String, String>,
    pub(crate) build: Option<&'a str>,
}

/// The values that run and test configurations have in common, for a change of them.
pub(crate) struct LaunchedMut<'a> {
    pub(crate) arguments: &'a mut Vec<String>,
    pub(crate) working_directory: &'a mut Option<PathBuf>,
    pub(crate) environment: &'a mut BTreeMap<String, String>,
    pub(crate) build: &'a mut Option<String>,
}

impl RunConfiguration {
    pub(crate) fn launched(&self) -> Launched<'_> {
        Launched {
            kind: Kind::Run,
            name: &self.name,
            arguments: &self.arguments,
            working_directory: self.working_directory.as_deref(),
            environment: &self.environment,
            build: self.build.as_deref(),
        }
    }

    pub(crate) fn launched_mut(&mut self) -> LaunchedMut<'_> {
        LaunchedMut {
            arguments: &mut self.arguments,
            working_directory: &mut self.working_directory,
            environment: &mut self.environment,
            build: &mut self.build,
        }
    }
}

impl TestConfiguration {
    pub(crate) fn launched(&self) -> Launched<'_> {
        Launched {
            kind: Kind::Test,
            name: &self.name,
            arguments: &self.arguments,
            working_directory: self.working_directory.as_deref(),
            environment: &self.environment,
            build: self.build.as_deref(),
        }
    }

    pub(crate) fn launched_mut(&mut self) -> LaunchedMut<'_> {
        LaunchedMut {
            arguments: &mut self.arguments,
            working_directory: &mut self.working_directory,
            environment: &mut self.environment,
            build: &mut self.build,
        }
    }
}

/// The control that the configuration dialog has for a provider-owned build
/// setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingKind {
    /// Free text; empty text removes the setting.
    Text,
    /// A list of words, typed as a shell would split them.
    Words,
    /// On or off.
    Flag,
    /// Exactly one of these values.
    OneOf(Vec<String>),
    /// Any number of these values.
    AnyOf(Vec<String>),
}

/// A provider-owned build setting as the configuration dialog shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingField {
    /// The key in the shared file, such as `profile`.
    pub key: String,
    /// Human-readable name shown next to the control.
    pub label: String,
    /// How the value is edited and which values it accepts.
    pub kind: SettingKind,
    /// Shown while the setting has no value: what counts then, or an example.
    pub hint: String,
}

/// Stands for `path` in the name of a file or a folder of local state.
pub fn digest(path: &Path) -> String {
    let digest = sha2::Sha256::digest(path.as_os_str().as_encoded_bytes());
    (digest.iter().take(8))
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// What is stored only on this machine for one project: the active choices
/// and values that must not be shared, such as secret environment values
/// and absolute paths. All maps are keyed by configuration name.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Local {
    /// The project these values belong to.
    pub(crate) root: PathBuf,
    pub(crate) active_build: Option<String>,
    pub(crate) active_run: Option<String>,
    pub(crate) active_test: Option<String>,
    /// Whether the user lets RetroWork run the code of the project to analyse it.
    /// `None` until they have answered.
    pub(crate) runs_code: Option<bool>,
    /// The tabs that the project had when it was closed, as JSON text. `None` while it
    /// is open, as the window saves them then.
    pub(crate) tabs: Option<String>,
    pub(crate) build_environment: BTreeMap<String, BTreeMap<String, String>>,
    pub(crate) run_environment: BTreeMap<String, BTreeMap<String, String>>,
    pub(crate) test_environment: BTreeMap<String, BTreeMap<String, String>>,
    /// Absolute working directories that replace the shared ones.
    pub(crate) run_directory: BTreeMap<String, PathBuf>,
    pub(crate) test_directory: BTreeMap<String, PathBuf>,
    /// Extension settings that must never be loaded from a shared project file.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) extensions: BTreeMap<String, String>,
}

impl Local {
    /// The file under `folder` that holds the local state of the project
    /// at `root`, named by a digest of the root.
    pub(crate) fn path(folder: &Path, root: &Path) -> PathBuf {
        folder.join(format!("{}.toml", digest(root)))
    }

    /// Reads the local state of the project at `root`. Without a file it is empty.
    fn load(files: &Files, path: &Path, root: &Path) -> Result<Self, String> {
        let text = match files.read_to_string_up_to(path, MAX_LOCAL_BYTES) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(Self {
                    root: root.to_owned(),
                    ..Self::default()
                });
            }
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        };
        let local: Self = toml::from_str(&text)
            .map_err(|error| format!("{} is invalid: {error}", path.display()))?;
        if local.root != root {
            return Err(format!("{} belongs to another project", path.display()));
        }
        Ok(local)
    }

    /// Writes the state in one step. Only this user can read the file.
    fn save(&self, files: &Files, path: &Path) -> Result<(), String> {
        let text = toml::to_string_pretty(self).map_err(|error| error.to_string())?;
        let write = || {
            let folder = path.parent().ok_or(ErrorKind::InvalidInput)?;
            files.create_dir_all(folder)?;
            let mut file = TemporaryFile::new(files, folder, ".local-")?;
            file.file_mut().write_all(text.as_bytes())?;
            file.file().sync()?;
            file.replace(path).map(drop)
        };
        write().map_err(|error: std::io::Error| format!("cannot write {}: {error}", path.display()))
    }

    /// Takes back a change that has made `changed` of `former`. A value that is not as
    /// the change has left it stays.
    pub(crate) fn take_back(&mut self, former: Self, changed: &Self) {
        fn back<T: PartialEq>(now: &mut T, former: T, changed: &T) {
            if now == changed {
                *now = former;
            }
        }
        back(
            &mut self.active_build,
            former.active_build,
            &changed.active_build,
        );
        back(&mut self.active_run, former.active_run, &changed.active_run);
        back(
            &mut self.active_test,
            former.active_test,
            &changed.active_test,
        );
        back(&mut self.runs_code, former.runs_code, &changed.runs_code);
        back(
            &mut self.build_environment,
            former.build_environment,
            &changed.build_environment,
        );
        back(
            &mut self.run_environment,
            former.run_environment,
            &changed.run_environment,
        );
        back(
            &mut self.test_environment,
            former.test_environment,
            &changed.test_environment,
        );
        back(
            &mut self.run_directory,
            former.run_directory,
            &changed.run_directory,
        );
        back(
            &mut self.test_directory,
            former.test_directory,
            &changed.test_directory,
        );
        back(&mut self.extensions, former.extensions, &changed.extensions);
    }

    /// The name of the chosen configuration of this kind.
    pub(crate) fn active(&self, kind: Kind) -> Option<&str> {
        match kind {
            Kind::Build => self.active_build.as_deref(),
            Kind::Run => self.active_run.as_deref(),
            Kind::Test => self.active_test.as_deref(),
        }
    }

    pub(crate) fn active_mut(&mut self, kind: Kind) -> &mut Option<String> {
        match kind {
            Kind::Build => &mut self.active_build,
            Kind::Run => &mut self.active_run,
            Kind::Test => &mut self.active_test,
        }
    }

    /// The variables of each configuration of this kind that has some.
    pub(crate) fn environments(&self, kind: Kind) -> &BTreeMap<String, BTreeMap<String, String>> {
        match kind {
            Kind::Build => &self.build_environment,
            Kind::Run => &self.run_environment,
            Kind::Test => &self.test_environment,
        }
    }

    pub(crate) fn environments_mut(
        &mut self,
        kind: Kind,
    ) -> &mut BTreeMap<String, BTreeMap<String, String>> {
        match kind {
            Kind::Build => &mut self.build_environment,
            Kind::Run => &mut self.run_environment,
            Kind::Test => &mut self.test_environment,
        }
    }

    /// The working directory of the configuration `name`. Those of builds have none.
    pub(crate) fn directory(&self, kind: Kind, name: &str) -> Option<&PathBuf> {
        match kind {
            Kind::Build => None,
            Kind::Run => self.run_directory.get(name),
            Kind::Test => self.test_directory.get(name),
        }
    }

    /// Gives the configuration `name` another working directory, or none.
    pub(crate) fn set_directory(&mut self, kind: Kind, name: &str, directory: Option<PathBuf>) {
        let directories = match kind {
            Kind::Build => return,
            Kind::Run => &mut self.run_directory,
            Kind::Test => &mut self.test_directory,
        };
        match directory {
            Some(directory) => directories.insert(name.to_owned(), directory),
            None => directories.remove(name),
        };
    }

    /// Gives the configuration `to` the values of `from`.
    pub(crate) fn copy(&mut self, kind: Kind, from: &str, to: &str) {
        let environments = self.environments_mut(kind);
        if let Some(environment) = environments.get(from).cloned() {
            environments.insert(to.to_owned(), environment);
        }
        let directory = self.directory(kind, from).cloned();
        self.set_directory(kind, to, directory);
    }

    /// Moves the values of a renamed configuration to its new name.
    pub(crate) fn rename(&mut self, kind: Kind, old: &str, new: &str) {
        self.copy(kind, old, new);
        let is_active = self.active(kind) == Some(old);
        self.forget(kind, old);
        if is_active {
            *self.active_mut(kind) = Some(new.to_owned());
        }
    }

    /// Forgets the values of a deleted configuration.
    pub(crate) fn forget(&mut self, kind: Kind, name: &str) {
        self.environments_mut(kind).remove(name);
        self.set_directory(kind, name, None);
        if self.active(kind) == Some(name) {
            *self.active_mut(kind) = None;
        }
    }
}

/// Reads what this computer keeps for the project at `root`.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReadLocal {
    /// The file that [`Local::path`] names.
    pub(crate) path: PathBuf,
    pub(crate) root: PathBuf,
}

impl Question for ReadLocal {
    const NAME: &'static str = "read the local state of a project";
    type Answer = Result<Local, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        Local::load(place.files(), &self.path, &self.root)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Saves what this computer keeps for projects, in the order in which it changes. Goes
/// on until the window ends it, and saves first what it was given until then.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct KeepLocal;

/// Asks [`KeepLocal`] to save a state in the file that [`Local::path`] names.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SaveLocal {
    pub(crate) path: PathBuf,
    pub(crate) local: Local,
}

impl Work for KeepLocal {
    const NAME: &'static str = "keep the local state of projects";
    type Request = SaveLocal;
    /// Why a state was not saved.
    type Event = String;
    /// Why nothing is saved any more.
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<SaveLocal, String>) -> Self::Answer {
        for SaveLocal { path, local } in link.requests() {
            if let Err(reason) = local.save(place.files(), &path) {
                link.tell(reason);
            }
        }
        Ok(())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }

    fn unheard(told: Told<&String, &Self::Answer>) -> Option<String> {
        match told {
            Told::Event(reason) | Told::Ended(Err(reason)) => Some(format!(
                "The last choices for this computer are lost: {reason}"
            )),
            Told::Ended(Ok(())) => None,
        }
    }
}

/// Which kind of configuration a name belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Build,
    Run,
    Test,
}

impl Kind {
    pub(crate) const ALL: [Self; 3] = [Self::Build, Self::Run, Self::Test];

    /// The array of tables that holds configurations of this kind, which is also the word
    /// for them in messages.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Kind::Build => "build",
            Kind::Run => "run",
            Kind::Test => "test",
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt as _};

    use retrowork_platform::here;

    use super::*;

    #[test]
    fn local_state_is_private_and_belongs_to_one_project() {
        let here = here();
        let files = here.files();
        let folder = tempfile::tempdir().unwrap();
        let root = Path::new("/projects/demo");
        let path = Local::path(&folder.path().join("made/later"), root);
        let mut local = Local::load(files, &path, root).unwrap();
        assert_eq!(local.root, root);
        local.active_build = Some("Release".into());
        (local.build_environment)
            .insert("Release".into(), [("KEY".into(), "s3cret".into())].into());
        local.save(files, &path).unwrap();
        assert_eq!(Local::load(files, &path, root).unwrap(), local);
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        let other = Local::load(files, &path, Path::new("/projects/other")).unwrap_err();
        assert!(other.contains("belongs to another project"), "{other}");
        fs::write(&path, "root = ").unwrap();
        let invalid = Local::load(files, &path, root).unwrap_err();
        assert!(invalid.contains("is invalid"), "{invalid}");
        let reason = local.save(files, &path.join("below a file")).unwrap_err();
        assert!(reason.starts_with("cannot write"), "{reason}");
    }

    #[test]
    fn local_state_moves_and_forgets_values_with_their_configuration() {
        let mut local = Local {
            active_build: Some("A".into()),
            active_run: Some("r".into()),
            active_test: Some("t".into()),
            ..Local::default()
        };
        local
            .build_environment
            .insert("A".into(), BTreeMap::from([("K".into(), "v".into())]));
        local
            .run_environment
            .insert("r".into(), BTreeMap::from([("K".into(), "v".into())]));
        local.run_directory.insert("r".into(), "/data".into());
        local.test_directory.insert("t".into(), "/data".into());
        local.rename(Kind::Build, "A", "B");
        local.rename(Kind::Run, "r", "s");
        local.rename(Kind::Test, "t", "u");
        assert_eq!(local.active_build.as_deref(), Some("B"));
        assert_eq!(local.active_run.as_deref(), Some("s"));
        assert_eq!(local.active_test.as_deref(), Some("u"));
        assert!(local.build_environment.contains_key("B"));
        assert!(local.run_directory.contains_key("s"));
        assert!(local.test_directory.contains_key("u"));
        local.forget(Kind::Build, "B");
        local.forget(Kind::Run, "s");
        local.forget(Kind::Test, "u");
        assert_eq!(local, Local::default());
    }
}
