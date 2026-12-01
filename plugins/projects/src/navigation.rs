//! Logical roots and bounded, lazy file enumeration.

use super::*;
use config::{Group, LogicalRoot, ProjectConfig};

/// Cached navigation for one project; directories are read only when expanded.
#[derive(Default)]
pub(super) struct Navigation {
    pub(super) roots: Vec<TreeNode>,
    /// Logical mappings from the last configuration that loaded successfully.
    pub(super) logical_roots: Arc<[LogicalRoot]>,
    /// Roots, relative to the project, that the project declares as generated.
    pub(super) generated: Vec<PathBuf>,
    paths: BTreeMap<String, PathBuf>,
    loaded: BTreeSet<String>,
    pending: BTreeSet<String>,
    pub(super) revision: u64,
    epoch: u64,
}
impl Navigation {
    /// Builds logical roots from explicit mappings or common build-project conventions.
    pub(super) fn new(
        project: &Project,
        config: &ProjectConfig,
        suggested: Vec<LogicalRoot>,
    ) -> Self {
        let roots = if config.roots.is_empty() {
            suggested
        } else {
            config.roots.clone()
        };
        Self::from_roots(&project.root, roots.into())
    }

    /// Builds a fresh tree from saved mappings and the current filesystem.
    pub(super) fn from_roots(directory: &Path, roots: Arc<[LogicalRoot]>) -> Self {
        let mut navigation = Self {
            generated: roots
                .iter()
                .filter(|root| root.group == Group::Generated)
                .map(|root| root.path.clone())
                .collect(),
            ..Self::default()
        };
        let mut groups = BTreeMap::<Group, Vec<TreeNode>>::new();
        for root in roots.iter() {
            let path = directory.join(&root.path);
            let Ok(canonical) = path.canonicalize() else {
                continue;
            };
            if !canonical.starts_with(directory) {
                continue;
            }
            let id = format!("file:{}", root.path.display());
            if navigation
                .paths
                .insert(id.clone(), canonical.clone())
                .is_some()
            {
                continue;
            }
            groups.entry(root.group).or_default().push(TreeNode {
                id,
                label: root.path.display().to_string(),
                is_folder: canonical.is_dir(),
                expanded: false,
                children: vec![],
            });
        }
        navigation.roots = groups
            .into_iter()
            .map(|(group, children)| TreeNode {
                id: format!("group:{}", group.title()),
                label: group.title().into(),
                children,
                is_folder: true,
                expanded: true,
            })
            .collect();
        navigation.logical_roots = roots;
        navigation
    }
    pub(super) fn contains(&self, id: &str) -> bool {
        self.paths.contains_key(id)
            || self.roots.iter().any(|node| node.id == id)
            || id == "targets"
    }
    /// The path of node `id` when it is a file shown in the tree, not a folder.
    pub(super) fn leaf(&self, id: &str) -> Option<PathBuf> {
        fn find<'a>(nodes: &'a [TreeNode], id: &str) -> Option<&'a TreeNode> {
            (nodes.iter()).find_map(|node| {
                if node.id == id {
                    Some(node)
                } else {
                    find(&node.children, id)
                }
            })
        }
        let node = find(&self.roots, id).filter(|node| !node.is_folder)?;
        self.paths.get(&node.id).cloned()
    }
    /// Reads only the directories previously opened or awaiting their first read.
    pub(super) fn reread(&mut self, root: &Path, previous: &BTreeSet<String>) {
        for id in previous {
            if self.paths.len() >= 20_000 {
                break;
            }
            if let Some(path) = self.paths.get(id)
                && let Ok(children) = read_children(root, path)
            {
                self.install_children(id, children);
            }
        }
    }

    pub(super) fn read_directories(&self) -> BTreeSet<String> {
        self.loaded.union(&self.pending).cloned().collect()
    }

    pub(super) fn replace(&mut self, mut next: Self) {
        next.epoch = self.epoch + 1;
        next.revision = self.revision;
        *self = next;
    }

    fn install_children(&mut self, id: &str, children: Vec<(TreeNode, PathBuf)>) {
        let nodes: Vec<_> = children
            .into_iter()
            .map(|(node, path)| {
                self.paths.insert(node.id.clone(), path);
                node
            })
            .collect();
        Self::insert_children(&mut self.roots, id, &nodes);
        self.loaded.insert(id.to_owned());
    }

    fn insert_children(nodes: &mut [TreeNode], id: &str, children: &[TreeNode]) {
        for node in nodes {
            if node.id == id {
                node.children = children.to_vec();
                return;
            }
            Self::insert_children(&mut node.children, id, children);
        }
    }
}
impl ProjectWorkspace {
    /// Starts at most one read per directory and routes its result to its owning project.
    pub(super) fn expand(&self, id: &str, cx: &mut CommandContext<'_>) {
        let (project_id, root, path, epoch) = {
            let mut state = self.state.borrow_mut();
            let session = &mut state.active;
            if session.navigation.pending.len() >= 4 || session.navigation.paths.len() >= 20_000 {
                cx.shell.set_status(
                    "Project navigation limit reached; finish pending reads or reopen the project",
                );
                return;
            }
            if session.navigation.loaded.contains(id)
                || !session.navigation.pending.insert(id.into())
            {
                return;
            }
            let Some(path) = session.navigation.paths.get(id).cloned() else {
                session.navigation.pending.remove(id);
                return;
            };
            session.navigation.revision += 1;
            (
                session.id,
                session.current.as_ref().unwrap().project.root.clone(),
                path,
                session.navigation.epoch,
            )
        };
        let id = id.to_owned();
        let inbox = cx.services.inbox();
        let failed_id = id.clone();
        let spawned = std::thread::Builder::new()
            .name("project-files".into())
            .spawn(move || {
                let result = read_children(&root, &path);
                let _ = inbox.post_blocking(Box::new(move |cx| {
                    let Some(workspace) = cx.services.get::<ProjectWorkspace>() else {
                        return;
                    };
                    let mut state = workspace.state.borrow_mut();
                    let session = if state.active.id == project_id {
                        &mut state.active
                    } else {
                        let Some(session) = state.others.get_mut(&project_id) else {
                            return;
                        };
                        session
                    };
                    if session.navigation.epoch == epoch {
                        session.navigation.pending.remove(&id);
                        match result {
                            Ok(children) => session.navigation.install_children(&id, children),
                            Err(error) => cx.shell.set_status(error),
                        }
                    }
                }));
            });
        if let Err(error) = spawned {
            self.state
                .borrow_mut()
                .active
                .navigation
                .pending
                .remove(&failed_id);
            cx.shell.set_status(error.to_string());
        }
    }
}

fn read_children(root: &Path, path: &Path) -> Result<Vec<(TreeNode, PathBuf)>, String> {
    let mut children = Vec::new();
    for (index, entry) in std::fs::read_dir(path)
        .map_err(|e| e.to_string())?
        .enumerate()
    {
        if index == 2000 {
            return Err("directory exceeds the 2000-entry navigation limit".into());
        }
        let entry = entry.map_err(|e| e.to_string())?;
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        let relative = path.strip_prefix(root).map_err(|e| e.to_string())?;
        let node = TreeNode {
            id: format!("file:{}", relative.display()),
            label: entry.file_name().to_string_lossy().into(),
            children: vec![],
            is_folder: kind.is_dir(),
            expanded: false,
        };
        children.push((node, path));
    }
    children.sort_by(|a, b| (!a.0.is_folder, &a.0.label).cmp(&(!b.0.is_folder, &b.0.label)));
    Ok(children)
}
