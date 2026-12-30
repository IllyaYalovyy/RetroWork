//! Checks named build, run and test configurations, and changes the shared ones.
//!
//! Shared configurations are `[[build]]`, `[[run]]` and `[[test]]` tables of
//! `.retrowork/project.toml`, which people may also edit by hand. A write
//! changes only the values that differ, through `toml_edit`, so comments and
//! layout survive.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path},
};

use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{
    BuildConfiguration, Project, ProjectProvider, RunConfiguration, Scope, Target, TargetKind,
    TestConfiguration,
    config::{CONFIG_PATH, ProjectConfig},
    configurations::{Kind, Launched, LaunchedMut},
    window::written_list::{to_written, update_list},
};

/// Most configurations of each kind a project may have.
pub const MAX_CONFIGURATIONS: usize = 64;

const MAX_NAME: usize = 64;

const MAX_VARIABLES: usize = 128;

const MAX_TEXT: usize = 8192;

const MAX_ARGUMENTS: usize = 128;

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
    pub(crate) tests: Vec<TestConfiguration>,
}

impl TestConfiguration {
    /// The tests of `scope`, without more about them.
    pub(crate) fn of(name: String, scope: &Scope) -> Self {
        Self {
            name,
            units: scope.units().to_vec(),
            target: match scope {
                Scope::Target { target, .. } => Some(target.clone()),
                _ => None,
            },
            ..Self::default()
        }
    }

    /// The part of the project that has its tests.
    pub(crate) fn scope(&self) -> Scope {
        match (&self.units[..], &self.target) {
            ([unit], Some(target)) => Scope::Target {
                unit: unit.clone(),
                target: target.clone(),
            },
            ([], _) => Scope::Project,
            ([unit], None) => Scope::Unit(unit.clone()),
            (units, _) => Scope::Units(units.to_vec()),
        }
    }

    /// Why it cannot run now, if it names what `project` does not have, or more than one
    /// run can have. A target that is missing may exist again later, such as on another
    /// branch.
    pub(crate) fn obstacle(&self, project: &Project) -> Option<String> {
        let missing = self.units.iter().find(|unit| project.unit(unit).is_none());
        if let Some(unit) = missing {
            Some(format!("the project has no package `{unit}`"))
        } else if let Some(target) = &self.target {
            Some(match &self.units[..] {
                [_] if self.module.is_some() && !self.tests.is_empty() => {
                    "it names a module and single tests, and can have only one of them".to_owned()
                }
                [_] if project.contains_scope(&self.scope()) => return None,
                [unit] => format!("the project has no target `{target}` in `{unit}`"),
                _ => format!("the target `{target}` needs exactly one package"),
            })
        } else {
            let module = self.module.as_ref()?;
            Some(format!("the module `{module}` needs a target"))
        }
    }

    /// [`Self::obstacle`] with the name of the configuration before it.
    pub(crate) fn problem(&self, project: &Project) -> Option<String> {
        let reason = self.obstacle(project)?;
        Some(format!("test configuration `{}`: {reason}", self.name))
    }
}

/// Reads tables of run or test configurations.
fn read_tables<T: DeserializeOwned>(kind: Kind, tables: &[toml::Table]) -> Result<Vec<T>, String> {
    let read = |table: &toml::Table| {
        let name = table_name(table).unwrap_or("(unnamed)");
        (toml::Value::Table(table.clone()).try_into())
            .map_err(|error| format!("{} configuration `{name}`: {error}", kind.key()))
    };
    tables.iter().map(read).collect()
}

/// The table that holds the run or test configuration `name`.
fn to_table(kind: Kind, name: &str, configuration: &impl Serialize) -> Result<toml::Table, String> {
    toml::Table::try_from(configuration).map_err(|error| {
        let kind = kind.key();
        format!("{kind} configuration `{name}` cannot be written: {error}")
    })
}

/// Checks that each configuration of `kind` has a name of its own.
fn check_unique<'a>(kind: Kind, names: impl Iterator<Item = &'a str>) -> Result<(), String> {
    let mut known = BTreeSet::new();
    for (index, name) in names.enumerate() {
        if index == MAX_CONFIGURATIONS {
            return Err(format!(
                "a project has at most {MAX_CONFIGURATIONS} configurations of each kind"
            ));
        }
        if !known.insert(name) {
            return Err(format!(
                "two {} configurations are named `{name}`",
                kind.key()
            ));
        }
    }
    Ok(())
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
    /// lists no build configurations, after checking every one. One that names what the
    /// project does not have is one of them.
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
        let set = Self {
            builds,
            runs: read_tables(Kind::Run, &config.run)?,
            tests: read_tables(Kind::Test, &config.test)?,
        };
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
        for kind in Kind::ALL {
            check_unique(kind, self.names(kind).into_iter())?;
        }
        for build in &self.builds {
            self.check_build(build, project, provider, facts)?;
        }
        for run in &self.runs {
            self.check_stored_run(run, project)?;
        }
        for test in &self.tests {
            self.check_launched(test.launched())?;
        }
        Ok(())
    }

    /// Why run and test configurations cannot run now that name what `project` does not
    /// have.
    pub(crate) fn missing(&self, project: &Project) -> Vec<String> {
        let runs = self
            .runs
            .iter()
            .filter_map(|run| run.missing_target(project));
        let tests = self.tests.iter().filter_map(|test| test.problem(project));
        runs.chain(tests).collect()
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

    /// Checks that a test configuration can run with the build configurations; the error
    /// starts with its name.
    pub(crate) fn check_test(
        &self,
        test: &TestConfiguration,
        project: &Project,
    ) -> Result<(), String> {
        match test.problem(project) {
            Some(reason) => Err(reason),
            None => self.check_launched(test.launched()),
        }
    }

    /// Checks one run configuration, whose target may be missing.
    fn check_stored_run(&self, run: &RunConfiguration, project: &Project) -> Result<(), String> {
        self.check_launched(run.launched())?;
        match run.target(project) {
            Some(target) if !launchable(project, &run.unit, target) => Err(format!(
                "run configuration `{}`: {} {} cannot be launched; choose a binary, an example or a test",
                run.name,
                target.kind.label(),
                target.name,
            )),
            _ => Ok(()),
        }
    }

    /// Checks the values that run and test configurations have in common.
    fn check_launched(&self, launched: Launched<'_>) -> Result<(), String> {
        let checked = (|| {
            check_name(launched.name)?;
            check_environment(launched.environment)?;
            check_arguments(launched.arguments)?;
            if let Some(directory) = launched.working_directory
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
            if let Some(build) = launched.build
                && self.build(build).is_none()
            {
                return Err(format!(
                    "it uses build configuration `{build}`, which does not exist"
                ));
            }
            Ok(())
        })();
        checked.map_err(|reason| {
            let kind = launched.kind.key();
            format!("{kind} configuration `{}`: {reason}", launched.name)
        })
    }

    /// The tables that hold the configurations of `kind`.
    fn tables(&self, kind: Kind) -> Result<Vec<toml::Table>, String> {
        match kind {
            Kind::Build => (self.builds.iter())
                .map(BuildConfiguration::to_table)
                .collect(),
            Kind::Run => (self.runs.iter())
                .map(|run| to_table(kind, &run.name, run))
                .collect(),
            Kind::Test => (self.tests.iter())
                .map(|test| to_table(kind, &test.name, test))
                .collect(),
        }
    }

    /// The names of the configurations of `kind`.
    pub(crate) fn names(&self, kind: Kind) -> Vec<&str> {
        match kind {
            Kind::Build => (self.builds.iter())
                .map(|build| build.name.as_str())
                .collect(),
            Kind::Run => self.runs.iter().map(|run| run.name.as_str()).collect(),
            Kind::Test => self.tests.iter().map(|test| test.name.as_str()).collect(),
        }
    }

    pub(crate) fn has(&self, kind: Kind, name: &str) -> bool {
        self.names(kind).contains(&name)
    }

    /// The run and test configurations that always use the build configuration `build`.
    pub(crate) fn users(&self, build: &str) -> impl Iterator<Item = Launched<'_>> {
        let runs = self.runs.iter().map(RunConfiguration::launched);
        let tests = self.tests.iter().map(TestConfiguration::launched);
        runs.chain(tests)
            .filter(move |launched| launched.build == Some(build))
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

    pub(crate) fn test(&self, name: &str) -> Option<&TestConfiguration> {
        self.tests.iter().find(|test| test.name == name)
    }

    pub(crate) fn test_mut(&mut self, name: &str) -> Option<&mut TestConfiguration> {
        self.tests.iter_mut().find(|test| test.name == name)
    }

    /// The common values of a run or test configuration.
    pub(crate) fn launched_mut(&mut self, kind: Kind, name: &str) -> Option<LaunchedMut<'_>> {
        match kind {
            Kind::Build => None,
            Kind::Run => self.run_mut(name).map(RunConfiguration::launched_mut),
            Kind::Test => self.test_mut(name).map(TestConfiguration::launched_mut),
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
        for kind in Kind::ALL {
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
/// that is spelled out, and a changed value keeps the comments around it and those
/// of the entries in it that stay.
fn update_table(
    table: &mut dyn toml_edit::TableLike,
    old: Option<&toml::Table>,
    desired: &toml::Table,
) -> Result<(), String> {
    for key in old.into_iter().flat_map(toml::Table::keys) {
        if !desired.contains_key(key) {
            table.remove(key);
        }
    }
    for (key, value) in desired {
        let old = old.and_then(|old| old.get(key));
        if old == Some(value) {
            continue;
        }
        // Inserting it again would drop the comment lines above the key.
        if let Some(item) = table.get_mut(key) {
            update_item(item, old, value)
        } else {
            to_written(value).map(|value| drop(table.insert(key, toml_edit::Item::Value(value))))
        }
        .map_err(|error| format!("setting `{key}` cannot be written: {error}"))?;
    }
    Ok(())
}

/// Changes `item` from `old` to `desired`. A table or a list that takes several lines
/// may have comments inside, so only the entries that differ change.
fn update_item(
    item: &mut toml_edit::Item,
    old: Option<&toml::Value>,
    desired: &toml::Value,
) -> Result<(), String> {
    let several_lines = item.is_table() || item.to_string().contains('\n');
    match desired {
        toml::Value::Table(desired) if several_lines => {
            if let Some(table) = item.as_table_like_mut() {
                return update_table(table, old.and_then(toml::Value::as_table), desired);
            }
        }
        toml::Value::Array(desired) if several_lines => {
            if let Some(list) = item.as_array_mut() {
                return update_list(list, desired);
            }
        }
        _ => {}
    }
    let mut edited = to_written(desired)?;
    if let Some(previous) = item.as_value() {
        edited.decor_mut().clone_from(previous.decor());
    }
    *item = toml_edit::Item::Value(edited);
    Ok(())
}

/// Whether a run configuration can launch `target`.
pub(crate) fn launchable(project: &Project, unit: &str, target: &Target) -> bool {
    matches!(
        target.kind,
        TargetKind::Binary | TargetKind::Example | TargetKind::Test
    ) && !project.workspace.as_ref().is_some_and(|workspace| {
        workspace
            .non_executable_examples
            .contains(&(unit.into(), target.id.clone()))
    })
}

/// The configuration of a project that is open was removed.
pub(crate) const LOST_CONFIGURATION: &str = "the project's RetroWork configuration is gone; restore it, or close the project and use File > Open Folder";

/// Tells the user which open project has a configuration that cannot be used, why, and
/// what helps.
pub(crate) fn unusable(root: &Path, reason: &str) -> String {
    format!(
        "Cannot use the configuration of {}:\n{reason}\nFix or restore the file. It counts as soon as it is right.",
        root.display()
    )
}

#[cfg(test)]
mod tests {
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
            ..Set::default()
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
    fn typed_words_are_read_as_a_shell_does() {
        assert_eq!(
            parse_environment("A=1 B='two words'").unwrap()["B"],
            "two words"
        );
        assert!(parse_environment("=1").is_err());
        assert!(check_arguments(&["a\0b".to_owned()]).is_err());
        assert_eq!(words_text(&["--a".into(), "b c".into()]), "--a 'b c'");
    }
}
