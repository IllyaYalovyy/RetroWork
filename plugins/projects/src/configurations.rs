//! Named build and run configurations: what they hold, and the choices and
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
pub(crate) fn digest(path: &Path) -> String {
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
    /// Whether the user lets RetroWork run the code of the project to analyse it.
    /// `None` until they have answered.
    pub(crate) runs_code: Option<bool>,
    pub(crate) build_environment: BTreeMap<String, BTreeMap<String, String>>,
    pub(crate) run_environment: BTreeMap<String, BTreeMap<String, String>>,
    /// Absolute working directories that replace the shared ones.
    pub(crate) run_directory: BTreeMap<String, PathBuf>,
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
            &mut self.run_directory,
            former.run_directory,
            &changed.run_directory,
        );
        back(&mut self.extensions, former.extensions, &changed.extensions);
    }

    /// Moves the values of a renamed configuration to its new name.
    pub(crate) fn rename(&mut self, kind: Kind, old: &str, new: &str) {
        let rename = |map: &mut BTreeMap<String, _>| {
            if let Some(value) = map.remove(old) {
                map.insert(new.to_owned(), value);
            }
        };
        match kind {
            Kind::Build => {
                rename(&mut self.build_environment);
                if self.active_build.as_deref() == Some(old) {
                    self.active_build = Some(new.to_owned());
                }
            }
            Kind::Run => {
                rename(&mut self.run_environment);
                if let Some(value) = self.run_directory.remove(old) {
                    self.run_directory.insert(new.to_owned(), value);
                }
                if self.active_run.as_deref() == Some(old) {
                    self.active_run = Some(new.to_owned());
                }
            }
        }
    }

    /// Forgets the values of a deleted configuration.
    pub(crate) fn forget(&mut self, kind: Kind, name: &str) {
        match kind {
            Kind::Build => {
                self.build_environment.remove(name);
                if self.active_build.as_deref() == Some(name) {
                    self.active_build = None;
                }
            }
            Kind::Run => {
                self.run_environment.remove(name);
                self.run_directory.remove(name);
                if self.active_run.as_deref() == Some(name) {
                    self.active_run = None;
                }
            }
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
}

impl Kind {
    /// The array of tables that holds configurations of this kind.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Kind::Build => "build",
            Kind::Run => "run",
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
            ..Local::default()
        };
        local
            .build_environment
            .insert("A".into(), BTreeMap::from([("K".into(), "v".into())]));
        local
            .run_environment
            .insert("r".into(), BTreeMap::from([("K".into(), "v".into())]));
        local.run_directory.insert("r".into(), "/data".into());
        local.rename(Kind::Build, "A", "B");
        local.rename(Kind::Run, "r", "s");
        assert_eq!(local.active_build.as_deref(), Some("B"));
        assert_eq!(local.active_run.as_deref(), Some("s"));
        assert!(local.build_environment.contains_key("B"));
        assert!(local.run_directory.contains_key("s"));
        local.forget(Kind::Build, "B");
        local.forget(Kind::Run, "s");
        assert_eq!(local, Local::default());
    }
}
