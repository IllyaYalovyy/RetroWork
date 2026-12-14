//! Project tree rows for workspace packages, build targets and dependencies.

use super::*;
use crate::model::{PackageDependency, WorkspaceDetails};

const MAX_DEPENDENCY_DEPTH: usize = 32;
const MAX_DEPENDENCY_ROWS: usize = 2048;
const DEPENDENCIES_PER_PAGE: usize = 32;

/// A dependency list opened without its ancestors' rows.
pub(super) struct Page {
    branch: String,
    start: usize,
}

pub(super) fn units(
    project: &Project,
    collapsed: &BTreeSet<String>,
    mut target_row: impl FnMut(&Unit, &Target, &mut TreeNode),
    mut package_row: impl FnMut(&Unit, &mut TreeNode),
) -> Vec<TreeNode> {
    let mut remaining = MAX_DEPENDENCY_ROWS;
    project
        .units
        .iter()
        .map(|unit| {
            let mut children = unit.targets.iter().map(|target| {
                let mut row = TreeNode {
                    status: None,
                    kind: Some(RowKind::Target),
                    id: target_node(&unit.id, target),
                    label: format!("{} {}", target.kind.label(), target.name),
                    is_folder: false,
                    expanded: false,
                    children: vec![],
                };
                target_row(unit, target, &mut row);
                row
            });
            let mut rows = Vec::new();
            let mut label = unit.name.clone();
            if let Some(workspace) = &project.workspace {
                if workspace.default_members.contains(&unit.id) {
                    label.push_str(" (default member)");
                } else {
                    label.push_str(" (workspace member)");
                }
                let mut targets = unit.targets.iter().map(|target| &target.kind).peekable();
                while let Some(kind) = targets.next() {
                    let mut group = vec![children.next().expect("one row per target")];
                    while targets.next_if_eq(&kind).is_some() {
                        group.extend(children.next());
                    }
                    if group.len() == 1 {
                        rows.append(&mut group);
                    } else {
                        rows.push(folder(
                            format!("package:{}/{}", unit.id, kind.label()),
                            group_name(kind).into(),
                            true,
                            group,
                        ));
                    }
                }
                let id = format!("package:{}/dependencies", unit.id);
                let nodes = if collapsed.contains(&id) {
                    Rows {
                        workspace,
                        expanded: collapsed,
                        remaining: &mut remaining,
                    }
                    .list(
                        &id,
                        &workspace.members[&unit.id],
                        0,
                        0,
                        &mut Vec::new(),
                    )
                } else {
                    Vec::new()
                };
                let title = if workspace.warning.is_some() {
                    "Dependencies (declared)"
                } else {
                    "Dependencies"
                };
                rows.push(folder(id, title.into(), false, nodes));
            } else {
                rows.extend(children);
            }
            let mut row = TreeNode {
                status: None,
                kind: Some(RowKind::Package),
                ..folder(unit_node(&unit.id), label, true, rows)
            };
            package_row(unit, &mut row);
            row
        })
        .collect()
}

fn group_name(kind: &TargetKind) -> &str {
    match kind {
        TargetKind::Library => "Libraries",
        TargetKind::Binary => "Binaries",
        TargetKind::Test => "Tests",
        TargetKind::Example => "Examples",
        TargetKind::Benchmark => "Benchmarks",
        TargetKind::BuildScript => "Build Scripts",
        TargetKind::Other(name) => name,
    }
}

fn folder(id: String, label: String, expanded: bool, children: Vec<TreeNode>) -> TreeNode {
    TreeNode {
        status: None,
        kind: Some(RowKind::Folder),
        id,
        label,
        is_folder: true,
        expanded,
        children,
    }
}

/// Gets the owning unit of a target group or dependency row.
pub(super) fn unit_for_node(id: &str) -> Option<&str> {
    id.strip_prefix("package:")?
        .split_once('/')
        .map(|(unit, _)| unit)
}

/// Dependencies start collapsed, like the project tree's filesystem directories.
pub(super) fn starts_collapsed(id: &str) -> bool {
    id.starts_with("package:") && id.contains("/dependencies")
}

/// Builds visible edges within a single rendering budget.
struct Rows<'a, 'b> {
    workspace: &'a WorkspaceDetails,
    expanded: &'b BTreeSet<String>,
    remaining: &'b mut usize,
}

impl<'a> Rows<'a, '_> {
    /// Emits a continuation whenever some edges are outside the current view.
    fn list(
        &mut self,
        prefix: &str,
        dependencies: &'a [PackageDependency],
        start: usize,
        depth: usize,
        ancestors: &mut Vec<&'a str>,
    ) -> Vec<TreeNode> {
        let mut rows = Vec::new();
        for (index, edge) in dependencies.iter().enumerate().skip(start) {
            if *self.remaining == 0
                || depth == MAX_DEPENDENCY_DEPTH
                || index - start == DEPENDENCIES_PER_PAGE
            {
                rows.push(link(format!("{prefix}/page:{index}"), "More dependencies…"));
                break;
            }
            *self.remaining -= 1;
            let id = format!("{prefix}/{index}");
            let next = edge
                .package
                .as_deref()
                .filter(|package| !ancestors.contains(package))
                .and_then(|package| {
                    self.workspace
                        .graph
                        .get(package)
                        .map(|edges| (package, edges))
                })
                .filter(|(_, deps)| !deps.is_empty());
            let features = if edge.features.is_empty() {
                "none".into()
            } else {
                edge.features.join(", ")
            };
            let (kind, location) = edge.source.split_once(' ').unwrap_or((&edge.source, ""));
            let mut label = format!(
                "{} {} · {} · {kind} · features: {features}",
                edge.name, edge.version, edge.kind
            );
            if !location.is_empty() {
                label.push_str(" · ");
                label.push_str(location);
            }
            let mut children = Vec::new();
            if let Some((package, deps)) = next
                && self.expanded.contains(&id)
            {
                if edge.file.is_some() {
                    children.push(link(format!("{id}/source"), "Open Source"));
                }
                ancestors.push(package);
                children.extend(self.list(&id, deps, 0, depth + 1, ancestors));
                ancestors.pop();
            }
            rows.push(TreeNode {
                status: None,
                kind: Some(RowKind::Package),
                id,
                label,
                is_folder: next.is_some(),
                expanded: false,
                children,
            });
        }
        rows
    }
}

fn link(id: String, label: &str) -> TreeNode {
    TreeNode {
        status: None,
        kind: None,
        id,
        label: label.into(),
        is_folder: false,
        expanded: false,
        children: vec![],
    }
}

/// Finds a branch's edges and its package ancestors for cycle detection.
fn branch<'a>(
    workspace: &'a WorkspaceDetails,
    id: &str,
) -> Option<(&'a [PackageDependency], Vec<&'a str>)> {
    let (unit, tail) = id.strip_prefix("package:")?.split_once("/dependencies")?;
    let mut edges = workspace.members.get(unit)?;
    let mut ancestors = Vec::new();
    if !tail.is_empty() {
        for index in tail.strip_prefix('/')?.split('/') {
            let edge = edges.get(index.parse::<usize>().ok()?)?;
            let package = edge.package.as_deref()?;
            ancestors.push(package);
            edges = workspace.graph.get(package)?;
        }
    }
    Some((edges, ancestors))
}

impl Page {
    /// Parses an item that opens a list at the specified edge.
    pub(super) fn from_node(project: &Project, id: &str) -> Option<Self> {
        let (id, start) = id.rsplit_once("/page:")?;
        let start = start.parse().ok()?;
        let (edges, _) = branch(project.workspace.as_ref()?, id)?;
        (start < edges.len()).then(|| Self {
            branch: id.into(),
            start,
        })
    }

    /// Renders a bounded list independently of other expanded packages.
    pub(super) fn rows(
        &self,
        project: &Project,
        expanded: &BTreeSet<String>,
    ) -> Option<Vec<TreeNode>> {
        let workspace = project.workspace.as_ref()?;
        let (edges, mut ancestors) = branch(workspace, &self.branch)?;
        let mut rows = vec![link(
            format!("{}/back", self.branch),
            "Back to Workspace Packages",
        )];
        if self.start > 0 {
            let previous = self.start.saturating_sub(DEPENDENCIES_PER_PAGE);
            rows.push(link(
                format!("{}/page:{previous}", self.branch),
                "Previous dependencies",
            ));
        }
        let mut remaining = MAX_DEPENDENCY_ROWS;
        rows.extend(
            Rows {
                workspace,
                expanded,
                remaining: &mut remaining,
            }
            .list(&self.branch, edges, self.start, 0, &mut ancestors),
        );
        Some(rows)
    }
}

/// Finds a dependency by following the indexes in its tree row, without walking unrelated branches.
pub(super) fn dependency<'a>(project: &'a Project, id: &str) -> Option<&'a PackageDependency> {
    let (unit, parts) = id.strip_prefix("package:")?.split_once("/dependencies/")?;
    let workspace = project.workspace.as_ref()?;
    let mut parts = parts.split('/').peekable();
    let mut edges = workspace.members.get(unit)?;
    while let Some(index) = parts.next() {
        let edge = edges.get(index.parse::<usize>().ok()?)?;
        match parts.peek() {
            None | Some(&"source") => return Some(edge),
            _ => edges = workspace.graph.get(edge.package.as_ref()?)?,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edge(index: usize) -> PackageDependency {
        let name = format!("dependency-{index}");
        PackageDependency {
            package: Some(name.clone()),
            name,
            version: "1.0.0".into(),
            source: "registry".into(),
            features: vec![],
            kind: "normal".into(),
            file: None,
        }
    }

    fn project(workspace: WorkspaceDetails) -> Project {
        Project {
            provider: "test".into(),
            name: "workspace".into(),
            root: "/workspace".into(),
            units: vec![],
            workspace: Some(workspace),
        }
    }

    const BRANCH: &str = "package:app/dependencies";

    #[test]
    fn an_exhausted_tree_still_offers_a_later_packages_direct_edges() {
        let workspace = WorkspaceDetails {
            members: [("app".into(), vec![edge(0)])].into(),
            ..WorkspaceDetails::default()
        };
        let project = project(workspace);
        let workspace = project.workspace.as_ref().unwrap();
        let expanded = BTreeSet::new();
        let rows = Rows {
            workspace,
            expanded: &expanded,
            remaining: &mut 0,
        }
        .list(BRANCH, &workspace.members["app"], 0, 0, &mut Vec::new());
        let page = Page::from_node(&project, &rows[0].id).unwrap();
        let next = page.rows(&project, &expanded).unwrap();
        assert!(
            next.iter()
                .any(|row| row.label.starts_with("dependency-0 "))
        );
    }

    #[test]
    fn a_deep_acyclic_chain_continues_in_a_new_page() {
        let mut workspace = WorkspaceDetails {
            members: [("app".into(), vec![edge(0)])].into(),
            ..WorkspaceDetails::default()
        };
        let mut expanded = BTreeSet::new();
        let mut prefix = BRANCH.to_owned();
        for index in 0..MAX_DEPENDENCY_DEPTH {
            workspace
                .graph
                .insert(edge(index).name, vec![edge(index + 1)]);
            prefix.push_str("/0");
            expanded.insert(prefix.clone());
        }
        let project = project(workspace);
        let workspace = project.workspace.as_ref().unwrap();
        let mut remaining = MAX_DEPENDENCY_ROWS;
        let tree = Rows {
            workspace,
            expanded: &expanded,
            remaining: &mut remaining,
        }
        .list(BRANCH, &workspace.members["app"], 0, 0, &mut Vec::new());
        let mut rows = tree.as_slice();
        for _ in 0..MAX_DEPENDENCY_DEPTH {
            rows = &rows[0].children;
        }
        let page = Page::from_node(&project, &rows[0].id).unwrap();
        let next = page.rows(&project, &expanded).unwrap();
        assert!(next.iter().any(|row| row.id == format!("{prefix}/0")));
    }
}
