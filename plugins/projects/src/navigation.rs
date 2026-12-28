//! The trees of a project: the folders and files that Projects shows, and all of them
//! in Files. A folder is read when it is opened.

mod read;

use super::*;
use config::{Group, LogicalRoot};
use read::{Folders, Listed, MOST_PATHS};
pub(crate) use read::{ReadFolder, ReadFolders, Shown, Tree};
use retrowork_host::RawPath;
use retrowork_platform::{document_file, host::Running, nodes_to};
use std::{borrow::Cow, ffi::OsString, fmt::Write as _, os::unix::ffi::OsStringExt as _};

const FILE_ID: &str = "file:";
const FILE_BYTES_ID: &str = "file-bytes:";
const DISK_PREFIX: &str = "files/";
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

/// Whether the path of a row is text.
fn has_text(id: &str) -> bool {
    !id.strip_prefix(DISK_PREFIX)
        .unwrap_or(id)
        .starts_with(FILE_BYTES_ID)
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

/// The rows of one project. A folder has rows once it was opened.
#[derive(Default)]
pub(super) struct Navigation {
    pub(super) roots: Vec<TreeNode>,
    pub(super) files: Vec<TreeNode>,
    /// Logical mappings from the last configuration that loaded successfully.
    pub(super) logical_roots: Vec<LogicalRoot>,
    /// Roots, relative to the project, that the project declares as generated.
    pub(super) generated: Vec<PathBuf>,
    paths: BTreeMap<String, PathBuf>,
    loaded: BTreeSet<String>,
    /// The folders that are being read.
    pending: BTreeMap<String, Running>,
    pub(super) revision: u64,
    listing: Option<Listing>,
}

/// What the user types to find a row in one of the trees.
pub(super) struct Search {
    /// Whether they look in Files and not in Projects.
    pub(super) files: bool,
    pub(super) typed: String,
}

/// The rows of one of the trees with every folder read, as long as the user
/// looks for a row in it.
enum Listing {
    /// They are being read.
    Awaited(#[expect(dead_code, reason = "dropping it ends the work")] Running),
    Rows {
        files: bool,
        rows: Vec<TreeNode>,
    },
}

/// Makes the rows of the folders that were read.
struct Rows<'a> {
    /// The folder of the project.
    root: &'a Path,
    generated: &'a [PathBuf],
    read: &'a Folders,
}

impl Rows<'_> {
    /// Gives a folder the rows that are in it, and so on below. `found` is told each
    /// row with its path, and whether that is a folder that was read.
    fn fill(&self, row: &mut TreeNode, path: PathBuf, found: &mut impl FnMut(&str, PathBuf, bool)) {
        let listed = self.read.get(&row.id);
        if let Some(listed) = listed {
            let (rows, paths): (Vec<_>, Vec<_>) = rows_in(self.root, &row.id, &path, listed)
                .into_iter()
                .unzip();
            row.children = of_folder(row.kind, rows.into_iter(), self.generated);
            for (row, path) in row.children.iter_mut().zip(paths) {
                self.fill(row, path, found);
            }
        }
        found(&row.id, path, listed.is_some());
    }
}

impl Navigation {
    /// Makes the trees of the project in `directory`.
    pub(super) fn of(directory: &Path, tree: Tree) -> Self {
        let Tree {
            roots,
            targets,
            folders,
        } = tree;
        let generated: Vec<_> = (roots.iter())
            .filter(|root| root.group == Group::Generated)
            .map(|root| root.path.clone())
            .collect();
        let (mut paths, mut loaded) = (BTreeMap::new(), BTreeSet::new());
        let mut found = |id: &str, path: PathBuf, is_loaded: bool| {
            paths.insert(id.to_owned(), path);
            if is_loaded {
                loaded.insert(id.to_owned());
            }
        };
        let rows = Rows {
            root: directory,
            generated: &generated,
            read: &folders,
        };
        let mut groups = BTreeMap::<Group, Vec<TreeNode>>::new();
        let mut mapped = BTreeSet::new();
        for (root, target) in roots.iter().zip(targets) {
            let Some((target, is_folder)) = target.filter(|_| mapped.insert(&root.path)) else {
                continue;
            };
            let is_generated = under_generated_root(&generated, &root.path);
            let mut row = TreeNode {
                kind: Some(path_kind(is_folder, is_generated)),
                is_folder,
                ..TreeNode::leaf(file_id(&root.path), root.path.display().to_string())
            };
            rows.fill(&mut row, target.into(), &mut found);
            groups.entry(root.group).or_default().push(row);
        }
        let groups = groups.into_iter().map(|(group, children)| {
            let id = format!("group:{}", group.title());
            TreeNode::folder(id, group.title(), true, children)
                .of_kind(path_kind(true, group == Group::Generated))
        });
        let name = directory.file_name().unwrap_or(directory.as_os_str());
        let mut all = TreeNode::folder(DISK_ROOT, name.to_string_lossy(), true, Vec::new())
            .of_kind(RowKind::Folder);
        rows.fill(&mut all, directory.to_owned(), &mut found);
        Self {
            roots: groups.collect(),
            files: vec![all],
            generated,
            paths,
            loaded,
            logical_roots: roots,
            ..Self::default()
        }
    }

    /// The rows of Files or of the mapped folders. While the user looks for one,
    /// they are all there.
    pub(super) fn rows(&self, files: bool) -> &[TreeNode] {
        match &self.listing {
            Some(Listing::Rows { files: of, rows }) if *of == files => rows,
            _ if files => &self.files,
            _ => &self.roots,
        }
    }

    pub(super) fn is_listed(&self) -> bool {
        matches!(self.listing, Some(Listing::Rows { .. }))
    }

    /// Takes over the folders that lead to the row `id` when so far only the
    /// search for rows has read them.
    fn reach(&mut self, root: &Path, id: &str) {
        let listing = self.listing.take();
        let rows = match &listing {
            Some(Listing::Rows { rows, .. }) => rows.as_slice(),
            _ => &[],
        };
        for folder in nodes_to(rows, id) {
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
        self.listing = listing;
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

    /// The rows that a new reading of the trees has to have.
    pub(super) fn shown(&self) -> Shown {
        Shown {
            folders: (self.loaded.iter())
                .chain(self.pending.keys())
                .cloned()
                .collect(),
            selected: None,
        }
    }

    /// The directories read so far that are closed unless listed as open.
    pub(super) fn open_directories(&self) -> BTreeSet<String> {
        let mut open = self.shown().folders;
        open.remove(DISK_ROOT);
        open
    }

    pub(super) fn replace(&mut self, mut next: Self) {
        next.revision = self.revision;
        next.listing = self.listing.take();
        *self = next;
    }

    /// Gives the folder in the row `id` the rows of what is `listed` in it.
    fn install_folder(&mut self, root: &Path, id: &str, listed: &[Listed]) {
        if let Some(folder) = self.paths.get(id) {
            let children = rows_in(root, id, folder, listed);
            self.install_children(id, children);
        }
    }

    /// Takes over the rows of all folders for the search in one of the trees.
    fn list(&mut self, files: bool, root: &Path, folders: &Folders) {
        let all = Rows {
            root,
            generated: &self.generated,
            read: folders,
        };
        let mut rows = if files { &self.files } else { &self.roots }.clone();
        for row in &mut rows {
            let own = self.paths.get(&row.id).cloned();
            match own {
                Some(path) => all.fill(row, path, &mut |_, _, _| {}),
                None => {
                    for row in &mut row.children {
                        if let Some(path) = self.paths.get(&row.id) {
                            all.fill(row, path.clone(), &mut |_, _, _| {});
                        }
                    }
                }
            }
        }
        self.listing = Some(Listing::Rows { files, rows });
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
            state.search = Some(Search { files, typed });
        }
        let State {
            active,
            others,
            search,
            ..
        } = &mut *state;
        for session in std::iter::once(active).chain(others.values_mut()) {
            session.navigation.listing = None;
            let (Some(_), Some(open)) = (&search, &session.current) else {
                continue;
            };
            if !files && open.project.workspace.is_some() {
                continue;
            }
            let mut skipped = ignored(&open.project.root);
            skipped.extend(refresh::output_folders(&open.project));
            let navigation = &mut session.navigation;
            let rows = navigation.rows(files);
            let folders = ReadFolders {
                root: open.project.root.clone(),
                // The mapped folders are in groups, which have no path.
                outermost: (rows.iter().chain(rows.iter().flat_map(|row| &row.children)))
                    .filter(|row| row.is_folder && (is_disk_id(&row.id) == (row.id == DISK_ROOT)))
                    .filter_map(|row| {
                        let path = navigation.paths.get(&row.id)?;
                        Some((row.id.clone(), path.as_path().into()))
                    })
                    .collect(),
                skipped: skipped.into_iter().map(RawPath::from).collect(),
                opened: navigation.loaded.clone(),
            };
            let id = session.id;
            let running = cx.services.host().ask(folders, move |read, cx| {
                let Some(workspace) = cx.services.get::<ProjectWorkspace>() else {
                    return;
                };
                let mut state = workspace.state.borrow_mut();
                if let Some(session) = state.session_mut(id)
                    && let Some(open) = &session.current
                {
                    session
                        .navigation
                        .list(files, &open.project.root, &read.folders);
                }
                if let Some(error) = read.error {
                    cx.shell
                        .set_status(format!("Not all files were looked at: {error}"));
                }
            });
            navigation.listing = Some(Listing::Awaited(running));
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

    /// Reads the rows of folder `id` in an open project. Returns whether it started,
    /// which it does at most once per folder, or why the project can read no more
    /// folders now.
    pub(super) fn read_folder(
        &self,
        project_id: u64,
        id: &str,
        cx: &mut CommandContext<'_>,
    ) -> Result<bool, &'static str> {
        let mut state = self.state.borrow_mut();
        let Some(session) = state.session_mut(project_id) else {
            return Ok(false);
        };
        let navigation = &mut session.navigation;
        if navigation.pending.len() >= 4 || navigation.paths.len() >= MOST_PATHS {
            return Err(
                "Project navigation limit reached; finish pending reads or reopen the project",
            );
        }
        if navigation.loaded.contains(id) || navigation.pending.contains_key(id) {
            return Ok(false);
        }
        let Some(path) = navigation.paths.get(id) else {
            return Ok(false);
        };
        let folder = ReadFolder(path.as_path().into());
        let row = id.to_owned();
        let running = cx.services.host().ask(folder, move |listed, cx| {
            let Some(workspace) = cx.services.get::<ProjectWorkspace>() else {
                return;
            };
            let mut state = workspace.state.borrow_mut();
            let Some(session) = state.session_mut(project_id) else {
                return;
            };
            session.navigation.pending.remove(&row);
            match listed {
                Ok(listed) => {
                    let root = &session.current.as_ref().expect("open project").project.root;
                    session.navigation.install_folder(root, &row, &listed);
                }
                Err(error) => cx.shell.report_failure(error),
            }
        });
        navigation.pending.insert(id.to_owned(), running);
        navigation.revision += 1;
        Ok(true)
    }
}

/// The rows of what is `listed` in `folder`, whose own row is `id`, with their paths.
fn rows_in(root: &Path, id: &str, folder: &Path, listed: &[Listed]) -> Vec<(TreeNode, PathBuf)> {
    let row_id = if is_disk_id(id) { disk_id } else { file_id };
    (listed.iter())
        .filter_map(|it| {
            let path = folder.join(&it.name);
            let row = TreeNode {
                kind: Some(path_kind(it.is_folder, false)),
                is_folder: it.is_folder,
                ..TreeNode::leaf(
                    row_id(path.strip_prefix(root).ok()?),
                    it.name.to_string_lossy(),
                )
            };
            Some((row, path))
        })
        .collect()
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
