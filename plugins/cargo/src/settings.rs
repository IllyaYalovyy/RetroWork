//! Cargo's part of a build configuration: profile, features, target
//! platform and extra Cargo arguments, checked against what the workspace
//! and the toolchain accept.
//!
//! Feature names come from `cargo metadata`. Profile names are the built-in
//! ones and those the workspace manifest declares under `[profile]`, which
//! is where Cargo reads custom profiles from. Target triples are the ones
//! `rustc --print target-list` names.

use std::{collections::BTreeSet, io::Read as _, path::Path};

use retrowork_platform::task::{Captured, ProcessSpec};
use retrowork_projects::{BuildConfiguration, Project, SettingField, SettingKind};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Profiles every Cargo workspace has.
const BUILT_IN_PROFILES: [&str; 4] = ["bench", "dev", "release", "test"];
/// Largest workspace manifest read for profile names.
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

fn is_false(value: &bool) -> bool {
    !value
}

/// The Cargo settings of a build configuration, as the shared project file
/// holds them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct CargoSettings {
    /// `dev`, `release` or a custom profile; `dev` when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Features to enable, as `feature` or `package/feature`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
    #[serde(skip_serializing_if = "is_false")]
    /// Enable every feature of the selected packages.
    pub all_features: bool,
    #[serde(skip_serializing_if = "is_false")]
    /// Disable the default features of the selected packages.
    pub no_default_features: bool,
    /// The target triple to build for; the host when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Passed to Cargo after the settings above, before Cargo's output
    /// options.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cargo_arguments: Vec<String>,
}

impl CargoSettings {
    /// The Cargo settings of `configuration`. Errors name the unreadable
    /// setting.
    pub fn of(configuration: &BuildConfiguration) -> Result<Self, String> {
        serde_json::from_value(Value::Object(configuration.settings.clone()))
            .map_err(|error| format!("invalid Cargo setting: {error}"))
    }

    fn settings(&self) -> Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(settings)) => settings,
            _ => Map::new(),
        }
    }

    /// The Cargo options that apply these settings. An unset profile leaves
    /// the choice to Cargo, which tests with its `test` profile; an explicit
    /// `dev` is passed on.
    pub(crate) fn options(&self) -> Vec<String> {
        let mut options = Vec::new();
        match self.profile.as_deref() {
            None => {}
            Some("release") => options.push("--release".to_owned()),
            Some(profile) => options.push(format!("--profile={profile}")),
        }
        if !self.features.is_empty() {
            options.push(format!("--features={}", self.features.join(",")));
        }
        if self.all_features {
            options.push("--all-features".into());
        }
        if self.no_default_features {
            options.push("--no-default-features".into());
        }
        if let Some(target) = &self.target {
            options.push(format!("--target={target}"));
        }
        options.extend(self.cargo_arguments.iter().cloned());
        options
    }

    /// Prevents extra Cargo arguments from changing the verification scope selected in Projects.
    pub(crate) fn check_verification_scope(&self) -> Result<(), String> {
        let selection = self.cargo_arguments.iter().find(|argument| {
            let name = argument
                .split_once('=')
                .map_or(argument.as_str(), |(name, _)| name);
            matches!(
                name,
                "--workspace"
                    | "--all"
                    | "--exclude"
                    | "--package"
                    | "--lib"
                    | "--bin"
                    | "--bins"
                    | "--example"
                    | "--examples"
                    | "--test"
                    | "--tests"
                    | "--bench"
                    | "--benches"
                    | "--all-targets"
            ) || argument
                .strip_prefix('-')
                .filter(|flags| !flags.starts_with('-'))
                .and_then(|flags| flags.chars().find(|flag| SHORT_WITH_VALUE.contains(flag)))
                == Some('p')
        });
        match selection {
            Some(option) => Err(format!(
                "Cargo argument `{option}` changes the verification scope. Select the workspace, package or target in Projects instead."
            )),
            None => Ok(()),
        }
    }

    /// Keeps artifact location, resolution and preview options for a clean across all profiles.
    pub(crate) fn clean_options(&self) -> Result<Vec<String>, String> {
        let mut options = Vec::new();
        let mut arguments = self.cargo_arguments.iter();
        while let Some(argument) = arguments.next() {
            let (name, inline) = argument
                .split_once('=')
                .map_or((argument.as_str(), false), |(name, _)| (name, true));
            match name {
                "--target-dir" | "--config" => {
                    options.push(argument.clone());
                    if !inline {
                        let value = arguments
                            .next()
                            .filter(|value| !value.starts_with('-'))
                            .ok_or_else(|| format!("Cargo argument {name} needs a value"))?;
                        options.push(value.clone());
                    }
                }
                "--locked" | "--offline" | "--frozen" | "--dry-run" => {
                    options.push(argument.clone());
                }
                // A preview flag can appear in a group of short Cargo options.
                _ if argument
                    .strip_prefix('-')
                    .filter(|flags| !flags.starts_with('-'))
                    .is_some_and(|flags| {
                        flags
                            .chars()
                            .take_while(|flag| !SHORT_WITH_VALUE.contains(flag))
                            .any(|flag| flag == 'n')
                    }) =>
                {
                    options.push("--dry-run".into());
                }
                _ => {}
            }
        }
        Ok(options)
    }
}

/// Debug and Release, the configurations every Cargo project starts with.
pub(crate) fn defaults() -> Vec<BuildConfiguration> {
    [("Debug", "dev"), ("Release", "release")]
        .into_iter()
        .map(|(name, profile)| BuildConfiguration {
            name: name.into(),
            environment: Default::default(),
            settings: CargoSettings {
                profile: Some(profile.into()),
                ..CargoSettings::default()
            }
            .settings(),
        })
        .collect()
}

/// What settings are checked against, read when a project opens.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
struct Facts {
    /// Custom profiles the workspace manifest declares.
    profiles: Vec<String>,
    /// Target triples the compiler knows; `None` when it could not list them.
    targets: Option<BTreeSet<String>>,
    /// Why the targets are unknown.
    targets_error: Option<String>,
    /// The compiler's own target triple; `None` when it could not say.
    host: Option<String>,
    /// Why the host triple is unknown.
    host_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    toolchain: Option<crate::Toolchain>,
}

impl Facts {
    fn read(value: &Value) -> Self {
        serde_json::from_value(value.clone()).unwrap_or_default()
    }

    fn profiles(&self) -> Vec<String> {
        let mut profiles: Vec<String> = BUILT_IN_PROFILES.map(str::to_owned).to_vec();
        profiles.extend(self.profiles.iter().cloned());
        profiles.sort();
        profiles.dedup();
        profiles
    }
}

/// The custom profiles in the `[profile]` table of a workspace manifest.
fn manifest_profiles(manifest: &str) -> Result<Vec<String>, String> {
    let table: toml::Table =
        toml::from_str(manifest).map_err(|error| format!("cannot read Cargo.toml: {error}"))?;
    Ok((table.get("profile").and_then(toml::Value::as_table))
        .map(|profiles| profiles.keys().cloned().collect())
        .unwrap_or_default())
}

/// Reads the custom build profiles from the root manifest.
pub(super) fn read_profiles(root: &Path) -> Result<Vec<String>, String> {
    let path = root.join("Cargo.toml");
    let mut manifest = String::new();
    std::fs::File::open(&path)
        .and_then(|file| file.take(MAX_MANIFEST_BYTES).read_to_string(&mut manifest))
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    manifest_profiles(&manifest)
}

/// Reads compiler facts independently of the manifest, whose last valid profiles may be retained.
pub(crate) fn facts(
    root: &Path,
    profiles: Vec<String>,
    query: &mut dyn FnMut(&ProcessSpec) -> Result<Captured, String>,
) -> Result<Value, String> {
    let (toolchain, version) = crate::toolchain::inspect(root, query);
    let targets = toolchain
        .pin(ProcessSpec::new("rustc", root).args(["--print", "target-list"]))
        .and_then(|spec| crate::toolchain::ask(query, spec));
    let mut facts = compiler_facts(profiles, version, targets);
    facts.toolchain = Some(toolchain);
    serde_json::to_value(facts).map_err(|error| error.to_string())
}

/// The last published custom profiles, usable while the manifest is invalid.
pub(super) fn previous_profiles(facts: &Value) -> Vec<String> {
    Facts::read(facts).profiles
}

fn compiler_facts(
    profiles: Vec<String>,
    version: Result<String, String>,
    targets: Result<String, String>,
) -> Facts {
    let (targets, targets_error) = match targets {
        Ok(list) => (
            Some(
                list.lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(str::to_owned)
                    .collect(),
            ),
            None,
        ),
        Err(error) => (None, Some(error)),
    };
    let (host, host_error) = match version.map(|version| {
        version.lines().find_map(|line| {
            line.strip_prefix("host: ")
                .map(|host| host.trim().to_owned())
        })
    }) {
        Ok(Some(host)) => (Some(host), None),
        Ok(None) => (None, Some("rustc -vV names no host".to_owned())),
        Err(error) => (None, Some(error)),
    };
    Facts {
        profiles,
        targets,
        targets_error,
        host,
        host_error,
        toolchain: None,
    }
}

/// The target triple that `settings` build for: their own, or the host's.
pub(crate) fn target_triple(settings: &CargoSettings, facts: &Value) -> Result<String, String> {
    if let Some(target) = &settings.target {
        return Ok(target.clone());
    }
    let facts = Facts::read(facts);
    facts.host.ok_or_else(|| {
        format!(
            "the host target triple is unknown: {}",
            facts
                .host_error
                .as_deref()
                .unwrap_or("the compiler was not asked")
        )
    })
}

/// The features a build configuration can choose, as `package/feature`.
/// `default` is on unless disabled, so it is not offered as a choice.
fn declared_features(project: &Project) -> Vec<String> {
    (project.units.iter())
        .flat_map(|unit| {
            (unit.features.iter())
                .filter(|feature| *feature != "default")
                .map(move |feature| format!("{}/{feature}", unit.name))
        })
        .collect()
}

/// Cargo options that the structured settings or the planner set, by
/// their long name, with the setting to use instead.
const OWNED_OPTIONS: [(&str, &str); 10] = [
    ("--profile", "the Profile setting"),
    ("--release", "the Profile setting"),
    ("--features", "the Features setting"),
    ("--all-features", "the All features setting"),
    ("--no-default-features", "the No default features setting"),
    ("--target", "the Target triple setting"),
    ("--manifest-path", "a run configuration's working directory"),
    ("--message-format", "nothing: RetroWork sets it"),
    ("--color", "nothing: RetroWork sets it"),
    ("--", "the arguments of a run configuration"),
];

/// Short Cargo options that take a value, which ends a group of short
/// options such as `-qF`.
const SHORT_WITH_VALUE: [char; 4] = ['F', 'j', 'p', 'Z'];

/// The owned option that `argument` sets, if any, in any of the forms Cargo
/// accepts: `--option`, `--option=value`, and short `-r` or `-F` options,
/// also grouped (`-qr`) or with an attached value (`-Fname`).
fn owned_option(argument: &str) -> Option<(&'static str, &'static str)> {
    if argument.starts_with("--") {
        let name = argument.split_once('=').map_or(argument, |(name, _)| name);
        return OWNED_OPTIONS
            .into_iter()
            .find(|(option, _)| *option == name);
    }
    let flags = argument.strip_prefix('-')?;
    for flag in flags.chars() {
        let long = match flag {
            'r' => "--release",
            'F' => "--features",
            _ if SHORT_WITH_VALUE.contains(&flag) => return None,
            _ => continue,
        };
        return OWNED_OPTIONS
            .into_iter()
            .find(|(option, _)| *option == long);
    }
    None
}

/// The settings the configuration dialog edits. Those about features are left
/// out in a project that declares none.
pub(crate) fn fields(project: &Project, facts: &Value) -> Vec<SettingField> {
    let field = |key: &str, label: &str, hint: &str, kind| SettingField {
        key: key.into(),
        label: label.into(),
        kind,
        hint: hint.into(),
    };
    let mut fields = vec![field(
        "profile",
        "Profile",
        "The one that Cargo takes",
        SettingKind::OneOf(Facts::read(facts).profiles()),
    )];
    let features = declared_features(project);
    if !features.is_empty() {
        fields.extend([
            field("features", "Features", "", SettingKind::AnyOf(features)),
            field("all-features", "All features", "", SettingKind::Flag),
            field(
                "no-default-features",
                "No default features",
                "",
                SettingKind::Flag,
            ),
        ]);
    }
    fields.extend([
        field(
            "target",
            "Target triple",
            "The platform of this computer",
            SettingKind::Text,
        ),
        field(
            "cargo-arguments",
            "Cargo arguments",
            "--offline -j 4",
            SettingKind::Words,
        ),
    ]);
    fields
}

/// Checks the Cargo settings of `configuration` against the project's
/// metadata and `facts`.
pub(crate) fn check(
    project: &Project,
    facts: &Value,
    configuration: &BuildConfiguration,
) -> Result<(), String> {
    let settings = CargoSettings::of(configuration)?;
    let facts = Facts::read(facts);
    if let Some(profile) = &settings.profile
        && !facts.profiles().contains(profile)
    {
        return Err(format!(
            "unknown profile `{profile}`; the workspace has {}",
            facts.profiles().join(", ")
        ));
    }
    for feature in &settings.features {
        let declared = match feature.split_once('/') {
            Some((package, name)) => (project.units.iter())
                .any(|unit| unit.name == package && unit.features.iter().any(|item| item == name)),
            None => {
                (project.units.iter()).any(|unit| unit.features.iter().any(|item| item == feature))
            }
        };
        if !declared {
            return Err(format!(
                "unknown feature `{feature}`; no package declares it"
            ));
        }
    }
    if let Some(target) = &settings.target {
        match &facts.targets {
            Some(targets) if targets.contains(target) => {}
            Some(_) => return Err(format!("unknown target triple `{target}`")),
            None => {
                return Err(format!(
                    "cannot check target triple `{target}`: {}",
                    facts
                        .targets_error
                        .as_deref()
                        .unwrap_or("the compiler did not list its targets")
                ));
            }
        }
    }
    if settings.cargo_arguments.len() > 64
        || (settings.cargo_arguments.iter())
            .any(|argument| argument.contains('\0') || argument.len() > 4096)
    {
        return Err("Cargo arguments must be at most 64 options of at most 4096 bytes".into());
    }
    if let Some((argument, (option, instead))) = (settings.cargo_arguments.iter())
        .find_map(|argument| owned_option(argument).map(|owned| (argument, owned)))
    {
        return Err(format!(
            "Cargo argument `{argument}` sets `{option}`; use {instead}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod compiler_tests {
    use super::*;

    #[test]
    fn compiler_reports_host_and_targets_or_the_query_error() {
        let facts = compiler_facts(
            vec!["profiling".into()],
            Ok("rustc 1.90.0\nhost: x86_64-unknown-linux-gnu\n".into()),
            Ok("a-b-c\n\n x86_64-unknown-linux-gnu \n".into()),
        );
        assert_eq!(facts.profiles, ["profiling"]);
        assert_eq!(facts.host.as_deref(), Some("x86_64-unknown-linux-gnu"));
        assert_eq!(
            facts.targets.unwrap(),
            ["a-b-c".to_owned(), "x86_64-unknown-linux-gnu".to_owned()].into()
        );
        assert!(facts.host_error.is_none() && facts.targets_error.is_none());

        let facts = compiler_facts(vec![], Ok("rustc 1.90.0\n".into()), Err("not found".into()));
        assert_eq!(facts.host_error.as_deref(), Some("rustc -vV names no host"));
        assert_eq!(facts.targets_error.as_deref(), Some("not found"));
        let failed = compiler_facts(
            vec![],
            Err("no toolchain".into()),
            Err("no toolchain".into()),
        );
        assert_eq!(failed.host_error.as_deref(), Some("no toolchain"));
        assert!(failed.host.is_none() && failed.targets.is_none());
    }
}
