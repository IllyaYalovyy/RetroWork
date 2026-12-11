//! Optional language-specific source trees alongside the project's file groups.

use super::*;

const GROUP: &str = "source-trees";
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
}

/// Cargo or another provider's target identity and canonical crate source.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceTreeTarget {
    /// Stable identity of the owning package within the project.
    pub unit: String,
    /// Stable identity of the target within its package.
    pub target: String,
    /// Canonical path of the target's source.
    pub source: PathBuf,
}

/// Supplies source trees for the targets of one project provider.
pub type SourceTrees = Rc<dyn Fn(&Path, &SourceTreeTarget) -> Rc<TargetSourceTree>>;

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

    /// Returns the workspace and target identity of each requested library or binary.
    pub fn expanded_source_trees(&self, provider: &str) -> BTreeSet<(PathBuf, SourceTreeTarget)> {
        let state = self.state.borrow();
        std::iter::once(&state.active)
            .chain(state.others.values())
            .filter(|session| session.collapsed.contains(GROUP))
            .filter_map(|session| {
                let project = &session.current.as_ref()?.project;
                (project.provider == provider).then_some((session, project))
            })
            .flat_map(|(session, project)| {
                targets(project)
                    .filter(move |(unit, target, _)| {
                        session.collapsed.contains(&branch_id(unit, target))
                    })
                    .map(move |(unit, target, source)| {
                        (project.root.clone(), describe_target(unit, target, source))
                    })
            })
            .collect()
    }

    pub(super) fn source_tree_group(
        &self,
        project: &Project,
        session: &Session,
    ) -> Option<TreeNode> {
        let trees = self.source_trees.get(&project.provider)?;
        let mut targets = targets(project).peekable();
        targets.peek()?;
        let children = if session.collapsed.contains(GROUP) {
            targets
                .map(|(unit, target, source)| {
                    let id = branch_id(unit, target);
                    let children = if session.collapsed.contains(&id) {
                        let crate_target = describe_target(unit, target, source);
                        let tree = trees(&project.root, &crate_target);
                        tree.rows
                            .iter()
                            .cloned()
                            .map(|mut node| {
                                qualify(&mut node, &id);
                                node
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    folder(
                        RowKind::Target,
                        id,
                        format!("{} · {} {}", unit.name, target.kind.label(), target.name),
                        children,
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        Some(folder(
            RowKind::Folder,
            GROUP.into(),
            "Modules".into(),
            children,
        ))
    }

    pub(super) fn source_tree_scope(&self, project: &Project, local: &str) -> Option<Scope> {
        let trees = self.source_trees.get(&project.provider)?;
        if local == GROUP {
            return Some(Scope::Project);
        }
        let (branch, row) = branch_and_row(local)?;
        let (unit, target, source) = find_target(project, branch)?;
        if let Some(row) = row {
            let target = describe_target(unit, target, source);
            if !contains(&trees(&project.root, &target).rows, row) {
                return None;
            }
        }
        Some(Scope::Target {
            unit: unit.id.clone(),
            target: target.id.clone(),
        })
    }

    pub(super) fn source_tree_link(&self, project: &Project, local: &str) -> Option<SourceLink> {
        let trees = self.source_trees.get(&project.provider)?;
        let (branch, row) = branch_and_row(local)?;
        let row = row?;
        let (unit, target, source) = find_target(project, branch)?;
        let target = describe_target(unit, target, source);
        trees(&project.root, &target).links.get(row).cloned()
    }

    pub(super) fn selected_source_tree_link(&self) -> Option<SourceLink> {
        let state = self.state.borrow();
        let session = &state.active;
        let (_, local) = session.selected.as_deref()?.split_once('/')?;
        self.source_tree_link(&session.current.as_ref()?.project, local)
    }
}

fn describe_target(unit: &Unit, target: &Target, source: &Path) -> SourceTreeTarget {
    SourceTreeTarget {
        unit: unit.id.clone(),
        target: target.id.clone(),
        source: source.to_owned(),
    }
}

fn targets(project: &Project) -> impl Iterator<Item = (&Unit, &Target, &Path)> {
    project.units.iter().flat_map(|unit| {
        unit.targets.iter().filter_map(move |target| {
            matches!(target.kind, TargetKind::Library | TargetKind::Binary).then_some((
                unit,
                target,
                target.source.as_deref()?,
            ))
        })
    })
}

fn branch_id(unit: &Unit, target: &Target) -> String {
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

fn qualify(node: &mut TreeNode, branch: &str) {
    node.id = format!("{branch}/{}", node.id);
    for child in &mut node.children {
        qualify(child, branch);
    }
}

fn contains(nodes: &[TreeNode], row: &str) -> bool {
    nodes
        .iter()
        .any(|node| node.id == row || contains(&node.children, row))
}

pub(super) fn is_source_tree(local: &str) -> bool {
    local == GROUP || local.starts_with(PREFIX)
}

fn folder(kind: RowKind, id: String, label: String, children: Vec<TreeNode>) -> TreeNode {
    TreeNode {
        status: None,
        kind: Some(kind),
        id,
        label,
        is_folder: true,
        expanded: false,
        children,
    }
}
