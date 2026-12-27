//! Logical roots and bounded, lazy file enumeration.

use super::*;
use config::{Group, LogicalRoot, ProjectConfig};
use retrowork_platform::{document_file, nodes_to};
use std::{borrow::Cow, ffi::OsString, fmt::Write as _, os::unix::ffi::OsStringExt as _};

const FILE_ID: &str = "file:";
const FILE_BYTES_ID: &str = "file-bytes:";
const DISK_PREFIX: &str = "files/";
/// Most files and folders that a tree has rows for.
const MOST_PATHS: usize = 20_000;
pub(super) const DISK_ROOT: &str = "files/file:.";

pub(super) fn is_disk_id(id: &str) -> bool {
    id.starts_with(DISK_PREFIX)
}

pub(super) fn disk_id(path: &Path) -> String {
    format!("{DISK_PREFIX}{}", file_id(path))
}

/// Older Cargo sessions saved physical file selections with Projects row IDs.
pub(super) fn restored_id<'a>(project: &Project, selected: &'a str) -> Cow<'a, str> {
    if project
        .workspace
        .as_ref()
        .is_some_and(|ws| !ws.package_ids.is_empty())
        && !is_disk_id(selected)
        && let Some(path) = file_id_path(selected)
    {
        return Cow::Owned(disk_id(&path));
    }
    Cow::Borrowed(selected)
}

/// Identifies a relative path without folding raw filename bytes into display text.
pub(super) fn file_id(path: &Path) -> String {
    if let Some(path) = path.to_str() {
        return format!("{FILE_ID}{path}");
    }
    let mut id = String::from(FILE_BYTES_ID);
    for byte in path.as_os_str().as_encoded_bytes() {
        write!(&mut id, "{byte:02x}").expect("writing to a string cannot fail");
    }
    id
}

/// The key of the row `id` of the project at `root` after `source` has moved to
/// `destination`. `None` if its path stays the same.
pub(super) fn moved_id(id: &str, root: &Path, source: &Path, destination: &Path) -> Option<String> {
    let path = root.join(file_id_path(id)?);
    let path = document_file::moved_path(&path, source, destination)?;
    let path = path.strip_prefix(root).ok()?;
    Some(if is_disk_id(id) {
        disk_id(path)
    } else {
        file_id(path)
    })
}

/// Whether the row represents a path, whose children are loaded on expansion.
pub(super) fn is_file_id(id: &str) -> bool {
    let id = id.strip_prefix(DISK_PREFIX).unwrap_or(id);
    id.starts_with(FILE_ID) || id.starts_with(FILE_BYTES_ID)
}

/// Recovers a relative path from a saved row key.
pub(super) fn file_id_path(id: &str) -> Option<Cow<'_, Path>> {
    let id = id.strip_prefix(DISK_PREFIX).unwrap_or(id);
    if let Some(path) = id.strip_prefix(FILE_ID) {
        return Some(Cow::Borrowed(Path::new(path)));
    }
    let (pairs, rest) = id.strip_prefix(FILE_BYTES_ID)?.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let bytes = pairs
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect::<Option<Vec<_>>>()?;
    Some(Cow::Owned(PathBuf::from(OsString::from_vec(bytes))))
}

/// Cached navigation for one project; directories are read only when expanded.
#[derive(Default)]
pub(super) struct Navigation {
    pub(super) roots: Vec<TreeNode>,
    pub(super) files: Vec<TreeNode>,
    /// Logical mappings from the last configuration that loaded successfully.
    pub(super) logical_roots: Arc<[LogicalRoot]>,
    /// Roots, relative to the project, that the project declares as generated.
    pub(super) generated: Vec<PathBuf>,
    paths: BTreeMap<String, PathBuf>,
    loaded: BTreeSet<String>,
    pending: BTreeSet<String>,
    pub(super) revision: u64,
    epoch: u64,
    listing: Option<Listing>,
}

/// What the user types to find a row in one of the trees.
pub(super) struct Search {
    /// Whether they look in Files and not in Projects.
    pub(super) files: bool,
    pub(super) typed: String,
    generation: u64,
}

/// The rows of one of the trees with every folder read, as long as the user
/// looks for a row in it.
struct Listing {
    files: bool,
    rows: Vec<TreeNode>,
}

/// What a listing is read from.
struct Folders {
    root: PathBuf,
    /// Where the outermost folders are. The others are below the root.
    outermost: BTreeMap<String, PathBuf>,
    generated: Vec<PathBuf>,
    /// Folders that stay closed, such as those that Git ignores, unless they are
    /// among the `opened` ones.
    skipped: BTreeSet<PathBuf>,
    opened: BTreeSet<String>,
}

impl Folders {
    /// Reads the folders below `rows`, the nearest ones first. Returns why some
    /// could not be read.
    fn list(&self, rows: &mut [TreeNode]) -> Result<(), String> {
        fn folders(rows: &mut [TreeNode]) -> impl Iterator<Item = &mut TreeNode> {
            rows.iter_mut().filter(|row| row.is_folder)
        }
        let mut result = Ok(());
        let mut count = 0;
        let mut level: Vec<_> = folders(rows).map(|row| (row, false)).collect();
        while !level.is_empty() {
            let mut next = Vec::new();
            for (row, mut is_skipped) in level {
                let outermost = self.outermost.get(&row.id).cloned();
                let path = outermost.or_else(|| Some(self.root.join(file_id_path(&row.id)?)));
                if let Some(path) = path {
                    is_skipped |= self.skipped.contains(&path);
                    if is_skipped && !self.opened.contains(&row.id) {
                        continue;
                    }
                    if count >= MOST_PATHS {
                        return Err(format!("the project has more than {MOST_PATHS} files"));
                    }
                    match read_children(&self.root, &path, is_disk_id(&row.id)) {
                        Ok(children) => {
                            count += children.len();
                            let nodes = children.into_iter().map(|(node, _)| node);
                            row.children = of_folder(row.kind, nodes, &self.generated);
                        }
                        Err(error) => result = Err(format!("{}: {error}", path.display())),
                    }
                }
                next.extend(folders(&mut row.children).map(|child| (child, is_skipped)));
            }
            level = next;
        }
        result
    }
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
            let id = file_id(&root.path);
            let is_folder = canonical.is_dir();
            if navigation
                .paths
                .insert(id.clone(), canonical.clone())
                .is_some()
            {
                continue;
            }
            let generated = under_generated_root(&navigation.generated, &root.path);
            groups.entry(root.group).or_default().push(TreeNode {
                kind: Some(path_kind(is_folder, generated)),
                is_folder,
                ..TreeNode::leaf(id, root.path.display().to_string())
            });
        }
        navigation.roots = groups
            .into_iter()
            .map(|(group, children)| {
                TreeNode::folder(
                    format!("group:{}", group.title()),
                    group.title(),
                    true,
                    children,
                )
                .of_kind(path_kind(true, group == Group::Generated))
            })
            .collect();
        navigation.logical_roots = roots;
        navigation.files.push(
            TreeNode::folder(
                DISK_ROOT,
                directory
                    .file_name()
                    .unwrap_or(directory.as_os_str())
                    .to_string_lossy(),
                true,
                Vec::new(),
            )
            .of_kind(RowKind::Folder),
        );
        navigation
            .paths
            .insert(DISK_ROOT.into(), directory.to_owned());
        navigation.reread(directory, &BTreeSet::from([DISK_ROOT.to_owned()]));
        navigation
    }
    /// The rows of Files or of the mapped folders. While the user looks for one,
    /// they are all there.
    pub(super) fn rows(&self, files: bool) -> &[TreeNode] {
        match &self.listing {
            Some(listing) if listing.files == files => &listing.rows,
            _ if files => &self.files,
            _ => &self.roots,
        }
    }

    pub(super) fn is_listed(&self) -> bool {
        self.listing.is_some()
    }

    /// Takes over the folders that lead to the row `id` when so far only the
    /// search for rows has read them.
    fn reach(&mut self, root: &Path, id: &str) {
        let Some(listing) = self.listing.take() else {
            return;
        };
        for folder in nodes_to(&listing.rows, id) {
            // One without rows was perhaps left out.
            if folder.children.is_empty()
                || self.loaded.contains(&folder.id)
                || !self.paths.contains_key(&folder.id)
            {
                continue;
            }
            let children = (folder.children.iter()).filter_map(|child| {
                let path = root.join(file_id_path(&child.id)?);
                let child = TreeNode {
                    kind: child.kind,
                    is_folder: child.is_folder,
                    ..TreeNode::leaf(child.id.clone(), child.label.clone())
                };
                Some((child, path))
            });
            self.pending.remove(&folder.id);
            self.install_children(&folder.id, children.collect());
        }
        self.listing = Some(listing);
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.paths.contains_key(id)
            || self.roots.iter().any(|node| node.id == id)
            || id == "targets"
    }
    /// The path of node `id` when it is a file shown in the tree, not a folder.
    pub(super) fn leaf(&self, id: &str) -> Option<PathBuf> {
        let node = self.row(id).filter(|node| !node.is_folder)?;
        self.paths.get(&node.id).cloned()
    }

    /// The mapped path of a directory row. Group headers have no path.
    pub(super) fn directory(&self, id: &str) -> Option<&Path> {
        let node = self.row(id).filter(|node| node.is_folder)?;
        self.paths.get(&node.id).map(PathBuf::as_path)
    }

    fn row(&self, id: &str) -> Option<&TreeNode> {
        fn find<'a>(nodes: &'a [TreeNode], id: &str) -> Option<&'a TreeNode> {
            nodes.iter().find_map(|node| {
                if node.id == id {
                    Some(node)
                } else {
                    find(&node.children, id)
                }
            })
        }
        find(
            if is_disk_id(id) {
                &self.files
            } else {
                &self.roots
            },
            id,
        )
    }

    /// The rows from a top-level folder down to the file `path`, outermost
    /// first, among all files of the project at `root` or its mapped folders.
    pub(super) fn route(&self, root: &Path, path: &Path, disk: bool) -> Option<Vec<String>> {
        let id = if disk { disk_id } else { file_id };
        let mut route = Vec::new();
        let top = if disk {
            route.push(DISK_ROOT.to_owned());
            root
        } else {
            let (group, node, top) = self
                .roots
                .iter()
                .flat_map(|group| group.children.iter().map(move |node| (group, node)))
                .filter_map(|(group, node)| Some((group, node, self.paths.get(&node.id)?)))
                .filter(|(_, _, top)| path.starts_with(top))
                .max_by_key(|(_, _, top)| top.components().count())?;
            route.extend([group.id.clone(), node.id.clone()]);
            top
        };
        let mut below: Vec<_> = path
            .strip_prefix(top)
            .ok()?
            .ancestors()
            .filter(|part| !part.as_os_str().is_empty())
            .filter_map(|part| Some(id(top.join(part).strip_prefix(root).ok()?)))
            .collect();
        below.reverse();
        route.extend(below);
        Some(route)
    }

    /// The first folder among `rows` whose own rows were not read yet.
    pub(super) fn unread(&self, rows: Vec<String>) -> Option<String> {
        rows.into_iter()
            .find(|id| self.paths.contains_key(id) && !self.loaded.contains(id))
    }

    /// The path of the file or folder in the row `id`, if it can get another one.
    /// Every configured file root has to keep pointing to an existing entry. This
    /// checks the row ID as well as its target so that a selected symlink root
    /// cannot turn into a move of the regular file it points to.
    pub(super) fn movable(&self, id: &str) -> Result<PathBuf, String> {
        let row = self.row(id).ok_or("Select a file or folder")?;
        let path = self.paths.get(&row.id).ok_or("Select a file or folder")?;
        let is_mapped = (self.roots.iter().flat_map(|group| &group.children))
            .filter(|root| !root.is_folder)
            .any(|root| {
                root.id == id || (self.paths.get(&root.id)).is_some_and(|at| at.starts_with(path))
            });
        if is_mapped {
            return Err("Files mapped directly in the project tree cannot be renamed".into());
        }
        Ok(path.clone())
    }

    /// Takes the folders below `source` for read at their places below
    /// `destination`, so that the next tree has their rows there.
    pub(super) fn moved(&mut self, root: &Path, source: &Path, destination: &Path) {
        self.loaded = (std::mem::take(&mut self.loaded).into_iter())
            .map(|id| moved_id(&id, root, source, destination).unwrap_or(id))
            .collect();
    }

    /// Reads the tree ancestors required to show a saved file selection.
    pub(super) fn read_selection(&mut self, root: &Path, selected: &str) {
        let Some(relative) = file_id_path(selected) else {
            return;
        };
        if relative
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return;
        }
        let mut directories: BTreeSet<_> = relative
            .ancestors()
            .skip(1)
            .map(|ancestor| {
                let name = if ancestor.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    ancestor
                };
                if is_disk_id(selected) {
                    disk_id(name)
                } else {
                    file_id(name)
                }
            })
            .collect();
        // The saved child path is canonical. Its configured root can use an alias.
        if !is_disk_id(selected) {
            let selected_path = root.join(relative);
            directories.extend(
                self.roots
                    .iter()
                    .flat_map(|group| &group.children)
                    .filter(|node| node.is_folder)
                    .filter_map(|node| {
                        let target = self.paths.get(&node.id)?;
                        (selected_path != *target && selected_path.starts_with(target))
                            .then(|| node.id.clone())
                    }),
            );
        }
        self.reread(root, &directories);
    }

    /// Reads only the directories previously opened or awaiting their first read.
    pub(super) fn reread(&mut self, root: &Path, previous: &BTreeSet<String>) {
        // Load configured aliases first, then UTF-8 ancestors of encoded paths.
        // Within each encoding a directory key sorts before its descendants.
        let roots: Vec<_> = self
            .roots
            .iter()
            .flat_map(|group| &group.children)
            .filter(|node| previous.contains(&node.id))
            .map(|node| node.id.clone())
            .collect();
        let (encoded, plain) = previous.iter().partition::<Vec<_>, _>(|id| {
            id.strip_prefix(DISK_PREFIX)
                .unwrap_or(id)
                .starts_with(FILE_BYTES_ID)
        });
        for id in roots.iter().chain(plain).chain(encoded) {
            if self.paths.len() >= MOST_PATHS {
                break;
            }
            if !self.loaded.contains(id)
                && let Some(path) = self.paths.get(id)
                && let Ok(children) = read_children(root, path, is_disk_id(id))
            {
                self.install_children(id, children);
            }
        }
    }

    pub(super) fn read_directories(&self) -> BTreeSet<String> {
        self.loaded.union(&self.pending).cloned().collect()
    }

    /// The directories read so far that are closed unless listed as open.
    pub(super) fn open_directories(&self) -> BTreeSet<String> {
        let mut open = self.read_directories();
        open.remove(DISK_ROOT);
        open
    }

    pub(super) fn replace(&mut self, mut next: Self) {
        next.epoch = self.epoch + 1;
        next.revision = self.revision;
        next.listing = self.listing.take();
        *self = next;
    }

    fn install_children(&mut self, id: &str, children: Vec<(TreeNode, PathBuf)>) {
        let folder = self.row(id).and_then(|row| row.kind);
        let paths = &mut self.paths;
        let nodes = children.into_iter().map(|(node, path)| {
            paths.insert(node.id.clone(), path);
            node
        });
        let nodes = of_folder(folder, nodes, &self.generated);
        let roots = if is_disk_id(id) {
            &mut self.files
        } else {
            &mut self.roots
        };
        Self::insert_children(roots, id, &nodes);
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
impl State {
    /// What the user types to find a row in Files or in Projects.
    pub(super) fn search_in(&self, files: bool) -> Option<&str> {
        let search = self.search.as_ref()?;
        (search.files == files).then_some(search.typed.as_str())
    }
}

impl ProjectWorkspace {
    /// Offers every row of Files or Projects that has `typed` in its name, also in
    /// folders that were not read yet and in closed build targets, until nothing is
    /// typed. Leaves out what is in folders that `ignored` names for a project.
    pub(super) fn search_rows(
        &self,
        files: bool,
        typed: String,
        ignored: impl Fn(&Path) -> BTreeSet<PathBuf>,
        cx: &mut CommandContext<'_>,
    ) {
        let mut state = self.state.borrow_mut();
        if typed.is_empty() {
            state.search = None;
        } else if let Some(search) = state.search.as_mut().filter(|search| search.files == files) {
            search.typed = typed;
            return;
        } else {
            state.next_generation += 1;
            let generation = state.next_generation;
            state.search = Some(Search {
                files,
                typed,
                generation,
            });
        }
        let State {
            active,
            others,
            search,
            ..
        } = &mut *state;
        for session in std::iter::once(active).chain(others.values_mut()) {
            session.navigation.listing = None;
            let (Some(search), Some(open)) = (&search, &session.current) else {
                continue;
            };
            if !files && open.project.workspace.is_some() {
                continue;
            }
            let mut skipped = ignored(&open.project.root);
            skipped.extend(refresh::output_folders(&open.project));
            let navigation = &session.navigation;
            let mut rows = navigation.rows(files).to_vec();
            let folders = Folders {
                root: open.project.root.clone(),
                outermost: (rows.iter().chain(rows.iter().flat_map(|row| &row.children)))
                    .filter_map(|row| {
                        Some((row.id.clone(), navigation.paths.get(&row.id)?.clone()))
                    })
                    .collect(),
                generated: navigation.generated.clone(),
                skipped,
                opened: navigation.loaded.clone(),
            };
            let (id, generation, inbox) = (session.id, search.generation, cx.services.inbox());
            let spawned = std::thread::Builder::new()
                .name("project-listing".into())
                .spawn(move || {
                    let result = folders.list(&mut rows);
                    let _ = inbox.post_blocking(Box::new(move |cx| {
                        let Some(workspace) = cx.services.get::<ProjectWorkspace>() else {
                            return;
                        };
                        let mut state = workspace.state.borrow_mut();
                        let goes_on = |search: &Search| search.generation == generation;
                        if !state.search.as_ref().is_some_and(goes_on) {
                            return;
                        }
                        if let Some(session) = state.session_mut(id) {
                            session.navigation.listing = Some(Listing { files, rows });
                        }
                        if let Err(error) = result {
                            cx.shell
                                .set_status(format!("Not all files were looked at: {error}"));
                        }
                    }));
                });
            if let Err(error) = spawned {
                let rows = navigation.rows(files).to_vec();
                session.navigation.listing = Some(Listing { files, rows });
                cx.shell.report_failure(error.to_string());
            }
        }
    }

    /// Has the project of the row `node` read the folders that lead there, when so
    /// far only the search for rows did.
    pub(super) fn reach(&self, node: &str) {
        let mut state = self.state.borrow_mut();
        if let Some((project, local)) = follow::split_node(node)
            && let Some(session) = state.session_mut(project)
            && let Some(open) = &session.current
        {
            session.navigation.reach(&open.project.root, local);
        }
    }

    /// Reads the rows of folder `id` in an open project on a worker. Returns
    /// whether it started, which it does at most once per folder, or why the
    /// project can read no more folders now.
    pub(super) fn read_folder(
        &self,
        project_id: u64,
        id: &str,
        cx: &mut CommandContext<'_>,
    ) -> Result<bool, &'static str> {
        let (root, path, epoch) = {
            let mut state = self.state.borrow_mut();
            let Some(session) = state.session_mut(project_id) else {
                return Ok(false);
            };
            if session.navigation.pending.len() >= 4 || session.navigation.paths.len() >= MOST_PATHS
            {
                return Err(
                    "Project navigation limit reached; finish pending reads or reopen the project",
                );
            }
            if session.navigation.loaded.contains(id)
                || !session.navigation.pending.insert(id.into())
            {
                return Ok(false);
            }
            let Some(path) = session.navigation.paths.get(id).cloned() else {
                session.navigation.pending.remove(id);
                return Ok(false);
            };
            session.navigation.revision += 1;
            (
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
                let result = read_children(&root, &path, is_disk_id(&id));
                let _ = inbox.post_blocking(Box::new(move |cx| {
                    let Some(workspace) = cx.services.get::<ProjectWorkspace>() else {
                        return;
                    };
                    let mut state = workspace.state.borrow_mut();
                    let Some(session) = state.session_mut(project_id) else {
                        return;
                    };
                    if session.navigation.epoch == epoch && session.navigation.pending.remove(&id) {
                        match result {
                            Ok(children) => session.navigation.install_children(&id, children),
                            Err(error) => cx.shell.report_failure(error),
                        }
                    }
                }));
            });
        if let Err(error) = spawned {
            if let Some(session) = self.state.borrow_mut().session_mut(project_id) {
                session.navigation.pending.remove(&failed_id);
            }
            cx.shell.report_failure(error.to_string());
        }
        Ok(true)
    }
}

fn read_children(root: &Path, path: &Path, disk: bool) -> Result<Vec<(TreeNode, PathBuf)>, String> {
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
        // What Git keeps for itself is of no use here.
        if kind.is_symlink() || entry.file_name() == ".git" {
            continue;
        }
        let path = entry.path();
        let relative = path.strip_prefix(root).map_err(|e| e.to_string())?;
        let id = if disk {
            disk_id(relative)
        } else {
            file_id(relative)
        };
        let node = TreeNode {
            kind: Some(path_kind(kind.is_dir(), false)),
            is_folder: kind.is_dir(),
            ..TreeNode::leaf(id, entry.file_name().to_string_lossy())
        };
        children.push((node, path));
    }
    children.sort_by(|a, b| (!a.0.is_folder, &a.0.label).cmp(&(!b.0.is_folder, &b.0.label)));
    Ok(children)
}

/// The rows of a folder of this kind. What is in a generated one, or below one of
/// the `generated` roots, is generated, too.
fn of_folder(
    kind: Option<RowKind>,
    nodes: impl Iterator<Item = TreeNode>,
    generated: &[PathBuf],
) -> Vec<TreeNode> {
    let is_generated = |node: &TreeNode| {
        kind == Some(RowKind::GeneratedSource)
            || file_id_path(&node.id).is_some_and(|path| under_generated_root(generated, &path))
    };
    nodes
        .map(|mut node| {
            if !generated.is_empty() && is_generated(&node) {
                node.kind = Some(RowKind::GeneratedSource);
            }
            node
        })
        .collect()
}

fn path_kind(directory: bool, generated: bool) -> RowKind {
    if generated {
        RowKind::GeneratedSource
    } else if directory {
        RowKind::Folder
    } else {
        RowKind::File
    }
}

pub(super) fn under_generated_root(roots: &[PathBuf], relative: &Path) -> bool {
    roots.iter().any(|root| relative.starts_with(root))
}

pub(super) fn file_kind(roots: &[PathBuf], relative: &Path) -> RowKind {
    path_kind(false, under_generated_root(roots, relative))
}
