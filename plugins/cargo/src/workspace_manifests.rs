//! Finds open member manifests even when Cargo cannot parse them yet.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Component, Path, PathBuf},
};

use glob::{MatchOptions, Pattern};
use retrowork_host::{files::Files, work::Cancellation};
use retrowork_platform::document_file::{DocumentFile, FileError, identity};
use retrowork_projects::MAX_DISCOVERY_BYTES;
use serde::Deserialize;
use toml::Table;

/// Bounds the paths retained by the preflight walk independently of manifest sizes.
const MAX_MANIFESTS: usize = 16_384;

#[derive(Deserialize)]
struct Manifest {
    workspace: Option<Workspace>,
    package: Option<Package>,
    #[serde(flatten)]
    dependencies: Dependencies,
    #[serde(default)]
    target: BTreeMap<String, Dependencies>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Workspace {
    members: Vec<String>,
    exclude: Vec<String>,
    dependencies: Table,
}

#[derive(Deserialize)]
struct Package {
    workspace: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct Dependencies {
    dependencies: Table,
    #[serde(alias = "dev_dependencies")]
    dev_dependencies: Table,
    #[serde(alias = "build_dependencies")]
    build_dependencies: Table,
}

impl Dependencies {
    fn entries(&self) -> impl Iterator<Item = (&String, &toml::Value)> {
        self.dependencies
            .iter()
            .chain(&self.dev_dependencies)
            .chain(&self.build_dependencies)
    }
}

impl Manifest {
    /// Inherited paths are relative to the workspace root. Other paths are relative to this package.
    fn local_dependencies<'a>(
        &'a self,
        workspace: &'a Workspace,
        root: &'a Path,
        directory: &'a Path,
    ) -> impl Iterator<Item = PathBuf> + 'a {
        self.dependencies
            .entries()
            .chain(self.target.values().flat_map(Dependencies::entries))
            .filter_map(move |(name, dependency)| {
                if dependency.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
                    let path = workspace.dependencies.get(name)?.get("path")?.as_str()?;
                    Some(cargo_path(root, path))
                } else {
                    Some(cargo_path(directory, dependency.get("path")?.as_str()?))
                }
            })
    }
}

/// Walks saved workspace members and reachable local dependencies. Keeps invalid
/// members eligible so their editor corrections can be saved before discovery.
pub(super) fn candidates(
    files: &Files,
    root: &Path,
    open_paths: &[PathBuf],
    unsaved_paths: &BTreeSet<PathBuf>,
    cancellation: &Cancellation,
) -> Result<Option<BTreeSet<PathBuf>>, String> {
    check_cancelled(cancellation)?;
    let mut remaining = MAX_DISCOVERY_BYTES as u64;
    let root_manifest = root.join("Cargo.toml");
    let Some(manifest) = read_manifest(files, &root_manifest, &mut remaining)? else {
        return Ok(None);
    };
    let empty_workspace = Workspace::default();
    let workspace = manifest.workspace.as_ref().unwrap_or(&empty_workspace);
    let excluded = workspace
        .exclude
        .iter()
        .map(|path| root.join(path))
        .collect::<Vec<_>>();
    let explicit = workspace
        .members
        .iter()
        .map(|path| cargo_path(root, path))
        .collect::<BTreeSet<_>>();
    let options = MatchOptions {
        require_literal_separator: true,
        ..MatchOptions::new()
    };
    let excluded = |directory: &Path| {
        !explicit.contains(directory) && excluded.iter().any(|path| directory.starts_with(path))
    };
    let declared = declared_members(root, &workspace.members, open_paths, options, cancellation)?;
    let mut visited = BTreeSet::from([root.to_owned()]);
    let mut eligible = BTreeSet::from([root_manifest]);
    let mut queue = VecDeque::new();
    for directory in &declared {
        if !excluded(directory) && visited.insert(directory.clone()) {
            queue.push_back((directory.clone(), true));
        }
    }
    enqueue_dependencies(
        &manifest,
        workspace,
        root,
        root,
        &excluded,
        &mut visited,
        &mut queue,
    )?;
    while let Some((directory, explicit)) = queue.pop_front() {
        check_cancelled(cancellation)?;
        let path = directory.join("Cargo.toml");
        let unsaved =
            unsaved_paths.contains(&path) || unsaved_paths.contains(&identity(files, &path));
        let member = if explicit && unsaved {
            None
        } else {
            read_manifest(files, &path, &mut remaining)?
        };
        if !explicit
            && member.as_ref().is_some_and(|member| {
                member.workspace.is_some()
                    || member
                        .package
                        .as_ref()
                        .and_then(|package| package.workspace.as_ref())
                        .is_some_and(|workspace| cargo_path(&directory, workspace) != root)
            })
        {
            continue;
        }
        eligible.insert(path);
        if !unsaved && let Some(member) = member {
            enqueue_dependencies(
                &member,
                workspace,
                root,
                &directory,
                &excluded,
                &mut visited,
                &mut queue,
            )?;
        }
    }
    Ok(Some(eligible))
}

fn read_manifest(
    files: &Files,
    path: &Path,
    remaining: &mut u64,
) -> Result<Option<Manifest>, String> {
    match DocumentFile::open_budgeted(files, path, MAX_DISCOVERY_BYTES as u64, remaining) {
        Ok(file) => Ok(toml::from_str(&file.text()).ok()),
        Err(FileError::TooLarge(_)) => {
            Err("Cargo workspace manifests exceed the preflight read limit".into())
        }
        Err(_) => Ok(None),
    }
}

/// Expands declared patterns on disk to find logical paths of symlinked manifests.
/// Open destinations can match a pattern before the manifest is written.
#[expect(
    clippy::disallowed_methods,
    reason = "Cargo needs these files on a disk as well"
)]
fn declared_members(
    root: &Path,
    members: &[String],
    open_paths: &[PathBuf],
    options: MatchOptions,
    cancellation: &Cancellation,
) -> Result<BTreeSet<PathBuf>, String> {
    let mut directories = BTreeSet::new();
    for member in members {
        check_cancelled(cancellation)?;
        let text = pattern(root, member);
        let matches = glob::glob_with(&text, options)
            .map_err(|error| format!("Invalid Cargo workspace member {member:?}: {error}"))?;
        let mut matched = false;
        for directory in matches {
            check_cancelled(cancellation)?;
            matched = true;
            // Cargo expands globs over the filesystem first, then normalizes
            // each match before opening its manifest.
            directories.insert(normalize(&directory.map_err(|error| error.to_string())?));
            check_count(directories.len())?;
        }
        if !matched {
            directories.insert(cargo_path(root, member));
        }
        let matcher = Pattern::new(&text).expect("glob already checked the pattern");
        for path in open_paths {
            if path.file_name().is_some_and(|name| name == "Cargo.toml")
                && let Some(directory) = path.parent()
                && matcher.matches_path_with(directory, options)
            {
                directories.insert(directory.to_owned());
            }
        }
        check_count(directories.len())?;
    }
    Ok(directories)
}

fn enqueue_dependencies(
    manifest: &Manifest,
    workspace: &Workspace,
    root: &Path,
    directory: &Path,
    excluded: &impl Fn(&Path) -> bool,
    visited: &mut BTreeSet<PathBuf>,
    queue: &mut VecDeque<(PathBuf, bool)>,
) -> Result<(), String> {
    for dependency in manifest.local_dependencies(workspace, root, directory) {
        if dependency.starts_with(root)
            && !excluded(&dependency)
            && visited.insert(dependency.clone())
        {
            check_count(visited.len())?;
            queue.push_back((dependency, false));
        }
    }
    Ok(())
}

fn check_cancelled(cancellation: &Cancellation) -> Result<(), String> {
    if cancellation.is_cancelled() {
        Err("Workspace manifest scan stopped".into())
    } else {
        Ok(())
    }
}

fn check_count(count: usize) -> Result<(), String> {
    if count > MAX_MANIFESTS {
        Err(format!(
            "Cargo workspace exceeds the preflight limit of {MAX_MANIFESTS} manifest paths"
        ))
    } else {
        Ok(())
    }
}

fn pattern(root: &Path, path: &str) -> String {
    let escaped = PathBuf::from(Pattern::escape(&root.to_string_lossy()));
    escaped.join(path).to_string_lossy().into_owned()
}

/// Matches Cargo's normalization for literal dependency paths and unmatched member patterns.
fn cargo_path(root: &Path, path: &str) -> PathBuf {
    normalize(&root.join(path))
}

fn normalize(path: &Path) -> PathBuf {
    let mut joined = PathBuf::new();
    for part in path.components() {
        if part == Component::ParentDir {
            joined.pop();
        } else {
            joined.push(part);
        }
    }
    joined
}
