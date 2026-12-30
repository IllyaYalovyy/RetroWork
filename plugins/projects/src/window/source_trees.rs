//! Optional language-specific source trees under a build target.

use super::*;
use crate::{Project, Scope, SourceTreeTarget, Target, Unit};

const PREFIX: &str = "source-trees/";

/// Opens a source location using the contributing language's position format.
pub type SourceLink = Rc<dyn Fn(&mut Shell)>;

/// A target's source rows and their navigation links, published together.
#[derive(Default)]
pub struct TargetSourceTree {
    /// Rows with identifiers unique within the target.
    pub rows: Vec<TreeNode>,
    /// Navigation links keyed by row identifier.
    pub links: BTreeMap<String, SourceLink>,
    /// Jumps to the module declaration, including for a module in a separate file.
    pub declarations: BTreeMap<String, SourceLink>,
    /// Source paths with diagnostics that belong to each row.
    pub files: BTreeMap<String, Vec<PathBuf>>,
    /// The file that holds each module's body, where it is known.
    pub sources: BTreeMap<String, PathBuf>,
    /// The file or folder that has the name of each module, unless the module is a
    /// part of another one's file. Both get another name together.
    pub names: BTreeMap<String, PathBuf>,
}

type TargetLookup<T> = Rc<dyn Fn(&Path, &SourceTreeTarget) -> T>;

/// Supplies module rows and diagnostic ownership for a project's build targets.
#[derive(Clone)]
pub struct SourceTrees {
    /// Module rows for an expanded target.
    pub tree: TargetLookup<Rc<TargetSourceTree>>,
    /// Diagnosed source paths that belong to a target, even when collapsed.
    pub diagnostic_paths: TargetLookup<Rc<[PathBuf]>>,
}

/// The identifier of the row of the module `name` below the row `above`. `place`
/// counts the modules with this name there.
pub fn module_id(above: &str, name: &str, place: &str) -> String {
    format!("{above}/{name}:{place}")
}

impl ProjectWorkspace {
    /// Adds a source-tree provider for a build tool. The registration lives
    /// as long as the contributing module.
    pub fn register_source_trees(
        &self,
        cx: &mut ActivationContext<'_>,
        provider: &str,
        trees: SourceTrees,
    ) -> Result<(), ActivationError> {
        self.source_trees.register(cx, provider, trees)
    }

    /// Lists the targets whose module rows are expanded, or all while the user
    /// looks for a row in Projects.
    pub fn expanded_source_trees(&self, provider: &str) -> BTreeSet<(PathBuf, SourceTreeTarget)> {
        let state = self.state.borrow();
        let all = state.search_in(false).is_some();
        std::iter::once(&state.active)
            .chain(state.others.values())
            .filter_map(|session| {
                let project = &session.current.as_ref()?.project;
                (project.provider == provider).then_some((session, project))
            })
            .flat_map(|(session, project)| {
                targets(project)
                    .filter(|(unit, target, _)| {
                        all || session.collapsed.contains(&target_node(&unit.id, target))
                    })
                    .map(|(unit, target, source)| {
                        (
                            project.root.clone(),
                            describe_target(project, unit, target, source),
                        )
                    })
            })
            .collect()
    }

    /// Calls `visit` with every target that has a source, in the open projects
    /// of this provider.
    pub fn visit_source_targets(
        &self,
        provider: &str,
        mut visit: impl FnMut(&Project, &Unit, SourceTreeTarget),
    ) {
        let state = self.state.borrow();
        for session in std::iter::once(&state.active).chain(state.others.values()) {
            let Some(current) = &session.current else {
                continue;
            };
            let project = &current.project;
            if project.provider == provider {
                for (unit, target, source) in targets(project) {
                    visit(
                        project,
                        unit,
                        describe_target(project, unit, target, source),
                    );
                }
            }
        }
    }

    /// Lists the paths whose targets are needed in each open project of this
    /// provider: diagnosed files, and the active one until Projects shows it.
    pub fn source_diagnostic_paths(
        &self,
        provider: &str,
        shell: &Shell,
    ) -> BTreeMap<PathBuf, Vec<PathBuf>> {
        let state = self.state.borrow();
        let open = views::TreeDiagnostics::open(shell);
        std::iter::once(&state.active)
            .chain(state.others.values())
            .filter_map(|session| {
                let project = &session.current.as_ref()?.project;
                if project.provider != provider {
                    return None;
                }
                let root = &project.root;
                let mut diagnostics = views::TreeDiagnostics::default();
                diagnostics.add_project(session);
                let paths: BTreeSet<_> = diagnostics
                    .paths()
                    .map(PathBuf::as_path)
                    .chain(
                        open.paths()
                            .map(PathBuf::as_path)
                            .chain(state.follow.unplaced())
                            .filter(|path| {
                                path.starts_with(root)
                                    || shell.dependency_workspace(path) == Some(root.as_path())
                            }),
                    )
                    .map(Path::to_owned)
                    .collect();
                (!paths.is_empty()).then(|| (root.clone(), paths.into_iter().collect()))
            })
            .collect()
    }

    /// Places module rows below the provider's existing target row.
    pub(super) fn target_modules(
        &self,
        project: &Project,
        session: &Session,
        unit: &Unit,
        target: &Target,
        row: &mut TreeNode,
        diagnostics: &views::TreeDiagnostics,
    ) {
        let Some(source) = target.source.as_deref() else {
            return;
        };
        let source_severity = diagnostics.at(source, false);
        let trees = self.source_trees.get(&project.provider);
        let Some(trees) = trees.filter(|trees| trees.call(|_| ()).is_ok()) else {
            views::badge(row, source_severity);
            if project
                .workspace
                .as_ref()
                .is_some_and(|ws| !ws.package_ids.is_empty())
            {
                row.is_folder = true;
                row.children.push(TreeNode::leaf(
                    format!("{}/status", branch_id(unit, target)),
                    "Analysis unavailable",
                ));
            }
            return;
        };
        row.is_folder = true;
        let expanded =
            session.collapsed.contains(&row.id) || self.state.borrow().search_in(false).is_some();
        if !expanded && diagnostics.is_empty() {
            return;
        }
        let target_key = describe_target(project, unit, target, source);
        let paths = diagnosed(&trees, project, &target_key);
        let severity = source_severity
            .into_iter()
            .chain(paths.iter().filter_map(|path| diagnostics.at(path, false)))
            .min();
        views::badge(row, severity);
        if expanded {
            let tree = tree_of(&trees, project, &target_key);
            let branch = branch_id(unit, target);
            row.children = tree.rows.clone();
            for child in &mut row.children {
                qualify(child, &branch, &tree.files, diagnostics);
            }
        }
    }

    pub(super) fn source_tree_scope(&self, project: &Project, local: &str) -> Option<Scope> {
        let trees = self.source_trees.get(&project.provider)?;
        let (branch, row) = branch_and_row(local)?;
        let (unit, target, source) = find_target(project, branch)?;
        if let Some(row) = row {
            let target = describe_target(project, unit, target, source);
            if !contains(&tree_of(&trees, project, &target).rows, row) {
                return None;
            }
        }
        Some(Scope::Target {
            unit: unit.id.clone(),
            target: target.id.clone(),
        })
    }

    pub(super) fn source_tree_link(
        &self,
        project: &Project,
        local: &str,
        declaration: bool,
    ) -> Option<SourceLink> {
        let (tree, row) = self.module_row(project, local)?;
        let links = if declaration {
            &tree.declarations
        } else {
            &tree.links
        };
        let open = links.get(row).cloned()?;
        let trees = self.source_trees.get(&project.provider)?;
        Some(Rc::new(move |shell| {
            let _ = trees.call(|_| open(shell));
        }))
    }

    pub(super) fn selected_source_tree_link(&self, declaration: bool) -> Option<SourceLink> {
        let state = self.state.borrow();
        let (session, local) = state.highlighted_item()?;
        self.source_tree_link(&session.current.as_ref()?.project, local, declaration)
    }

    /// The file that holds the body of the module at row `local`.
    pub(super) fn module_file(&self, project: &Project, local: &str) -> Option<PathBuf> {
        let (tree, row) = self.module_row(project, local)?;
        tree.sources.get(row).cloned()
    }

    /// The file or folder that has the name of the module at row `local`.
    pub(super) fn module_name_file(&self, project: &Project, local: &str) -> Option<PathBuf> {
        let (tree, row) = self.module_row(project, local)?;
        tree.names.get(row).cloned()
    }

    /// The rows of the modules that get the name of `destination` when `source`
    /// moves there, each with the id that it has then.
    pub(super) fn moved_modules(
        &self,
        project: &Project,
        source: &Path,
        destination: &Path,
    ) -> Vec<(String, String)> {
        let (Some(trees), Some(name)) = (
            self.source_trees.get(&project.provider),
            destination.file_stem().and_then(|name| name.to_str()),
        ) else {
            return Vec::new();
        };
        let mut moved = Vec::new();
        for (unit, target, file) in targets(project) {
            let tree = tree_of(
                &trees,
                project,
                &describe_target(project, unit, target, file),
            );
            let rows = tree.names.iter().filter(|(_, path)| *path == source);
            moved.extend(rows.filter_map(|(row, _)| {
                let row = format!("{}/{row}", branch_id(unit, target));
                let (above, old) = row.rsplit_once('/')?;
                let (_, place) = old.rsplit_once(':')?;
                let new = module_id(above, name, place);
                Some((row, new))
            }));
        }
        moved
    }

    /// The tree with the module at row `local`, and the row's id in it.
    fn module_row<'a>(
        &self,
        project: &Project,
        local: &'a str,
    ) -> Option<(Rc<TargetSourceTree>, &'a str)> {
        let trees = self.source_trees.get(&project.provider)?;
        let (branch, row) = branch_and_row(local)?;
        let (unit, target, source) = find_target(project, branch)?;
        let target = describe_target(project, unit, target, source);
        Some((tree_of(&trees, project, &target), row?))
    }
}

/// The module rows of a target. There are none if the module that has them fails.
pub(super) fn tree_of(
    trees: &Contributed<SourceTrees>,
    project: &Project,
    target: &SourceTreeTarget,
) -> Rc<TargetSourceTree> {
    (trees.call(|it| (it.tree)(&project.root, target))).unwrap_or_default()
}

/// The diagnosed source paths of a target. There are none if the module that has them fails.
pub(super) fn diagnosed(
    trees: &Contributed<SourceTrees>,
    project: &Project,
    target: &SourceTreeTarget,
) -> Rc<[PathBuf]> {
    (trees.call(|it| (it.diagnostic_paths)(&project.root, target))).unwrap_or_default()
}

pub(super) fn describe_target(
    project: &Project,
    unit: &Unit,
    target: &Target,
    source: &Path,
) -> SourceTreeTarget {
    SourceTreeTarget {
        unit: unit.id.clone(),
        package_id: project
            .workspace
            .as_ref()
            .and_then(|ws| ws.package_ids.get(&unit.id))
            .cloned(),
        target: target.id.clone(),
        source: source.to_owned(),
    }
}

pub(super) fn targets(project: &Project) -> impl Iterator<Item = (&Unit, &Target, &Path)> {
    project.units.iter().flat_map(|unit| {
        unit.targets
            .iter()
            .filter_map(move |target| Some((unit, target, target.source.as_deref()?)))
    })
}

pub(super) fn branch_id(unit: &Unit, target: &Target) -> String {
    format!(
        "{PREFIX}{}",
        target_node(&unit.id, target)
            .replace('%', "%25")
            .replace('/', "%2F")
    )
}

fn branch_and_row(local: &str) -> Option<(&str, Option<&str>)> {
    let tail = local.strip_prefix(PREFIX)?;
    let branch = tail.split('/').next()?;
    let length = PREFIX.len() + branch.len();
    Some((&local[..length], local.get(length + 1..)))
}

fn find_target<'a>(project: &'a Project, branch: &str) -> Option<(&'a Unit, &'a Target, &'a Path)> {
    targets(project).find(|(unit, target, _)| branch_id(unit, target) == branch)
}

fn qualify(
    node: &mut TreeNode,
    branch: &str,
    files: &BTreeMap<String, Vec<PathBuf>>,
    diagnostics: &views::TreeDiagnostics,
) -> Option<Severity> {
    let mut severity = files.get(&node.id).and_then(|paths| {
        paths
            .iter()
            .filter_map(|path| diagnostics.at(path, false))
            .min()
    });
    node.id = format!("{branch}/{}", node.id);
    for child in &mut node.children {
        severity = severity
            .into_iter()
            .chain(qualify(child, branch, files, diagnostics))
            .min();
    }
    views::badge(node, severity);
    severity
}

fn contains(nodes: &[TreeNode], row: &str) -> bool {
    nodes
        .iter()
        .any(|node| node.id == row || contains(&node.children, row))
}

pub(super) fn is_source_tree(local: &str) -> bool {
    local.starts_with(PREFIX)
}
