//! Portable project metadata and its non-overwriting publication.

use std::{
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

use retrowork_host::files::Files;
use retrowork_platform::document_file;
use serde::{Deserialize, Serialize};

/// Project metadata relative to the project directory.
pub const CONFIG_PATH: &str = ".retrowork/project.toml";
pub(crate) const MISSING_CONFIGURATION: &str =
    "this folder has no RetroWork configuration; use File > Open Folder";
/// The configuration of a project that is open was removed.
pub(crate) const LOST_CONFIGURATION: &str = "the project's RetroWork configuration is gone; restore it, or close the project and use File > Open Folder";
const MAX_BYTES: u64 = 64 * 1024;
const TOO_LARGE: &str = "project configuration is too large";

/// Tells the user which open project has a configuration that cannot be used, why, and
/// what helps.
pub(crate) fn unusable(root: &Path, reason: &str) -> String {
    format!(
        "Cannot use the configuration of {}:\n{reason}\nFix or restore the file. It counts as soon as it is right.",
        root.display()
    )
}

/// A logical category shared by project providers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Group {
    /// Production source code.
    Sources,
    /// Test code.
    Tests,
    /// Non-code files used at build or run time.
    Resources,
    /// Dependency sources and prebuilt libraries.
    Libraries,
    /// Documentation files.
    Documentation,
    /// Build and project files such as manifests.
    ProjectFiles,
    /// Files a tool writes; editing them may be undone by the next generation.
    Generated,
    /// Files that fit no other category.
    Other,
}
impl Group {
    /// The category's name in the project tree.
    pub fn title(self) -> &'static str {
        match self {
            Self::Sources => "Sources",
            Self::Tests => "Tests",
            Self::Resources => "Resources",
            Self::Libraries => "Libraries",
            Self::Documentation => "Documentation",
            Self::ProjectFiles => "Project Files",
            Self::Generated => "Generated Sources",
            Self::Other => "Other",
        }
    }
}

/// A relative file or directory assigned to a logical category.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogicalRoot {
    /// Category the path belongs to.
    pub group: Group,
    /// Path relative to the project root.
    pub path: PathBuf,
}

/// Shared metadata; build manifests remain authoritative for build behavior.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    /// Format version of the shared project file.
    pub version: u32,
    /// Display name of the project.
    pub name: String,
    /// Id of the provider that discovers and builds the project.
    pub provider: String,
    #[serde(default)]
    /// Logical roots that override or extend what the provider finds.
    pub roots: Vec<LogicalRoot>,
    /// Named build configurations, as `[[build]]` tables; read by the
    /// configurations module.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub build: Vec<toml::Table>,
    /// Named run configurations, as `[[run]]` tables.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run: Vec<toml::Table>,
}
impl ProjectConfig {
    /// Constructs metadata for a newly discovered project.
    pub fn new(name: String, provider: String, roots: Vec<LogicalRoot>) -> Self {
        Self {
            version: 1,
            name,
            provider,
            roots,
            build: Vec::new(),
            run: Vec::new(),
        }
    }

    /// The metadata of a project that has none yet.
    pub(crate) fn of(project: &crate::Project) -> Self {
        Self::new(project.name.clone(), project.provider.clone(), Vec::new())
    }

    /// Rejects unsupported versions, invalid names and escaping or duplicate paths.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err(format!(
                "unsupported project configuration version {}",
                self.version
            ));
        }
        if self.name.trim().is_empty()
            || self.name.len() > 256
            || self.name.chars().any(char::is_control)
        {
            return Err("project name must contain 1–256 printable characters".into());
        }
        retrowork_platform::ModuleId::new(&self.provider).map_err(|e| e.to_string())?;
        if self.roots.len() > 128 {
            return Err("too many logical roots".into());
        }
        let mut paths = std::collections::BTreeSet::new();
        for root in &self.roots {
            if root.path.as_os_str().is_empty()
                || root
                    .path
                    .components()
                    .any(|part| !matches!(part, Component::Normal(_)))
            {
                return Err("logical roots must be relative paths without parent traversal".into());
            }
            if !paths.insert(&root.path) {
                return Err("duplicate logical root path".into());
            }
        }
        Ok(())
    }

    /// Reads and checks bounded metadata. Missing metadata directs the user
    /// to Open Folder.
    pub fn load(files: &Files, directory: &Path) -> Result<Self, String> {
        let text = Self::read_text(files, directory)?;
        Self::parse(&text.ok_or(MISSING_CONFIGURATION)?)
    }

    /// Reads and checks metadata from the text of a configuration file.
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() as u64 > MAX_BYTES {
            return Err(TOO_LARGE.into());
        }
        let config: Self =
            toml::from_str(text).map_err(|e| format!("invalid project configuration: {e}"))?;
        config.validate()?;
        Ok(config)
    }

    /// The text of the configuration file in `directory`, or `None` if there is no
    /// file. Errors name the file inside its project; callers name the project.
    pub(crate) fn read_text(files: &Files, directory: &Path) -> Result<Option<String>, String> {
        let path = directory.join(CONFIG_PATH);
        match files.read_to_string_up_to(&path, MAX_BYTES) {
            Ok(text) => Ok(Some(text)),
            // A link to a missing file is configuration that cannot be read.
            Err(error)
                if error.kind() == ErrorKind::NotFound
                    && files.symlink_metadata(&path).is_err() =>
            {
                Ok(None)
            }
            Err(error) if error.kind() == ErrorKind::FileTooLarge => Err(TOO_LARGE.into()),
            Err(error) => Err(format!("cannot read {CONFIG_PATH}: {error}")),
        }
    }

    /// Makes the configuration file of a project, unless there is one, and returns
    /// its text. Leaves nothing behind when that fails.
    pub fn create(&self, files: &Files, directory: &Path) -> Result<String, String> {
        self.validate()?;
        let text = self.to_text()?;
        let path = directory.join(CONFIG_PATH);
        let failed = |reason: String| format!("cannot create {}: {reason}", path.display());
        let parent = directory.join(".retrowork");
        let is_new = match files.create_dir(&parent) {
            Ok(()) => true,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => false,
            Err(error) => return Err(failed(error.to_string())),
        };
        let is_link = || {
            files
                .symlink_metadata(&parent)
                .map(|found| found.is_symlink())
        };
        let written = match is_link() {
            Ok(true) => Err("project metadata directory must not be a symbolic link".into()),
            Ok(false) => document_file::create(files, &path, &text)
                .map_err(|error| failed(error.to_string())),
            Err(error) => Err(failed(error.to_string())),
        };
        if written.is_err() && is_new {
            let _ = files.remove_dir(&parent);
        }
        written.map(|()| text)
    }

    /// The text of a new configuration file.
    pub(crate) fn to_text(&self) -> Result<String, String> {
        toml::to_string_pretty(self).map_err(|error| error.to_string())
    }
}

/// Suggests conventional source, test, resource and documentation roots without filesystem I/O.
pub fn conventional_roots(project: &crate::Project) -> Vec<LogicalRoot> {
    let mut roots = Vec::new();

    if project.units.is_empty() {
        for (group, path) in [
            (Group::Sources, "src"),
            (Group::Tests, "tests"),
            (Group::Resources, "resources"),
            (Group::Libraries, "lib"),
            (Group::Documentation, "docs"),
        ] {
            roots.push(LogicalRoot {
                group,
                path: path.into(),
            });
        }
    }
    for unit in &project.units {
        if let Some(parent) = unit
            .manifest
            .parent()
            .and_then(|path| path.strip_prefix(&project.root).ok())
        {
            for (group, suffix) in [
                (Group::Sources, "src"),
                (Group::Tests, "tests"),
                (Group::Resources, "resources"),
                (Group::Documentation, "docs"),
            ] {
                roots.push(LogicalRoot {
                    group,
                    path: parent.join(suffix),
                });
            }
        }
        if let Ok(path) = unit.manifest.strip_prefix(&project.root) {
            roots.push(LogicalRoot {
                group: Group::ProjectFiles,
                path: path.into(),
            });
        }
    }
    for path in ["README.md", "LICENSE", "doc"] {
        roots.push(LogicalRoot {
            group: Group::Documentation,
            path: path.into(),
        });
    }
    roots.push(LogicalRoot {
        group: Group::ProjectFiles,
        path: CONFIG_PATH.into(),
    });
    roots
}

#[cfg(test)]
mod tests {
    use std::fs;

    use retrowork_platform::here;

    use super::*;

    fn load(directory: &Path) -> Result<ProjectConfig, String> {
        ProjectConfig::load(here().files(), directory)
    }

    #[test]
    fn import_round_trips_and_never_replaces_existing_metadata() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).unwrap_err().contains("Open Folder"));
        let config = ProjectConfig::new(
            "Example".into(),
            "cargo".into(),
            vec![LogicalRoot {
                group: Group::Sources,
                path: "src".into(),
            }],
        );
        config.create(here().files(), dir.path()).unwrap();
        assert_eq!(load(dir.path()).unwrap(), config);
        assert!(
            ProjectConfig::new("Other".into(), "ninja".into(), vec![])
                .create(here().files(), dir.path())
                .is_err()
        );
        assert_eq!(load(dir.path()).unwrap(), config);
    }
    #[test]
    fn invalid_metadata_is_rejected_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ProjectConfig::new("Example".into(), "cargo".into(), vec![]);
        for path in ["", "/tmp", "../src", "src/../tests"] {
            config.roots = vec![LogicalRoot {
                group: Group::Sources,
                path: path.into(),
            }];
            assert!(config.create(here().files(), dir.path()).is_err());
        }
        config.roots.clear();
        config.version = 99;
        assert!(config.validate().is_err());
        config.version = 1;
        config.name.clear();
        assert!(config.validate().is_err());
        config.name = "ok".into();
        config.provider = "bad provider".into();
        assert!(config.validate().is_err());
        assert!(!dir.path().join(CONFIG_PATH).exists());
    }
    #[test]
    fn corrupt_oversized_and_unknown_fields_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(".retrowork")).unwrap();
        for content in [
            "broken".to_owned(),
            "x".repeat(MAX_BYTES as usize + 1),
            "version = 1\nname = 'a'\nprovider = 'cargo'\nunknown = true".into(),
        ] {
            fs::write(dir.path().join(CONFIG_PATH), content).unwrap();
            assert!(load(dir.path()).is_err());
        }
    }
}
