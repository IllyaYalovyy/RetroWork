//! Converts Cargo metadata into the workspace and its dependency graph.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use cargo_metadata::{
    CrateType, DependencyKind, Metadata, Package, Source, TargetKind as CargoKind,
};
use retrowork_host::{files::Files, task::Captured};
use retrowork_platform::document_file::identity;
use retrowork_projects::model::{
    PackageDependency, Project, Target, TargetKind, Unit, WorkspaceDetails,
};

pub(super) fn read(output: &Captured) -> Result<Metadata, String> {
    if !output.outcome.succeeded() {
        return Err(super::tool_failure("metadata", output));
    }
    serde_json::from_str(&output.stdout)
        .map_err(|error| format!("cargo metadata printed invalid JSON or metadata: {error}"))
}

pub(super) fn target_kind(kind: Option<&CargoKind>) -> TargetKind {
    match kind {
        Some(
            CargoKind::Lib
            | CargoKind::RLib
            | CargoKind::DyLib
            | CargoKind::CDyLib
            | CargoKind::StaticLib
            | CargoKind::ProcMacro,
        ) => TargetKind::Library,
        Some(CargoKind::Bin) => TargetKind::Binary,
        Some(CargoKind::Test) => TargetKind::Test,
        Some(CargoKind::Example) => TargetKind::Example,
        Some(CargoKind::Bench) => TargetKind::Benchmark,
        Some(CargoKind::CustomBuild) => TargetKind::BuildScript,
        other => TargetKind::Other(other.map_or_else(|| "target".into(), ToString::to_string)),
    }
}

fn source(source: Option<&Source>, path: Option<&Path>) -> String {
    match (source, path) {
        (Some(source), _) if source.repr.starts_with("git+") => format!("Git {source}"),
        (Some(source), _) => format!("registry {source}"),
        (None, Some(path)) => format!("path {}", path.display()),
        (None, None) => "registry".into(),
    }
}

fn kind(
    kind: DependencyKind,
    platform: Option<&cargo_metadata::cargo_platform::Platform>,
) -> String {
    let kind = match kind {
        DependencyKind::Normal => "normal",
        DependencyKind::Development => "dev",
        DependencyKind::Build => "build",
        _ => "other",
    };
    platform.map_or_else(
        || kind.to_owned(),
        |platform| format!("{kind} ({platform})"),
    )
}

/// Retains declarations even when Cargo cannot resolve the locked graph.
pub(super) fn workspace(
    files: &Files,
    directory: &Path,
    metadata: Metadata,
) -> Result<Project, String> {
    let mut details = WorkspaceDetails {
        build_folder: metadata.target_directory.into_std_path_buf(),
        ..WorkspaceDetails::default()
    };
    let mut units = Vec::new();
    let members: BTreeSet<_> = metadata.workspace_members.iter().collect();
    let member_roots: BTreeSet<_> = metadata
        .packages
        .iter()
        .filter(|package| members.contains(&package.id))
        .filter_map(|package| package.manifest_path.as_std_path().parent())
        .map(|directory| identity(files, directory))
        .collect();
    for package in metadata
        .packages
        .iter()
        .filter(|package| members.contains(&package.id))
    {
        let name = package.name.to_string();
        details
            .package_ids
            .insert(name.clone(), package.id.repr.clone());
        if package.targets.is_empty() {
            return Err(format!("package `{name}` has no targets"));
        }
        if metadata.workspace_default_members.is_available()
            && metadata.workspace_default_members.contains(&package.id)
        {
            details.default_members.insert(name.clone());
        }
        let mut targets = Vec::new();
        for target in &package.targets {
            let kind = target_kind(target.kind.first());
            let id = format!("{}:{}", kind.label(), target.name);
            if kind == TargetKind::Example && !target.crate_types.contains(&CrateType::Bin) {
                details
                    .non_executable_examples
                    .insert((name.clone(), id.clone()));
            }
            targets.push(Target {
                id,
                name: target.name.clone(),
                kind,
                source: Some(target.src_path.clone().into_std_path_buf()),
            });
        }
        targets.sort_by(|a, b| (&a.kind, &a.name).cmp(&(&b.kind, &b.name)));
        let mut declared = Vec::new();
        for dep in &package.dependencies {
            let path = (dep.path.as_ref()).map(|path| identity(files, path.as_std_path()));
            if let Some(path) = &path
                && !member_roots.contains(path)
            {
                details.source_roots.insert(path.clone(), dep.name.clone());
            }
            let mut features = dep.features.clone();
            if dep.uses_default_features {
                features.push("default".into());
            }
            features.sort();
            features.dedup();
            declared.push(PackageDependency {
                name: dep.rename.clone().unwrap_or_else(|| dep.name.clone()),
                version: dep.req.to_string(),
                source: source(dep.source.as_ref(), path.as_deref()),
                features,
                kind: kind(dep.kind, dep.target.as_ref()),
                package: None,
                file: None,
            });
        }
        declared.sort();
        details.members.insert(name.clone(), declared);
        units.push(Unit {
            id: name.clone(),
            name,
            version: Some(package.version.to_string()),
            manifest: package.manifest_path.clone().into_std_path_buf(),
            targets,
            features: package.features.keys().cloned().collect(),
        });
    }
    if units.len() != members.len() {
        return Err("cargo metadata does not describe every workspace member".into());
    }
    units.sort_by(|a, b| a.name.cmp(&b.name));
    if units.windows(2).any(|pair| pair[0].id == pair[1].id) {
        return Err("cargo metadata has duplicate workspace package names".into());
    }
    let root = metadata.workspace_root.into_std_path_buf();
    let name = match units.as_slice() {
        [single] if single.manifest.parent() == Some(root.as_path()) => single.name.clone(),
        _ => root
            .file_name()
            .or_else(|| directory.file_name())
            .map_or_else(
                || "workspace".into(),
                |name| name.to_string_lossy().into_owned(),
            ),
    };
    Ok(Project {
        provider: "cargo".into(),
        root,
        name,
        units,
        workspace: Some(details),
    })
}

struct ResolvedPackage {
    name: String,
    version: String,
    source: String,
    file: Option<std::path::PathBuf>,
}

impl ResolvedPackage {
    fn new(files: &Files, package: &Package, directory: &Path) -> Self {
        Self {
            name: package.name.to_string(),
            version: package.version.to_string(),
            source: source(package.source.as_ref(), Some(directory)),
            file: package
                .targets
                .iter()
                .find(|target| target_kind(target.kind.first()) == TargetKind::Library)
                .map(|target| identity(files, target.src_path.as_std_path())),
        }
    }
}

/// Finds Cargo's checkout root so packages can share modules outside their manifest directory.
fn checkout_root(directory: &Path, checkouts: &Path) -> Option<PathBuf> {
    let mut relative = directory.strip_prefix(checkouts).ok()?.components();
    Some(checkouts.join(relative.next()?).join(relative.next()?))
}

/// Installs a graph only when it describes the same workspace as the first query.
pub(super) fn resolve(
    files: &Files,
    project: &mut Project,
    metadata: Metadata,
    checkouts: Option<&Path>,
) -> Result<(), String> {
    let resolved = metadata
        .resolve
        .as_ref()
        .ok_or("Cargo returned no dependency graph")?;
    let mut details = project.workspace.clone().expect("Cargo workspace details");
    let workspace = metadata.workspace_members.iter().collect::<BTreeSet<_>>();
    let mut members = BTreeMap::new();
    let mut packages = BTreeMap::new();
    for package in &metadata.packages {
        let manifest = package.manifest_path.as_std_path();
        let directory = identity(
            files,
            manifest
                .parent()
                .ok_or("package manifest has no directory")?,
        );
        let resolved_package = ResolvedPackage::new(files, package, &directory);
        if workspace.contains(&package.id) {
            members.insert(package.name.to_string(), (manifest, &package.id));
        } else {
            let source_root = checkouts
                .filter(|_| {
                    package
                        .source
                        .as_ref()
                        .is_some_and(|s| s.repr.starts_with("git+"))
                })
                .and_then(|checkouts| checkout_root(&directory, checkouts))
                .unwrap_or(directory);
            if let Some(file) = &resolved_package.file
                && !file.starts_with(&source_root)
            {
                details.linked_sources.insert(file.clone());
            }
            details
                .source_roots
                .entry(source_root)
                .or_insert_with(|| package.name.to_string());
        }
        packages.insert(&package.id, resolved_package);
    }
    if metadata.workspace_root.as_std_path() != project.root
        || members.len() != project.units.len()
        || project.units.iter().any(|unit| {
            members
                .get(&unit.id)
                .is_none_or(|(manifest, _)| *manifest != unit.manifest)
        })
    {
        return Err(
            "Workspace membership changed during dependency discovery; reload the project".into(),
        );
    }
    let nodes: BTreeMap<_, _> = resolved.nodes.iter().map(|node| (&node.id, node)).collect();
    for node in &resolved.nodes {
        let mut edges = Vec::new();
        for dep in &node.deps {
            let package = packages
                .get(&dep.pkg)
                .ok_or("Cargo omitted a dependency package")?;
            let child = nodes
                .get(&dep.pkg)
                .ok_or("Cargo omitted a dependency graph node")?;
            let mut features = child
                .features
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            features.sort();
            let name = if dep.name.is_empty() || package.name.replace('-', "_") == dep.name {
                package.name.clone()
            } else {
                format!("{} ({})", dep.name, package.name)
            };
            for edge in &dep.dep_kinds {
                edges.push(PackageDependency {
                    name: name.clone(),
                    version: package.version.clone(),
                    source: package.source.clone(),
                    features: features.clone(),
                    kind: kind(edge.kind, edge.target.as_ref()),
                    package: Some(dep.pkg.repr.clone()),
                    file: package.file.clone(),
                });
            }
        }
        edges.sort();
        details.graph.insert(node.id.repr.clone(), edges);
    }
    for (name, (_, id)) in members {
        let edges = details
            .graph
            .get(&id.repr)
            .ok_or("Cargo omitted a workspace graph node")?;
        let enabled = nodes[id].features.iter().map(ToString::to_string);
        (details.enabled_features).insert(name.clone(), enabled.collect());
        details.members.insert(name, edges.clone());
    }
    project.workspace = Some(details);
    Ok(())
}
