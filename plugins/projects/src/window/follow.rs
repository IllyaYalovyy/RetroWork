//! Keeps the active document's row highlighted in the navigation trees, or that of a
//! file or folder that the user asks for.
//!
//! The highlight is separate from the user's selection: it never changes the
//! active project, what Build, Run and Test apply to or where Git commits. A
//! row the user clicks is shown instead until a document comes to the front
//! again.

use super::*;
use retrowork_platform::{DocumentId, Followed};
use std::cmp::Reverse;

use crate::Project;

/// The active document and the tree that was in front, as last seen.
#[derive(Default, PartialEq, Eq)]
struct Seen {
    document: Option<(DocumentId, Option<PathBuf>)>,
    activations: u64,
    /// The navigation view that is shown.
    view: Option<&'static str>,
}

impl Seen {
    fn now(shell: &Shell, views: &[&'static str]) -> Self {
        Self {
            document: shell.active_document().map(|document| {
                let path = match document.provider.session() {
                    Some(source) => source.backing_path(),
                    None => document.backing_file().map(Path::to_owned),
                };
                (document.id, path)
            }),
            activations: shell.document_activations(),
            view: (views.iter().copied()).find(|view| shell.is_view_shown(view)),
        }
    }
}

/// What the navigation tree in front highlights.
#[derive(Default)]
pub(crate) struct Follow {
    seen: Seen,
    /// The file or folder that the user asked for since the document came to the front.
    wanted: Option<PathBuf>,
    /// Whether the user chose a row since then.
    picked: bool,
    /// The row of the file, once the tree has one.
    pub(crate) row: Option<String>,
    /// Folders read to reach that row. A failed read is not repeated.
    requested: BTreeSet<(u64, String)>,
}

impl Follow {
    /// Highlights `wanted`, or the active document without one.
    pub(crate) fn new(wanted: Option<PathBuf>, shell: &Shell) -> Self {
        Self {
            seen: Seen::now(shell, &[VIEW_TREE, VIEW_FILES]),
            wanted,
            ..Self::default()
        }
    }

    /// Starts over when a document comes to the front or another of `views` is
    /// shown. Returns the view whose highlight follows the active document.
    pub(crate) fn update(&mut self, shell: &Shell, views: &[&'static str]) -> Option<&'static str> {
        let seen = Seen::now(shell, views);
        if self.seen != seen {
            // The view of what the user asked for comes to the front only now.
            let is_same_document =
                self.seen.document == seen.document && self.seen.activations == seen.activations;
            *self = Self {
                seen,
                wanted: self.wanted.take().filter(|_| is_same_document),
                ..Self::default()
            };
        }
        self.view()
    }

    /// Shows the user's own selection until a document comes to the front.
    pub(crate) fn pick(&mut self) {
        self.picked = true;
    }

    /// The view whose highlight follows the active document.
    fn view(&self) -> Option<&'static str> {
        self.seen
            .view
            .filter(|_| !self.picked && (self.wanted.is_some() || self.seen.document.is_some()))
    }

    /// What is highlighted: the file or folder that was asked for, or the file of the
    /// active document.
    pub(crate) fn path(&self) -> Option<&Path> {
        (self.wanted.as_deref()).or_else(|| self.seen.document.as_ref()?.1.as_deref())
    }

    /// The row that the view in front shows as selected, where `selected` is
    /// the user's own selection.
    pub(crate) fn highlighted<'a>(&'a self, selected: Option<&'a str>) -> Option<&'a str> {
        match self.view() {
            Some(_) => self.row.as_deref(),
            None => selected,
        }
    }

    /// The row that `view` shows as selected and what that row follows, if
    /// anything.
    pub(crate) fn shown(
        &self,
        view: &str,
        selected: Option<&str>,
    ) -> (Option<String>, Option<Followed>) {
        if self.view() == Some(view) {
            let follows = Followed::Document(self.seen.activations);
            (self.row.clone(), Some(follows))
        } else {
            (selected.map(str::to_owned), None)
        }
    }

    /// The followed file while Projects has no row for it, so that its build
    /// target can be looked up.
    pub(super) fn unplaced(&self) -> Option<&Path> {
        self.path()
            .filter(|_| self.view() == Some(VIEW_TREE) && self.row.is_none())
    }
}

impl State {
    /// The row that the tree in front shows as selected.
    pub(super) fn highlighted(&self) -> Option<&str> {
        self.follow.highlighted(self.active.selected.as_deref())
    }

    /// The project of the highlighted row and the row's id within it.
    pub(super) fn highlighted_item(&self) -> Option<(&Session, &str)> {
        let (id, local) = split_node(self.highlighted()?)?;
        Some((self.session(id)?, local))
    }
}

/// Splits a tree node into its project and the row's id within that project.
pub(super) fn split_node(node: &str) -> Option<(u64, &str)> {
    let (project, local) = node.split_once('/')?;
    Some((project.strip_prefix('p')?.parse().ok()?, local))
}

/// How far one project's tree leads to a file.
enum Place {
    /// The file's row.
    Row(String),
    /// A folder whose rows must be read first.
    Unread(String),
    /// A closed build target whose modules include the file.
    Closed(String),
    /// The modules of an open build target, still being read.
    Reading,
}

impl ProjectWorkspace {
    /// Highlights the active document's row, reading folders on the way to it.
    pub(super) fn follow(&self, cx: &mut CommandContext<'_>) {
        if let Some((project, folder)) = self.follow_document(cx.shell)
            && self.read_folder(project, &folder, cx) == Ok(true)
        {
            (self.state.borrow_mut().follow.requested).insert((project, folder));
        }
    }

    /// Follows the active document again after a source-tree provider has new
    /// rows or owners of files.
    pub fn source_trees_changed(&self, shell: &Shell) {
        self.follow_document(shell);
    }

    /// Finds the active document's row and opens the rows above it. Returns
    /// the project and the id of a folder to read before the row can exist.
    fn follow_document(&self, shell: &Shell) -> Option<(u64, String)> {
        let mut state = self.state.borrow_mut();
        let view = state.follow.update(shell, &[VIEW_TREE, VIEW_FILES])?;
        let place = state.follow.path().and_then(|path| {
            let path = path.to_owned();
            let context = shell.dependency_workspace(&path);
            let (project, place) = self.place(&state, &path, context, view == VIEW_FILES)?;
            Some((project, place, path))
        });
        let mut unread = None;
        let mut row = None;
        if let Some((project, place, path)) = place {
            let session = state.session_mut(project).expect("the project is open");
            match place {
                Place::Row(local) => {
                    session.reveal(&local, &path);
                    row = Some(format!("p{project}/{local}"));
                }
                Place::Closed(target) => session.set_open(target, true),
                Place::Unread(folder) => unread = Some((project, folder)),
                Place::Reading => {}
            }
        }
        state.follow.row = row;
        unread.filter(|folder| !state.follow.requested.contains(folder))
    }

    /// Where the Files or the Projects tree has `path`. The row that the user
    /// opened it from comes first, then the innermost project around it, then
    /// the one at `context`, whose dependency it is.
    fn place(
        &self,
        state: &State,
        path: &Path,
        context: Option<&Path>,
        files: bool,
    ) -> Option<(u64, Place)> {
        if let Some((id, local)) = state.active.selected.as_deref().and_then(split_node)
            && navigation::is_disk_id(local) == files
            && self.row_file(&state.active, local).as_deref() == Some(path)
        {
            return Some((id, Place::Row(local.to_owned())));
        }
        let mut sessions: Vec<_> = std::iter::once(&state.active)
            .chain(state.others.values())
            .filter_map(|session| Some((session, &session.current.as_ref()?.project)))
            .collect();
        sessions.sort_by_key(|(session, project)| {
            let around = path.starts_with(&project.root);
            (
                Reverse(around.then(|| project.root.components().count())),
                context != Some(project.root.as_path()),
                session.id,
            )
        });
        sessions.into_iter().find_map(|(session, project)| {
            let place = self.place_in(session, project, path, files)?;
            Some((session.id, place))
        })
    }

    fn place_in(
        &self,
        session: &Session,
        project: &Project,
        path: &Path,
        files: bool,
    ) -> Option<Place> {
        if (files || project.workspace.is_none())
            && let Some(mut route) = session.navigation.route(&project.root, path, files)
        {
            let row = route.pop().expect("a route ends at the file");
            if session.navigation.contains(&row) {
                return Some(Place::Row(row));
            }
            if let Some(folder) = session.navigation.unread(route) {
                return Some(Place::Unread(folder));
            }
        }
        if files {
            return None;
        }
        source_trees::targets(project)
            .find(|(_, _, source)| *source == path)
            .map(|(unit, target, _)| target_node(&unit.id, target))
            .or_else(|| packages::dependency_row(project, path))
            .map(Place::Row)
            .or_else(|| self.module_place(session, project, path))
    }

    /// The build target whose modules include `path`, and the module's row
    /// once they are read. An open target is preferred to opening another.
    fn module_place(&self, session: &Session, project: &Project, path: &Path) -> Option<Place> {
        let trees = self.source_trees.get(&project.provider)?;
        let (open, closed): (Vec<_>, Vec<_>) = source_trees::targets(project)
            .map(|(unit, target, source)| {
                let key = source_trees::describe_target(project, unit, target, source);
                (unit, target, key)
            })
            .partition(|(unit, target, _)| {
                session.collapsed.contains(&target_node(&unit.id, target))
            });
        let row = open.iter().find_map(|(unit, target, key)| {
            let tree = source_trees::tree_of(&trees, project, key);
            let (row, _) = tree.sources.iter().find(|(_, file)| *file == path)?;
            Some(format!("{}/{row}", source_trees::branch_id(unit, target)))
        });
        if row.is_some() {
            return row.map(Place::Row);
        }
        let owns = |key| {
            source_trees::diagnosed(&trees, project, key)
                .iter()
                .any(|file| file == path)
        };
        if open.iter().any(|(_, _, key)| owns(key)) {
            return Some(Place::Reading);
        }
        let (unit, target, _) = closed.iter().find(|(_, _, key)| owns(key))?;
        Some(Place::Closed(target_node(&unit.id, target)))
    }

    /// The file that a row of `session` stands for.
    pub(super) fn row_file(&self, session: &Session, local: &str) -> Option<PathBuf> {
        Self::row_source(session, local)
            .or_else(|| self.module_file(&session.current.as_ref()?.project, local))
    }
}

/// Whether a folder row is closed until the user or the active document opens it.
pub(super) fn starts_closed(local: &str) -> bool {
    navigation::is_file_id(local) && local != navigation::DISK_ROOT
        || packages::starts_collapsed(local)
        || source_trees::is_source_tree(local)
        || local.starts_with(TARGET_PREFIX)
}

impl Session {
    /// Shows or hides what is below a folder row.
    pub(super) fn set_open(&mut self, local: String, open: bool) {
        if starts_closed(&local) == open {
            self.collapsed.insert(local);
        } else {
            self.collapsed.remove(&local);
        }
    }

    /// Opens the rows above `local`, which stands for the file `path`.
    fn reveal(&mut self, local: &str, path: &Path) {
        let project = Arc::clone(&self.current.as_ref().expect("open project").project);
        let mut above = vec![PROJECT_NODE.to_owned()];
        if navigation::is_file_id(local) {
            let disk = navigation::is_disk_id(local);
            let route = self.navigation.route(&project.root, path, disk);
            above.extend(route.into_iter().flatten());
        } else {
            above.push("targets".into());
            if let Some((unit, target, _)) =
                source_trees::targets(&project).find(|(unit, target, _)| {
                    target_node(&unit.id, target) == local
                        || local
                            .strip_prefix(&source_trees::branch_id(unit, target))
                            .is_some_and(|row| row.starts_with('/'))
                })
            {
                above.push(unit_node(&unit.id));
                above.push(packages::group_id(&unit.id, &target.kind));
                above.push(target_node(&unit.id, target));
            } else if let Some(unit) = packages::unit_for_node(local) {
                above.push(unit_node(unit));
            }
            above.extend(
                local
                    .match_indices('/')
                    .map(|(end, _)| local[..end].to_owned()),
            );
            self.dependency_page = packages::Page::listing(self.dependency_page.take(), local);
        }
        for row in above {
            if row != local {
                self.set_open(row, true);
            }
        }
    }
}
