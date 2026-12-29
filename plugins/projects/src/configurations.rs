//! Named build and run configurations: what they hold, where each value is
//! stored, and how they are read, checked and written.
//!
//! Shared configurations are `[[build]]` and `[[run]]` tables of
//! `.retrowork/project.toml`, which people may also edit by hand. A write
//! changes only the values that differ, through `toml_edit`, so comments and
//! layout survive. The active choices and the values that differ per
//! machine, such as secret environment values and absolute paths, are local
//! state kept outside the project.

use std::{
    collections::BTreeMap,
    io::{ErrorKind, Write},
    path::{Component, Path, PathBuf},
};

use retrowork_host::{
    files::{Files, TemporaryFile},
    place::Place,
    work::{Link, Lost, Question, Told, Work},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::Digest as _;

use crate::{
    Project, ProjectProvider,
    config::{CONFIG_PATH, ProjectConfig},
};

/// Most configurations of each kind a project may have.
pub const MAX_CONFIGURATIONS: usize = 64;
const MAX_NAME: usize = 64;
const MAX_VARIABLES: usize = 128;
const MAX_TEXT: usize = 8192;
const MAX_ARGUMENTS: usize = 128;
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

/// Checks a configuration or variable name: 1–64 printable characters.
pub(crate) fn check_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty()
        || name.trim() != name
        || name.chars().count() > MAX_NAME
        || name.chars().any(char::is_control)
    {
        return Err(format!(
            "a name needs 1–{MAX_NAME} printable characters without surrounding spaces"
        ));
    }
    Ok(())
}

/// Checks environment variables: bounded, with names a process accepts.
pub(crate) fn check_environment(environment: &BTreeMap<String, String>) -> Result<(), String> {
    if environment.len() > MAX_VARIABLES {
        return Err(format!("more than {MAX_VARIABLES} environment variables"));
    }
    for (name, value) in environment {
        if name.is_empty() || name.contains(['=', '\0']) || name.len() > 256 {
            return Err(format!("invalid environment variable name `{name}`"));
        }
        if value.contains('\0') || value.len() > MAX_TEXT {
            return Err(format!(
                "environment variable `{name}` has an invalid value"
            ));
        }
    }
    Ok(())
}

/// Checks program or tool arguments: bounded and without NUL characters.
pub(crate) fn check_arguments(arguments: &[String]) -> Result<(), String> {
    if arguments.len() > MAX_ARGUMENTS
        || (arguments.iter()).any(|argument| argument.len() > MAX_TEXT || argument.contains('\0'))
    {
        return Err("too many or oversized arguments".into());
    }
    Ok(())
}

/// Reads `NAME=value` words as environment variables.
pub(crate) fn parse_environment(text: &str) -> Result<BTreeMap<String, String>, String> {
    let words = shlex::split(text).ok_or("the text has an unclosed quote")?;
    let mut environment = BTreeMap::new();
    for word in words {
        let (name, value) = word
            .split_once('=')
            .ok_or_else(|| format!("`{word}` is not NAME=value"))?;
        environment.insert(name.to_owned(), value.to_owned());
    }
    check_environment(&environment)?;
    Ok(environment)
}

/// Shell-style text of `words`.
pub(crate) fn words_text(words: &[String]) -> String {
    shlex::try_join(words.iter().map(String::as_str)).unwrap_or_else(|_| words.join(" "))
}

/// `NAME=value` text of `environment`. Values are quoted as a shell would need
/// them, so the text can be typed back.
pub(crate) fn environment_text(environment: &BTreeMap<String, String>) -> String {
    let words: Vec<String> = (environment.iter())
        .map(|(name, value)| {
            let value = shlex::try_quote(value)
                .map_or_else(|_| value.clone(), |quoted| quoted.into_owned());
            format!("{name}={value}")
        })
        .collect();
    words.join(" ")
}

impl BuildConfiguration {
    /// Reads one `[[build]]` table: `name`, `environment`, and provider
    /// settings in the remaining keys.
    fn from_table(mut table: toml::Table) -> Result<Self, String> {
        let name = match table.remove("name") {
            Some(toml::Value::String(name)) => name,
            _ => return Err("a [[build]] table has no `name` string".into()),
        };
        let environment = match table.remove("environment") {
            None => BTreeMap::new(),
            Some(value) => value.try_into().map_err(|_| {
                format!("build configuration `{name}`: `environment` must map names to strings")
            })?,
        };
        let settings = match serde_json::to_value(table) {
            Ok(Value::Object(settings)) => settings,
            _ => {
                return Err(format!(
                    "build configuration `{name}` has unreadable settings"
                ));
            }
        };
        Ok(Self {
            name,
            environment,
            settings,
        })
    }

    /// The `[[build]]` table that holds this configuration.
    fn to_table(&self) -> Result<toml::Table, String> {
        let mut table = toml::Table::new();
        table.insert("name".into(), toml::Value::String(self.name.clone()));
        for (key, value) in &self.settings {
            let value = toml::Value::try_from(value)
                .map_err(|error| format!("setting `{key}` cannot be written: {error}"))?;
            table.insert(key.clone(), value);
        }
        if !self.environment.is_empty() {
            let environment =
                toml::Value::try_from(&self.environment).map_err(|e| e.to_string())?;
            table.insert("environment".into(), environment);
        }
        Ok(table)
    }
}

/// The configurations of one project, checked as a whole.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Set {
    pub(crate) builds: Vec<BuildConfiguration>,
    pub(crate) runs: Vec<RunConfiguration>,
}

impl RunConfiguration {
    fn target<'a>(&self, project: &'a Project) -> Option<&'a crate::Target> {
        project
            .unit(&self.unit)?
            .targets
            .iter()
            .find(|target| target.id == self.target)
    }

    /// Why it cannot run now, if `project` does not have its target. It may
    /// exist again later, such as on another branch.
    pub(crate) fn missing_target(&self, project: &Project) -> Option<String> {
        self.target(project).is_none().then(|| {
            format!(
                "run configuration `{}`: the project has no target `{}` in `{}`",
                self.name, self.target, self.unit
            )
        })
    }
}

impl Set {
    /// The configurations `config` lists, or the provider's defaults when it
    /// lists no build configurations, after checking every one. A run
    /// configuration whose target is missing is one of them.
    pub(crate) fn read(
        config: &ProjectConfig,
        project: &Project,
        provider: Option<&dyn ProjectProvider>,
        facts: &Value,
    ) -> Result<Self, String> {
        let mut builds = (config.build.iter().cloned())
            .map(BuildConfiguration::from_table)
            .collect::<Result<Vec<_>, _>>()?;
        if builds.is_empty() {
            builds = provider.map_or_else(Vec::new, |provider| {
                provider.default_build_configurations(project)
            });
        }
        let runs = (config.run.iter().cloned())
            .map(|table| {
                let name = (table.get("name").and_then(toml::Value::as_str))
                    .unwrap_or("(unnamed)")
                    .to_owned();
                toml::Value::Table(table)
                    .try_into()
                    .map_err(|error| format!("run configuration `{name}`: {error}"))
            })
            .collect::<Result<Vec<RunConfiguration>, _>>()?;
        let set = Self { builds, runs };
        set.check(project, provider, facts)?;
        Ok(set)
    }

    /// Checks every configuration and that names are unique. Errors name
    /// the configuration and the reason. A missing target is no error.
    pub(crate) fn check(
        &self,
        project: &Project,
        provider: Option<&dyn ProjectProvider>,
        facts: &Value,
    ) -> Result<(), String> {
        if self.builds.len() > MAX_CONFIGURATIONS || self.runs.len() > MAX_CONFIGURATIONS {
            return Err(format!(
                "a project has at most {MAX_CONFIGURATIONS} configurations of each kind"
            ));
        }
        for (index, build) in self.builds.iter().enumerate() {
            if self.builds[..index]
                .iter()
                .any(|other| other.name == build.name)
            {
                return Err(format!(
                    "two build configurations are named `{}`",
                    build.name
                ));
            }
            self.check_build(build, project, provider, facts)?;
        }
        for (index, run) in self.runs.iter().enumerate() {
            if self.runs[..index]
                .iter()
                .any(|other| other.name == run.name)
            {
                return Err(format!("two run configurations are named `{}`", run.name));
            }
            self.check_stored_run(run, project)?;
        }
        Ok(())
    }

    /// Checks one build configuration; the error starts with its name.
    pub(crate) fn check_build(
        &self,
        build: &BuildConfiguration,
        project: &Project,
        provider: Option<&dyn ProjectProvider>,
        facts: &Value,
    ) -> Result<(), String> {
        let checked = check_name(&build.name)
            .and_then(|()| check_environment(&build.environment))
            .and_then(|()| match provider {
                Some(provider) => provider.check_build_configuration(project, facts, build),
                None => Err("projects without a build tool have no build configurations".into()),
            });
        checked.map_err(|reason| format!("build configuration `{}`: {reason}", build.name))
    }

    /// Checks that one run configuration can launch its target with the build
    /// configurations; the error starts with its name.
    pub(crate) fn check_run(
        &self,
        run: &RunConfiguration,
        project: &Project,
    ) -> Result<(), String> {
        match run.missing_target(project) {
            Some(reason) => Err(reason),
            None => self.check_stored_run(run, project),
        }
    }

    /// Checks one run configuration, whose target may be missing.
    fn check_stored_run(&self, run: &RunConfiguration, project: &Project) -> Result<(), String> {
        let checked = (|| {
            check_name(&run.name)?;
            check_environment(&run.environment)?;
            check_arguments(&run.arguments)?;
            if let Some(target) = run.target(project)
                && !crate::configured::launchable(project, &run.unit, target)
            {
                return Err(format!(
                    "{} {} cannot be launched; choose a binary, an example or a test",
                    target.kind.label(),
                    target.name,
                ));
            }
            if let Some(directory) = &run.working_directory
                && (directory.as_os_str().is_empty()
                    || directory
                        .components()
                        .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir)))
            {
                return Err(
                    "the shared working directory must be relative to the project, without `..`"
                        .into(),
                );
            }
            if let Some(build) = &run.build
                && !self.builds.iter().any(|item| &item.name == build)
            {
                return Err(format!(
                    "it uses build configuration `{build}`, which does not exist"
                ));
            }
            Ok(())
        })();
        checked.map_err(|reason| format!("run configuration `{}`: {reason}", run.name))
    }

    /// The tables that hold the configurations of `kind`.
    fn tables(&self, kind: Kind) -> Result<Vec<toml::Table>, String> {
        let run_table = |run: &RunConfiguration| {
            toml::Table::try_from(run).map_err(|error| {
                format!(
                    "run configuration `{}` cannot be written: {error}",
                    run.name
                )
            })
        };
        match kind {
            Kind::Build => (self.builds.iter())
                .map(BuildConfiguration::to_table)
                .collect(),
            Kind::Run => self.runs.iter().map(run_table).collect(),
        }
    }

    pub(crate) fn build(&self, name: &str) -> Option<&BuildConfiguration> {
        self.builds.iter().find(|build| build.name == name)
    }

    pub(crate) fn run(&self, name: &str) -> Option<&RunConfiguration> {
        self.runs.iter().find(|run| run.name == name)
    }

    pub(crate) fn build_mut(&mut self, name: &str) -> Option<&mut BuildConfiguration> {
        self.builds.iter_mut().find(|build| build.name == name)
    }

    pub(crate) fn run_mut(&mut self, name: &str) -> Option<&mut RunConfiguration> {
        self.runs.iter_mut().find(|run| run.name == name)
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
    fn key(self) -> &'static str {
        match self {
            Kind::Build => "build",
            Kind::Run => "run",
        }
    }
}

/// A change of the configurations in a shared file. It can be made again when another
/// program has changed the file meanwhile.
///
/// Only the tables of configurations that differ from `before` change, and in them only
/// the values that differ, so that comments and layout survive.
pub(crate) struct SharedChange {
    /// The text that a project without a file starts with.
    pub(crate) empty: String,
    /// What the user has seen.
    pub(crate) before: Set,
    pub(crate) after: Set,
    /// A configuration that keeps its table under a new name: the old and the new one.
    pub(crate) renamed: Option<(Kind, String, String)>,
}

impl SharedChange {
    /// Makes the change in the text of a file, if there is one. A text that cannot be
    /// parsed is not changed.
    pub(crate) fn apply(&self, text: Option<&str>) -> Result<String, String> {
        let mut document: toml_edit::DocumentMut = text
            .unwrap_or(&self.empty)
            .parse()
            .map_err(|error| format!("cannot update {CONFIG_PATH}: {error}"))?;
        for kind in [Kind::Build, Kind::Run] {
            let renamed = (self.renamed.as_ref())
                .filter(|(of, ..)| *of == kind)
                .map(|(_, old, new)| (old.as_str(), new.as_str()));
            let (before, after) = (self.before.tables(kind)?, self.after.tables(kind)?);
            update_tables(&mut document, kind.key(), &before, &after, renamed)?;
        }
        let updated = document.to_string();
        // Checks the result reads back before it replaces the file.
        ProjectConfig::parse(&updated)?;
        Ok(updated)
    }
}

/// Changes the array of tables `key` from the configurations `before` to those in
/// `after`. The table of each configuration, found by its name, is reused. What another
/// program has added or removed meanwhile stays so.
fn update_tables(
    document: &mut toml_edit::DocumentMut,
    key: &str,
    before: &[toml::Table],
    after: &[toml::Table],
    renamed: Option<(&str, &str)>,
) -> Result<(), String> {
    let mut existing: Vec<toml_edit::Table> = match document.remove(key) {
        Some(toml_edit::Item::ArrayOfTables(array)) => array.into_iter().collect(),
        Some(toml_edit::Item::None) | None => Vec::new(),
        Some(_) => {
            return Err(format!(
                "`{key}` in {CONFIG_PATH} is not an array of tables"
            ));
        }
    };
    let written_name = |table: &toml_edit::Table| {
        let name = table.get("name").and_then(toml_edit::Item::as_str);
        name.map(str::to_owned)
    };
    // Without any table the usual configurations count, which are written with the first.
    let has_tables = !existing.is_empty();
    let mut array = toml_edit::ArrayOfTables::new();
    for desired in after {
        let name = table_name(desired);
        let previous = match renamed {
            Some((old, new)) if Some(new) == name => Some(old),
            _ => name,
        };
        let old = before.iter().find(|table| table_name(table) == previous);
        let found = (existing.iter()).position(|table| written_name(table).as_deref() == previous);
        let (mut table, old) = match found {
            Some(index) => (existing.remove(index), old),
            None if has_tables && old == Some(desired) => continue,
            None => (toml_edit::Table::new(), None),
        };
        update_table(&mut table, old, desired)?;
        array.push(table);
    }
    let is_new = |table: &toml_edit::Table| {
        let name = written_name(table);
        before
            .iter()
            .all(|known| table_name(known) != name.as_deref())
    };
    for table in existing.into_iter().filter(is_new) {
        array.push(table);
    }
    if !array.is_empty() {
        document.insert(key, toml_edit::Item::ArrayOfTables(array));
    }
    Ok(())
}

fn table_name(table: &toml::Table) -> Option<&str> {
    table.get("name").and_then(toml::Value::as_str)
}

/// Changes the values of `table` in which `desired` differs from `old`, the
/// configuration that it holds. The rest stays as it is written, also a default
/// that is spelled out, and a changed value keeps the comments around it.
fn update_table(
    table: &mut toml_edit::Table,
    old: Option<&toml::Table>,
    desired: &toml::Table,
) -> Result<(), String> {
    for key in old.into_iter().flat_map(toml::Table::keys) {
        if !desired.contains_key(key) {
            table.remove(key);
        }
    }
    for (key, value) in desired {
        if old.and_then(|old| old.get(key)) == Some(value) {
            continue;
        }
        let mut edited: toml_edit::Value = value
            .to_string()
            .parse()
            .map_err(|error| format!("setting `{key}` cannot be written: {error}"))?;
        // Inserting it again would drop the comment lines above the key.
        if let Some(item) = table.get_mut(key) {
            if let Some(previous) = item.as_value() {
                edited.decor_mut().clone_from(previous.decor());
            }
            *item = toml_edit::Item::Value(edited);
        } else {
            table.insert(key, toml_edit::Item::Value(edited));
        }
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt as _};

    use retrowork_platform::here;

    use super::*;

    fn build(name: &str, profile: &str) -> BuildConfiguration {
        BuildConfiguration {
            name: name.into(),
            environment: BTreeMap::new(),
            settings: serde_json::json!({ "profile": profile })
                .as_object()
                .unwrap()
                .clone(),
        }
    }

    /// A change from the builds `before` to those in `after`.
    fn change(before: &[BuildConfiguration], after: &[BuildConfiguration]) -> SharedChange {
        let set = |builds: &[BuildConfiguration]| Set {
            builds: builds.to_vec(),
            runs: Vec::new(),
        };
        let empty = ProjectConfig::new("demo".into(), "cargo".into(), Vec::new());
        SharedChange {
            empty: empty.to_text().unwrap(),
            before: set(before),
            after: set(after),
            renamed: None,
        }
    }

    fn names(text: &str) -> Vec<String> {
        let builds = ProjectConfig::parse(text).unwrap().build;
        let name = |table: &toml::Table| table_name(table).unwrap().to_owned();
        builds.iter().map(name).collect()
    }

    #[test]
    fn a_change_keeps_comments_layout_and_the_table_of_a_renamed_configuration() {
        let text = "# Shared with the team.\nversion = 1\nname = \"demo\"\nprovider = \"cargo\"\n\n\
                    # The build we ship.\n[[build]]\nname = \"Release\"\nprofile = \"release\" # keep optimised\n\
                    environment = { A = \"1\" }\n\n[[build]]\nname = \"Debug\"\nprofile = \"dev\"\n";
        let with_variable = |name: &str| {
            let mut build = build(name, "release");
            build.environment.insert("A".into(), "1".into());
            build
        };
        let renaming = SharedChange {
            renamed: Some((Kind::Build, "Release".into(), "Shipped".into())),
            ..change(
                &[with_variable("Release"), build("Debug", "dev")],
                &[with_variable("Shipped"), build("Debug", "test")],
            )
        };
        let written = renaming.apply(Some(text)).unwrap();
        for part in [
            "# Shared with the team.\nversion = 1\n",
            "# The build we ship.\n[[build]]\nname = \"Shipped\"\n",
            "profile = \"release\" # keep optimised\n",
            "environment = { A = \"1\" }\n",
            "name = \"Debug\"\nprofile = \"test\"",
        ] {
            assert!(written.contains(part), "{part:?} in:\n{written}");
        }
        assert_eq!(names(&written), ["Shipped", "Debug"]);
        assert!(renaming.apply(Some("version = ")).is_err());
    }

    #[test]
    fn a_change_leaves_what_another_program_did_meanwhile() {
        let (debug, release) = (build("Debug", "dev"), build("Release", "release"));
        let text = |builds: &[BuildConfiguration]| change(&[], builds).apply(None).unwrap();
        let faster = build("Release", "bench");
        let edit = change(
            &[debug.clone(), release.clone()],
            &[debug.clone(), faster.clone(), build("Own", "dev")],
        );
        // The other program has added one and removed one that the user did not touch.
        let now = text(&[release.clone(), build("Theirs", "test")]);
        let written = edit.apply(Some(&now)).unwrap();
        assert_eq!(names(&written), ["Release", "Own", "Theirs"]);
        assert!(written.contains("profile = \"bench\""), "{written}");
        // One that the user has changed comes back, and one that they removed is gone.
        let written = edit
            .apply(Some(&text(std::slice::from_ref(&debug))))
            .unwrap();
        assert_eq!(names(&written), ["Debug", "Release", "Own"]);
        let removal = change(&[debug.clone(), release], std::slice::from_ref(&debug));
        let now = text(&[debug, build("Release", "test"), build("Theirs", "test")]);
        assert_eq!(
            names(&removal.apply(Some(&now)).unwrap()),
            ["Debug", "Theirs"]
        );
    }

    #[test]
    fn the_first_change_makes_the_whole_file_or_nothing() {
        let mut huge = build("Huge", "dev");
        huge.environment.insert("A".into(), "x".repeat(64 * 1024));
        let reason = change(&[], &[huge]).apply(None).unwrap_err();
        assert!(reason.contains("too large"), "{reason}");
        // The usual configurations count no more once there is one in the file.
        let usual = build("Debug", "dev");
        let written = change(
            std::slice::from_ref(&usual),
            &[usual.clone(), build("Release", "release")],
        );
        let written = written.apply(None).unwrap();
        assert_eq!(names(&written), ["Debug", "Release"]);
        assert_eq!(ProjectConfig::parse(&written).unwrap().name, "demo");
    }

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
        assert_eq!(
            parse_environment("A=1 B='two words'").unwrap()["B"],
            "two words"
        );
        assert!(parse_environment("=1").is_err());
        assert!(check_arguments(&["a\0b".to_owned()]).is_err());
        assert_eq!(words_text(&["--a".into(), "b c".into()]), "--a 'b c'");
    }
}
