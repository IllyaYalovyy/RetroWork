//! Portable project metadata and its non-overwriting publication.

use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

/// Project metadata relative to the project directory.
pub const CONFIG_PATH: &str = ".retrowork/project.toml";
pub(crate) const MISSING_CONFIGURATION: &str =
    "this folder has no RetroWork configuration; use File > Open Folder";
/// The configuration of a project that is open was removed.
pub(crate) const LOST_CONFIGURATION: &str = "the project's RetroWork configuration is gone; restore it, or close the project and use File > Open Folder";
const MAX_BYTES: u64 = 64 * 1024;

/// Tells the user which open project has a configuration that cannot be used,
/// why, and how to recover.
pub(crate) fn unusable(root: &Path, reason: &str) -> String {
    format!(
        "Cannot use the configuration of {}:\n{reason}\nFix or restore it, then use File > Open Folder again.",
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
    pub fn load(directory: &Path) -> Result<Self, String> {
        Self::parse(&Self::read_text(directory)?)
    }

    /// Reads and checks metadata from the text of a configuration file.
    pub fn parse(text: &str) -> Result<Self, String> {
        Self::check_text_size(text)?;
        let config: Self =
            toml::from_str(text).map_err(|e| format!("invalid project configuration: {e}"))?;
        config.validate()?;
        Ok(config)
    }

    /// The text of the configuration file in `directory`, at most 64 KiB.
    pub fn read_text(directory: &Path) -> Result<String, String> {
        Self::read_optional_text(directory)?.ok_or_else(|| MISSING_CONFIGURATION.to_owned())
    }

    /// Reads bounded metadata text, allowing the file to be absent. Errors
    /// name the file inside its project; callers name the project.
    pub(crate) fn read_optional_text(directory: &Path) -> Result<Option<String>, String> {
        let path = directory.join(CONFIG_PATH);
        let file = match fs::File::open(&path) {
            Ok(file) => file,
            // A link to a missing file is configuration that cannot be read.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !path.is_symlink() => {
                return Ok(None);
            }
            Err(error) => return Err(format!("cannot read {CONFIG_PATH}: {error}")),
        };
        let mut text = String::new();
        file.take(MAX_BYTES + 1)
            .read_to_string(&mut text)
            .map_err(|error| format!("cannot read {CONFIG_PATH}: {error}"))?;
        Self::check_text_size(&text)?;
        Ok(Some(text))
    }

    fn check_text_size(text: &str) -> Result<(), String> {
        if text.len() as u64 > MAX_BYTES {
            Err("project configuration is too large".into())
        } else {
            Ok(())
        }
    }

    /// Atomically publishes new metadata without replacing existing configuration.
    pub fn create(&self, directory: &Path) -> Result<(), String> {
        self.validate()?;
        Self::publish(directory, &self.to_text()?)
    }

    /// The text of a new configuration file.
    pub(crate) fn to_text(&self) -> Result<String, String> {
        toml::to_string_pretty(self).map_err(|error| error.to_string())
    }

    /// Atomically creates the configuration file with checked `text`. Refuses
    /// to replace one, and leaves nothing behind on failure.
    pub(crate) fn publish(directory: &Path, text: &str) -> Result<(), String> {
        let path = directory.join(CONFIG_PATH);
        let failed = |error: std::io::Error| format!("cannot create {}: {error}", path.display());
        let parent = directory.join(".retrowork");
        let created = match fs::create_dir(&parent) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(error) => return Err(failed(error)),
        };
        let result = (|| {
            if fs::symlink_metadata(&parent)
                .map_err(failed)?
                .file_type()
                .is_symlink()
            {
                return Err("project metadata directory must not be a symbolic link".into());
            }
            let mut file = tempfile::NamedTempFile::new_in(&parent).map_err(failed)?;
            file.write_all(text.as_bytes()).map_err(failed)?;
            file.as_file().sync_all().map_err(failed)?;
            file.persist_noclobber(&path)
                .map_err(|error| failed(error.error))?;
            Ok(())
        })();
        if result.is_err() && created {
            let _ = fs::remove_dir(parent);
        }
        result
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
    use super::*;
    #[test]
    fn import_round_trips_and_never_replaces_existing_metadata() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            ProjectConfig::load(dir.path())
                .unwrap_err()
                .contains("Open Folder")
        );
        let config = ProjectConfig::new(
            "Example".into(),
            "cargo".into(),
            vec![LogicalRoot {
                group: Group::Sources,
                path: "src".into(),
            }],
        );
        config.create(dir.path()).unwrap();
        assert_eq!(ProjectConfig::load(dir.path()).unwrap(), config);
        assert!(
            ProjectConfig::new("Other".into(), "ninja".into(), vec![])
                .create(dir.path())
                .is_err()
        );
        assert_eq!(ProjectConfig::load(dir.path()).unwrap(), config);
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
            assert!(config.create(dir.path()).is_err());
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
            assert!(ProjectConfig::load(dir.path()).is_err());
        }
    }
}
