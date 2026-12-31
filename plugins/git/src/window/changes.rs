//! The Changes view: every file that differs from the last commit, with a
//! checkbox that puts it into the next one, below the field for the message.
//! Those that Git could not merge stand before the others in a group of their
//! own. The files of a review since an older commit follow, each with a checkbox
//! that tells whether the user reviewed it.

use std::{path::PathBuf, rc::Rc, sync::Arc};

use retrowork_platform::{
    CommandDefinition, FileCount, FocusTarget, RowAction, counted,
    review::{FileChange, left_to_merge},
};

use super::{
    review::{Progress, open_document, save_exactly},
    sync::Operation,
    *,
};
use crate::{
    merge::{Unmerged, branch_name},
    mutation::{Write, WriteIndex},
};

/// The most files listed for one worktree. The checkbox of the worktree is
/// about all of them.
const MAX_FILES: usize = 500;

/// The ids of the rows of a review start with this. The rest names the place
/// as the id of a row above them does.
const REVIEW: &str = "review/";

/// The id of the row above the files that Git could not merge starts with this.
const MERGE: &str = "merge:";

/// The status of a file that a merge left as it is in the last commit.
static UNCHANGED: FileStatus = FileStatus {
    staged: None,
    unstaged: None,
    renamed_from: None,
};

/// A file that the view lists.
#[derive(Clone, Copy)]
struct Listed<'a> {
    path: &'a Path,
    status: &'a FileStatus,
    merged: Option<&'a Unmerged>,
}

impl Listed<'_> {
    /// How much of the change is in the index. For a file that Git could not merge
    /// that tells whether it is resolved.
    fn in_index(&self) -> Staged {
        (self.merged).map_or_else(|| self.status.in_index(), |merged| merged.resolved)
    }

    /// What the row says that happened to the file, with this state of its checkbox.
    fn kind(&self, staged: Staged) -> Option<Kind> {
        match (self.merged, self.status.change()) {
            (Some(_), _) if staged == Staged::No => Some(Kind::Conflicted),
            // The status is from before the user resolved it.
            (Some(_), Some(Kind::Conflicted)) => Some(Kind::Modified),
            (_, kind) => kind,
        }
    }

    fn change(&self, root: &Path) -> Change {
        Change {
            root: root.to_owned(),
            path: self.path.to_owned(),
            status: self.status.clone(),
            merged: self.merged.cloned(),
        }
    }
}

/// The files of a worktree that differ from the last commit. Those that Git could not
/// merge come first, also the ones that the user made what they were before.
fn listed<'a>(
    status: &'a Status,
    merge: Option<&'a Arc<Merge>>,
) -> impl Iterator<Item = Listed<'a>> {
    let unmerged = merge.map(|merge| &merge.files);
    let first = (unmerged.into_iter().flatten()).map(|(path, file)| Listed {
        path,
        status: status.files.get(path).unwrap_or(&UNCHANGED),
        merged: Some(file),
    });
    let others = (status.files.iter())
        .filter(|(_, file)| file.change().is_some())
        .filter(move |(path, _)| unmerged.is_none_or(|files| !files.contains_key(*path)))
        .map(|(path, status)| Listed {
            path,
            status,
            merged: None,
        });
    first.chain(others)
}

/// A changed file of a worktree.
pub(super) struct Change {
    pub(super) root: PathBuf,
    /// Relative to the root.
    pub(super) path: PathBuf,
    pub(super) status: FileStatus,
    /// The part that a merge has in the file, if Git left that to the user.
    pub(super) merged: Option<Unmerged>,
}

impl Change {
    pub(super) fn file(&self) -> PathBuf {
        self.root.join(&self.path)
    }

    fn listed(&self) -> Listed<'_> {
        Listed {
            path: &self.path,
            status: &self.status,
            merged: self.merged.as_ref(),
        }
    }

    /// The entries of the index that staging the change, or taking it back,
    /// is about. A rename has two.
    fn paths(&self, staged: bool) -> Vec<RawPath> {
        let side = if staged {
            self.status.unstaged
        } else {
            self.status.staged
        };
        let from = (self.status.renamed_from.clone()).filter(|_| side == Some(Kind::Renamed));
        std::iter::once(self.path.clone().into())
            .chain(from)
            .collect()
    }
}

/// What the user asked for with the checkbox of a file. Its row shows this
/// until the status that was read after the write takes its place.
struct Asked {
    write: Write,
    paths: Vec<RawPath>,
    progress: Progress,
}

impl Asked {
    fn stages(&self) -> bool {
        self.write == Write::Add
    }

    fn shown(&self) -> Staged {
        if self.stages() {
            Staged::Yes
        } else {
            Staged::No
        }
    }
}

/// The files with such a wish, by worktree.
#[derive(Default)]
pub(super) struct Wishes(BTreeMap<PathBuf, BTreeMap<PathBuf, Asked>>);

impl Wishes {
    /// How much of the change of a file is in the next commit, once what the
    /// user asked for is done.
    fn shown(&self, root: &Path, file: &Listed<'_>) -> Staged {
        (self.0.get(root).and_then(|files| files.get(file.path)))
            .map_or_else(|| file.in_index(), Asked::shown)
    }

    /// Whether a file that Git could not merge is resolved, once what the user asked
    /// for is done.
    pub(super) fn is_resolved(&self, root: &Path, path: &Path, file: &Unmerged) -> bool {
        let file = Listed {
            path,
            status: &UNCHANGED,
            merged: Some(file),
        };
        self.shown(root, &file) == Staged::Yes
    }

    /// Whether a file has not been written yet as the user asked.
    pub(super) fn unwritten(&self) -> bool {
        (self.0.values().flat_map(BTreeMap::values))
            .any(|asked| !matches!(asked.progress, Progress::Written(_)))
    }

    /// Forgets the wishes that a status shows which was read after the write
    /// with this number.
    pub(super) fn settled(&mut self, written: u64) {
        for files in self.0.values_mut() {
            files.retain(
                |_, asked| !matches!(asked.progress, Progress::Written(number) if number <= written),
            );
        }
        self.0.retain(|_, files| !files.is_empty());
    }
}

/// The state of a checkbox that stands for several.
fn together(states: impl IntoIterator<Item = Staged>) -> Option<Staged> {
    (states.into_iter()).reduce(|a, b| if a == b { a } else { Staged::Partly })
}

pub(super) fn worktree_row_id(root: &Path) -> String {
    format!("repo:{}", file_id(root))
}

fn merge_row_id(root: &Path) -> String {
    format!("{MERGE}{}", file_id(root))
}

pub(super) fn change_row_id(root: &Path, path: &Path) -> String {
    let root = file_id(root);
    format!("change:{}:{root}:{}", root.len(), file_id(path))
}

/// The worktree of a row, and the file if it is the row of one. The file may
/// be unchanged by now.
pub(super) fn row_place(id: &str) -> Option<(PathBuf, Option<PathBuf>)> {
    change_place(id.strip_prefix(REVIEW).unwrap_or(id))
}

/// The same for a row that stands for uncommitted changes.
fn change_place(id: &str) -> Option<(PathBuf, Option<PathBuf>)> {
    if let Some(root) = id.strip_prefix("repo:").or_else(|| id.strip_prefix(MERGE)) {
        return Some((file_id_path(root)?.into_owned(), None));
    }
    let (length, paths) = id.strip_prefix("change:")?.split_once(':')?;
    let (root, path) = paths.split_at_checked(length.parse().ok()?)?;
    let root = file_id_path(root)?.into_owned();
    let path = file_id_path(path.strip_prefix(':')?)?.into_owned();
    Some((root, Some(path)))
}

pub(super) fn folder_name(root: &Path) -> String {
    let name = root.file_name().unwrap_or(root.as_os_str());
    name.to_string_lossy().into_owned()
}

/// A worktree whose changes cannot be told.
fn failed_row(root: &Path, error: &str) -> TreeNode {
    let id = format!("error:{}", file_id(root));
    let message = TreeNode::leaf(format!("{id}/message"), format!("Git: {error}"));
    TreeNode {
        title: Some(root.display().to_string()),
        ..TreeNode::folder(
            id,
            folder_name(root),
            true,
            vec![message.of_kind(RowKind::Message)],
        )
        .of_kind(RowKind::Repository)
    }
}

impl Repositories {
    /// The uncommitted changes that a row stands for.
    fn changes(&self, id: &str) -> Vec<Change> {
        let Some((root, path)) = change_place(id) else {
            return Vec::new();
        };
        if let Some(path) = path {
            return (self.listed(&root, &path).iter())
                .map(|file| file.change(&root))
                .collect();
        }
        let Some(Ok(status)) = self.worktrees.get(&root) else {
            return Vec::new();
        };
        listed(status, self.merge(&root))
            .filter(|file| file.merged.is_some() || !id.starts_with(MERGE))
            .map(|file| file.change(&root))
            .collect()
    }

    /// The uncommitted change of a row.
    pub(super) fn change(&self, id: &str) -> Option<Change> {
        let (root, path) = change_place(id)?;
        Some(self.listed(&root, &path?)?.change(&root))
    }

    /// The file at `path` in the worktree at `root`, if the view lists it.
    fn listed<'a>(&'a self, root: &Path, path: &'a Path) -> Option<Listed<'a>> {
        let status = self.worktrees.get(root)?.as_ref().ok()?;
        let merged = self.merge(root).and_then(|merge| merge.files.get(path));
        let status = status.files.get(path).unwrap_or(&UNCHANGED);
        (merged.is_some() || status.change().is_some()).then_some(Listed {
            path,
            status,
            merged,
        })
    }

    /// The folders with generated files, relative to the worktree at `root`.
    fn generated(&self, root: &Path, projects: &[OpenProject]) -> Vec<PathBuf> {
        (projects.iter())
            .filter_map(|project| {
                let (worktree, _) = self.worktree_for_project(&project.root)?;
                let prefix = project.root.strip_prefix(root).ok()?;
                (worktree == root).then_some((project, prefix))
            })
            .flat_map(|(project, prefix)| project.generated.iter().map(|path| prefix.join(path)))
            .collect()
    }
}

impl ViewProvider for Git {
    fn content(&self, shell: &Shell) -> ViewContent {
        let repos = self.repositories.borrow();
        let selection = self.selection.borrow();
        let reviews = self.reviews.list();
        let reviewed = |shown: &dyn Fn(&PathBuf) -> bool| -> Vec<_> {
            (reviews.iter().filter(|review| shown(&review.root)))
                .filter_map(|review| self.review_row(review, &repos, &selection))
                .collect()
        };
        let mut roots = Vec::new();
        for (root, status) in &repos.worktrees {
            roots.push(match status {
                Ok(status) => self.worktree_row(root, status, &repos, &selection),
                Err(error) => failed_row(root, error),
            });
            roots.extend(reviewed(&|review| review == root));
        }
        // The project of a review may be closed.
        roots.extend(reviewed(&|review| !repos.worktrees.contains_key(review)));
        let failed = (repos.projects.iter())
            .filter_map(|(project, result)| Some(failed_row(project, result.as_ref().err()?)));
        roots.extend(failed);
        roots.iter_mut().for_each(|row| add_counts(row, shell));
        let (selected, follows) = (selection.follow).shown(VIEW, selection.selected.as_deref());
        ViewContent::Tree(TreeModel {
            roots,
            selected,
            follows,
            bar: self.merge_bar().or_else(|| self.sync_bar()),
            input: self.commit_input(),
            empty_hint: self.no_worktree().into(),
            ..TreeModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let id = match event {
            ViewEvent::InputEdited(text) => {
                self.edit_commit_message(text);
                return Ok(());
            }
            ViewEvent::InputSubmitted(text) => return self.commit(false, &text, cx),
            ViewEvent::InputAction { action, text } => {
                if let Some(operation) = Operation::of(&action) {
                    if !operation.ends_merge() {
                        return self.sync_command(operation, cx);
                    }
                    let root = (self.commit_root())
                        .ok_or_else(|| CommandError::failed("Select a Git worktree"))?;
                    return self.end_merge(operation, root, cx);
                }
                return self.commit(action == "amend", &text, cx);
            }
            ViewEvent::TreeCheck(id) if id.starts_with(REVIEW) => {
                if let Some((root, Some(file))) = row_place(&id) {
                    self.toggle_reviewed(&root, &file, cx);
                }
                id
            }
            ViewEvent::TreeCheck(id) => {
                let changes = self.repositories.borrow().changes(&id);
                let shown = together((changes.iter()).map(|change| self.shown_state(change)));
                self.ask_staged(changes, shown != Some(Staged::Yes), cx)?;
                id
            }
            ViewEvent::TreeToggle(id) => {
                let mut selection = self.selection.borrow_mut();
                if !selection.collapsed.remove(&id) {
                    selection.collapsed.insert(id.clone());
                }
                id
            }
            ViewEvent::TreeActivate(id) | ViewEvent::TreePreview(id) => {
                if let Some((root, file)) = row_place(&id) {
                    review::open_review(cx.shell, &root, file.as_deref(), None);
                }
                id
            }
            ViewEvent::TreeSelect(id) => {
                if let Some((root, Some(file))) = row_place(&id) {
                    self.show_in_front_review(cx.shell, &root, &file);
                }
                id
            }
            _ => return Ok(()),
        };
        let mut selection = self.selection.borrow_mut();
        selection.selected = Some(id);
        selection.follow.pick();
        Ok(())
    }
}

impl Git {
    pub(super) fn contribute_changes(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        let view = ViewId::literal(VIEW);
        cx.view(
            view.clone(),
            "Changes",
            ViewLocation::Left,
            12,
            self.clone(),
        )?;
        let command = CommandId::literal(COMMAND);
        cx.register_command(CommandDefinition::new(
            command.clone(),
            "Git Changes",
            |cx| {
                cx.shell.show_view(ViewId::literal(VIEW));
                (cx.shell).request_focus(FocusTarget::ViewTree(ViewId::literal(VIEW)));
                Ok(())
            },
        ))?;
        cx.menu_item(
            MenuId::literal(MENU_GIT),
            "git-changes",
            "Changes",
            command.clone(),
            None,
            3,
        )?;
        cx.key_binding("ctrl-alt-g", command, None)?;
        for (order, (command, icon)) in [
            (review::REVIEW, "file-diff"),
            ("git.pull", "arrow-down-to-line"),
            ("git.push", "arrow-up-from-line"),
        ]
        .into_iter()
        .enumerate()
        {
            cx.view_action(
                view.clone(),
                icon,
                CommandId::literal(command),
                None,
                order as i32,
            )?;
        }
        Ok(())
    }

    /// The row of a worktree with its changed files below it.
    fn worktree_row(
        &self,
        root: &Path,
        status: &Status,
        repos: &Repositories,
        selection: &ChangesSelection,
    ) -> TreeNode {
        let id = worktree_row_id(root);
        let generated = repos.generated(root, &self.workspace.open_projects());
        let wishes = self.wishes.borrow();
        let merge = repos.merge(root);
        let files: Vec<_> = listed(status, merge)
            .map(|file| (file, wishes.shown(root, &file)))
            .collect();
        let row = |(file, staged): &(Listed<'_>, Staged)| {
            (self.change_row(root, file, *staged, merge)).of_kind(file_kind(&generated, file.path))
        };
        let count = files.len();
        let shown = &files[..count.min(MAX_FILES)];
        let is_merged = |(file, _): &&(Listed<'_>, Staged)| file.merged.is_some();
        let merged = files.iter().take_while(is_merged).count();
        let (merging, others) = shown.split_at(merged.min(shown.len()));
        let mut rows = Vec::new();
        if let Some(merge) = merge {
            let id = merge_row_id(root);
            let (unresolved, conflicts) = self.left(root, merge);
            let is_open = !selection.collapsed.contains(&id);
            let group = TreeNode {
                title: Some(merge.title.clone()),
                // The bar above the rows tells what is left of an operation.
                detail: (merge.operation.is_none()).then(|| left_to_merge(unresolved, conflicts)),
                check: together(files[..merged].iter().map(|(_, staged)| *staged)),
                ..TreeNode::folder(id, &merge.title, is_open, merging.iter().map(row).collect())
            };
            rows.push(group.of_kind(RowKind::Merge));
        }
        rows.extend(others.iter().map(row));
        let more = (count > shown.len())
            .then(|| format!("{} more changed files are not listed.", count - shown.len()));
        let limited =
            (status.limited).then(|| "Status limit reached: changes can be missing.".to_owned());
        let notes = [more, limited, filter_warning(status)];
        rows.extend(
            notes
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(index, note)| {
                    TreeNode::leaf(format!("{id}/note{index}"), note).of_kind(RowKind::Message)
                }),
        );
        let summary = match count {
            0 => "no changes".to_owned(),
            count => counted(count, "file"),
        };
        TreeNode {
            detail: Some(format!(
                "{} · {summary}",
                branch_name(status, merge.map(|merge| &**merge))
            )),
            title: Some(root.display().to_string()),
            check: together(files.iter().map(|(_, staged)| *staged)),
            ..TreeNode::folder(
                id.clone(),
                folder_name(root),
                !selection.collapsed.contains(&id),
                rows,
            )
            .of_kind(RowKind::Repository)
        }
    }

    /// The row of a review that marks what the user reviewed since an older
    /// commit, with the files that it shows below.
    fn review_row(
        &self,
        review: &review::Review,
        repos: &Repositories,
        selection: &ChangesSelection,
    ) -> Option<TreeNode> {
        let (root, model) = (&*review.root, review.marked()?);
        let (reviewed, count) = model.progress?;
        let id = format!("{REVIEW}{}", worktree_row_id(root));
        let generated = repos.generated(root, &self.workspace.open_projects());
        let changed = (model.files.iter()).filter(|file| file.change != FileChange::Unchanged);
        let rows = changed.filter_map(|file| {
            let path = file_id_path(&file.id)?;
            let row = file_row(
                format!("{REVIEW}{}", change_row_id(root, &path)),
                &path,
                file.old_path.as_deref().map(Path::new),
                Some(review::kind_of(file.change)),
                review.reviewed(file),
            );
            Some(row.of_kind(file_kind(&generated, &path)))
        });
        Some(TreeNode {
            detail: Some(format!("{reviewed} of {count} reviewed")),
            ..TreeNode::folder(
                id.clone(),
                format!("Since {}", model.bases[model.base].label),
                !selection.collapsed.contains(&id),
                rows.collect(),
            )
            .of_kind(RowKind::Review)
        })
    }

    pub(super) fn shown_state(&self, change: &Change) -> Staged {
        (self.wishes.borrow()).shown(&change.root, &change.listed())
    }

    /// How many changed files of the worktree at `root` have a part in the
    /// next commit.
    pub(super) fn count_staged(&self, root: &Path) -> usize {
        let repos = self.repositories.borrow();
        let wishes = self.wishes.borrow();
        let Some(Ok(status)) = repos.worktrees.get(root) else {
            return 0;
        };
        listed(status, repos.merge(root))
            .filter(|file| wishes.shown(root, file) != Staged::No)
            .count()
    }

    /// Puts changes into the next commit or takes them out of it. The rows
    /// show it at once, and the writes follow one after another. Unsaved
    /// edits are saved first, so that they are not left out. A file that Git
    /// could not merge stays as it is while there is something to decide in it.
    pub(super) fn ask_staged(
        &self,
        changes: Vec<Change>,
        staged: bool,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let wish = if staged { Staged::Yes } else { Staged::No };
        let is_alone = changes.len() == 1;
        for change in changes {
            if self.shown_state(&change) == wish {
                continue;
            }
            if staged {
                if let Some(reason) = self.undecided(&change, is_alone) {
                    cx.shell.set_status(reason);
                    continue;
                }
                save_exactly(&change.file(), cx)?;
            }
            let asked = Asked {
                write: match &change.merged {
                    _ if staged => Write::Add,
                    Some(_) => Write::Unresolve,
                    None => Write::Reset,
                },
                paths: change.paths(staged),
                progress: Progress::Waiting,
            };
            let mut wishes = self.wishes.borrow_mut();
            (wishes.0.entry(change.root).or_default()).insert(change.path, asked);
        }
        self.write_next(cx);
        Ok(())
    }

    /// Starts the next write that the checkboxes ask for: all files of one
    /// worktree that wait for the same. Files that are being saved have to
    /// wait. A file whose edits could not be saved is left as it was, its
    /// editor tells why, and a commit that waited for it is not made.
    pub(super) fn write_wishes(&self, cx: &mut CommandContext<'_>) {
        let unsaved = |file: &Path| {
            let session = open_document(cx.shell, file)?.provider.session()?;
            let status = session.status();
            (status.dirty || status.saving).then_some(status.saving)
        };
        let next = {
            let mut wishes = self.wishes.borrow_mut();
            for (root, files) in &mut wishes.0 {
                let count = files.len();
                files.retain(|path, asked| {
                    asked.progress != Progress::Waiting
                        || !asked.stages()
                        || unsaved(&root.join(path)) != Some(false)
                });
                if files.len() < count {
                    self.forget_next_commit();
                }
            }
            wishes.0.iter_mut().find_map(|(root, files)| {
                let mut ready: Vec<_> = (files.iter_mut())
                    .filter(|(path, asked)| {
                        asked.progress == Progress::Waiting
                            && !(asked.stages() && unsaved(&root.join(path)).is_some())
                    })
                    .map(|(_, asked)| asked)
                    .collect();
                let write = ready.first()?.write.clone();
                ready.retain(|asked| asked.write == write);
                for asked in &mut ready {
                    asked.progress = Progress::Writing;
                }
                let count = ready.len();
                let paths: Vec<_> = ready.into_iter().flat_map(|a| a.paths.clone()).collect();
                Some((root.clone(), write, count, paths))
            })
        };
        let Some((root, write, count, paths)) = next else {
            return;
        };
        let stages = write == Write::Add;
        let verb = if stages { "Staged" } else { "Unstaged" };
        let label = match count {
            1 => format!("{verb} file"),
            count => format!("{verb} {count} files"),
        };
        let write = WriteIndex {
            root: root.clone(),
            paths,
            write,
            expected: None,
        };
        let started = self.write(write, {
            let (root, label) = (root.clone(), label.clone());
            move |git, result, cx| git.finish_wishes(&root, &label, result.map(drop), cx)
        });
        if let Err(error) = started {
            self.finish_wishes(&root, &label, Err(error.to_string()), cx);
        }
    }

    fn finish_wishes(
        &self,
        root: &Path,
        label: &str,
        result: Result<(), String>,
        cx: &mut CommandContext<'_>,
    ) {
        let number = self.count_write();
        if result.is_err() {
            self.forget_next_commit();
        }
        if let Some(files) = self.wishes.borrow_mut().0.get_mut(root) {
            files.retain(|_, asked| asked.progress != Progress::Writing || result.is_ok());
            for asked in files.values_mut() {
                if asked.progress == Progress::Writing {
                    asked.progress = Progress::Written(number);
                }
            }
        }
        self.finish(root, result.map(|()| label), cx);
    }

    /// Highlights the change of the active document and opens the rows above it.
    pub(super) fn follow_document(&self, shell: &Shell) {
        let mut selection = self.selection.borrow_mut();
        if selection.follow.update(shell, &[VIEW]).is_none() {
            return;
        }
        let rows = selection.follow.path().and_then(|file| {
            // The user is in one of the lists when a review is in front.
            let (list, (root, path)) = (self.reviewed_file(shell, file))
                .map(|place| (REVIEW, place))
                .or_else(|| Some(("", self.listed_change(file)?)))?;
            let mut above = vec![format!("{list}{}", worktree_row_id(&root))];
            if list.is_empty()
                && let Some(merge) = self.repositories.borrow().merge(&root)
                && merge.files.contains_key(path.as_path())
            {
                above.push(merge_row_id(&root));
            }
            Some((above, format!("{list}{}", change_row_id(&root, &path))))
        });
        selection.follow.row = rows.map(|(above, row)| {
            for above in above {
                selection.collapsed.remove(&above);
            }
            row
        });
    }

    /// Shows the change of `file` in the review of its worktree.
    pub(crate) fn review_file(&self, file: &Path, shell: &mut Shell) -> Result<(), CommandError> {
        let (root, path) = (self.listed_change(file))
            .ok_or_else(|| CommandError::failed("The file has no changes"))?;
        review::open_review(shell, &root, Some(&path), None);
        Ok(())
    }

    /// The worktree and relative path of `file` if the view lists its change.
    fn listed_change(&self, file: &Path) -> Option<(PathBuf, PathBuf)> {
        let repos = self.repositories.borrow();
        let (root, status) = (repos.worktrees.iter())
            .filter(|(root, _)| file.starts_with(root))
            .max_by_key(|(root, _)| root.components().count())?;
        let path = file.strip_prefix(root).ok()?;
        listed(status.as_ref().ok()?, repos.merge(root))
            .take(MAX_FILES)
            .any(|changed| changed.path == path)
            .then(|| (root.clone(), path.to_owned()))
    }

    /// The row of a file with uncommitted changes. That of a file which waits for a
    /// decision of the user says what there is to decide.
    fn change_row(
        &self,
        root: &Path,
        file: &Listed<'_>,
        staged: Staged,
        merge: Option<&Arc<Merge>>,
    ) -> TreeNode {
        let mut row = file_row(
            change_row_id(root, file.path),
            file.path,
            file.status.renamed_from.as_deref(),
            file.kind(staged),
            staged,
        );
        match (file.merged, merge) {
            (Some(merged), Some(merge)) if staged != Staged::Yes => {
                let left = self.conflicts_in(&root.join(file.path), merged).len();
                let has_not = merged.has_file().iter().position(|has_file| !has_file);
                let left = match (has_not, left) {
                    (Some(side), _) => format!("not in {}", merge.sides[side]),
                    (None, 0) if merged.is_whole => "not a text".to_owned(),
                    (None, 0) => "no conflicts left".to_owned(),
                    (None, left) => counted(left, "conflict"),
                };
                add_detail(&mut row, [left]);
            }
            (Some(_), _) => {}
            (None, _) => row.actions.push(RowAction {
                command: CommandId::literal("git.discard-file"),
                args: None,
                icon: "undo-2",
                title: "Discard Changes",
            }),
        }
        row
    }
}

/// Adds `words` to the detail of a row. They stand at its end, because a narrow view
/// leaves out the start.
fn add_detail(row: &mut TreeNode, words: impl IntoIterator<Item = String>) {
    let parts: Vec<_> = row.detail.take().into_iter().chain(words).collect();
    row.detail = (!parts.is_empty()).then(|| parts.join(" · "));
}

/// Adds what modules count in files, such as open comments, to the row of a file or to
/// those below `row`.
fn add_counts(row: &mut TreeNode, shell: &Shell) {
    if let Some((root, Some(path))) = row_place(&row.id) {
        let file = root.join(path);
        add_detail(row, shell.file_counts(&file).map(FileCount::words));
    }
    for child in &mut row.children {
        add_counts(child, shell);
    }
}

/// The row of a changed file: its name first and then its folder, or the path
/// it had before.
fn file_row(
    id: String,
    path: &Path,
    from: Option<&Path>,
    kind: Option<Kind>,
    check: Staged,
) -> TreeNode {
    let name = path.file_name().unwrap_or(path.as_os_str());
    let folder = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty());
    let detail = match from {
        Some(from) => Some(format!("← {}", from.display())),
        None => folder.map(|folder| folder.display().to_string()),
    };
    let title = match from {
        Some(from) => format!("{} → {}", from.display(), path.display()),
        None => path.display().to_string(),
    };
    TreeNode {
        detail,
        title: Some(title),
        mark: kind.map(Kind::mark),
        check: Some(check),
        previews: true,
        ..TreeNode::leaf(id, name.to_string_lossy())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use retrowork_platform::Platform;

    use super::{
        super::tests::{await_git, changes_rows, platform, question, repositories, send},
        *,
    };
    use crate::{
        mutation::STALE,
        repository::tests::{git, init, stopped_git},
    };

    /// The Changes view of an open project in a repository.
    struct Fixture {
        platform: Platform,
        root: PathBuf,
        _directory: tempfile::TempDir,
    }

    impl Fixture {
        /// Commits a few files, calls `change` with the worktree, and opens it.
        fn new(change: impl FnOnce(&Path)) -> Self {
            Self::with(platform(), change)
        }

        /// The same in a `platform` with more modules.
        fn with(platform: Platform, change: impl FnOnce(&Path)) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            init(&root);
            for (key, value) in [
                ("user.name", "Fixture"),
                ("user.email", "fixture@example.invalid"),
                ("commit.gpgsign", "false"),
                ("core.hooksPath", ".git/hooks"),
            ] {
                git(&root, &["config", key, value]);
            }
            fs::create_dir(root.join("src")).unwrap();
            for name in ["src/a.txt", "b.txt", "gone.txt", "from.txt"] {
                fs::write(root.join(name), format!("{name}\none\ntwo\n")).unwrap();
            }
            git(&root, &["add", "."]);
            git(&root, &["commit", "-m", "Base"]);
            change(&root);
            let mut fixture = Self {
                platform,
                root,
                _directory: directory,
            };
            fixture.read();
            fixture
        }

        fn service(&self) -> Rc<Git> {
            self.platform.services().get::<Git>().unwrap()
        }

        /// Shows the state that Git has now.
        fn read(&mut self) {
            let repositories = repositories(std::slice::from_ref(&self.root));
            self.service().repositories.replace(repositories);
            let row = worktree_row_id(&self.root);
            send(&mut self.platform, ViewEvent::TreeSelect(row)).unwrap();
        }

        /// What a row shows, by the path of its file. The empty path is the
        /// row of the worktree.
        fn row(&self, path: &str) -> TreeNode {
            let id = self.id(path);
            let tree = changes_rows(&self.platform);
            let rows = tree.visible();
            let row = rows.iter().find(|(_, row)| row.id == id);
            (*row.unwrap_or_else(|| panic!("{path} is not listed")).1).clone()
        }

        fn id(&self, path: &str) -> String {
            if path.is_empty() {
                worktree_row_id(&self.root)
            } else {
                change_row_id(&self.root, Path::new(path))
            }
        }

        fn check(&mut self, path: &str) {
            let event = ViewEvent::TreeCheck(self.id(path));
            send(&mut self.platform, event).unwrap();
        }

        fn commit_button(&self) -> (String, bool) {
            let input = changes_rows(&self.platform).input.unwrap();
            (input.actions[0].label.clone(), input.actions[0].enabled)
        }

        fn submit(&mut self, message: &str) -> Result<(), CommandError> {
            changes_rows(&self.platform);
            let message = ViewEvent::InputSubmitted(message.into());
            send(&mut self.platform, message)
        }

        /// Waits until the checkboxes show what is in the index.
        fn settle(&mut self) {
            let service = self.service();
            await_git(&mut self.platform, |_| {
                service.idle().is_ok() && !service.wishes.borrow().unwritten()
            });
            service.wishes.borrow_mut().0.clear();
            self.read();
        }

        fn await_status(&mut self, text: &str) {
            await_git(&mut self.platform, |platform| {
                platform.shell().status().starts_with(text)
            });
        }

        fn git(&self, args: &[&str]) -> String {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&self.root)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
            String::from_utf8(output.stdout).unwrap()
        }
    }

    #[test]
    fn the_checkboxes_decide_what_a_commit_contains() {
        let mut changes = Fixture::new(|root| {
            fs::write(root.join("src/a.txt"), "new a\n").unwrap();
            fs::write(root.join("b.txt"), "new b\n").unwrap();
            fs::write(root.join("fresh.txt"), "fresh\n").unwrap();
            fs::remove_file(root.join("gone.txt")).unwrap();
            git(root, &["mv", "from.txt", "to.txt"]);
        });
        let shown: Vec<_> = (changes_rows(&changes.platform).visible().iter())
            .filter_map(|(_, row)| Some((row.display_label(), row.check?)))
            .skip(1)
            .collect();
        let row = |label: &str, check| (label.to_owned(), check);
        assert_eq!(
            shown,
            [
                row("b.txt [Modified]", Staged::No),
                row("fresh.txt [Untracked]", Staged::No),
                row("gone.txt [Deleted]", Staged::No),
                row("src/a.txt [Modified]", Staged::No),
                row("from.txt → to.txt [Renamed]", Staged::Yes),
            ]
        );
        let row = changes.row("src/a.txt");
        assert_eq!(
            (row.label.as_str(), row.detail.as_deref()),
            ("a.txt", Some("src"))
        );
        assert_eq!(changes.row("").check, Some(Staged::Partly));

        // A checkbox shows the wish at once, and a commit waits for the index.
        changes.check("src/a.txt");
        assert_eq!(changes.row("src/a.txt").check, Some(Staged::Yes));
        assert_eq!(changes.commit_button(), ("Commit 2 Files".into(), true));
        changes.submit("Say more\n\nBody\n").unwrap();
        changes.await_status("Created commit");
        assert_eq!(
            changes.git(&["log", "-1", "--format=%B"]).trim(),
            "Say more\n\nBody"
        );
        assert_eq!(changes.git(&["show", "HEAD:src/a.txt"]), "new a\n");
        assert_eq!(
            changes.git(&["status", "--porcelain"]),
            " M b.txt\n D gone.txt\n?? fresh.txt\n"
        );

        // Nothing is checked now, and Git is not asked for an empty commit.
        changes.settle();
        assert_eq!(changes.commit_button(), ("Commit".into(), false));
        let error = changes.submit("Too early").unwrap_err().to_string();
        assert!(error.contains("Check the files"), "{error}");

        // The checkbox of the worktree is about all files.
        changes.check("");
        assert_eq!(changes.commit_button(), ("Commit 3 Files".into(), true));
        changes.settle();
        assert_eq!(
            changes.git(&["status", "--porcelain"]),
            "M  b.txt\nA  fresh.txt\nD  gone.txt\n"
        );
        assert_eq!(changes.row("").check, Some(Staged::Yes));
        changes.check("fresh.txt");
        assert_eq!(changes.row("").check, Some(Staged::Partly));
        changes.check("");
        changes.check("");
        assert_eq!(changes.row("").check, Some(Staged::No));
        changes.settle();
        assert_eq!(
            changes.git(&["status", "--porcelain"]),
            " M b.txt\n D gone.txt\n?? fresh.txt\n"
        );
    }

    #[test]
    fn the_files_of_a_merge_are_a_group_and_a_commit_ends_it() {
        let mut changes = Fixture::new(|root| {
            git(root, &["switch", "-c", "topic"]);
            fs::write(root.join("b.txt"), "theirs\n").unwrap();
            fs::write(root.join("src/a.txt"), "theirs\n").unwrap();
            fs::remove_file(root.join("gone.txt")).unwrap();
            git(root, &["commit", "-a", "-m", "Theirs"]);
            git(root, &["switch", "main"]);
            fs::write(root.join("b.txt"), "ours\n").unwrap();
            fs::write(root.join("gone.txt"), "ours\n").unwrap();
            git(root, &["commit", "-a", "-m", "Ours"]);
            stopped_git(root, &["merge", "topic"]);
        });
        let shown = |changes: &Fixture| -> Vec<_> {
            let tree = changes_rows(&changes.platform);
            let rows = tree.visible().into_iter().skip(1);
            rows.map(|(_, row)| {
                (
                    row.display_label(),
                    row.detail.clone().unwrap_or_default(),
                    row.check.unwrap(),
                )
            })
            .collect()
        };
        let row = |label: &str, detail: &str, check| (label.to_owned(), detail.to_owned(), check);
        let staged = row("src/a.txt [Modified]", "src", Staged::Yes);
        assert_eq!(
            shown(&changes),
            [
                row("Merging topic into main", "", Staged::No),
                row("b.txt [Conflicted]", "1 conflict", Staged::No),
                row("gone.txt [Conflicted]", "not in topic", Staged::No),
                staged.clone(),
            ]
        );
        let bar = changes_rows(&changes.platform).bar.unwrap();
        assert_eq!(bar.summary.as_deref(), Some("1 conflict left"));
        assert!(!bar.actions[0].enabled && bar.actions[1].enabled);
        assert_eq!(changes.commit_button(), ("Commit Merge".into(), false));

        // The box of all files takes only what is decided.
        fs::write(changes.root.join("b.txt"), "decided\n").unwrap();
        changes.read();
        changes.check("");
        let status = changes.platform.shell().status();
        assert_eq!(status, "Take one side of gone.txt first");
        changes.settle();
        assert_eq!(
            shown(&changes)[1..],
            [
                row("b.txt [Modified]", "", Staged::Yes),
                row("gone.txt [Conflicted]", "not in topic", Staged::No),
                staged,
            ]
        );
        let error = changes.submit("Too early").unwrap_err().to_string();
        assert!(error.contains("1 file to resolve"), "{error}");
        changes.check("gone.txt");
        changes.settle();
        assert_eq!(changes.commit_button(), ("Commit Merge".into(), true));

        // Git has a message for it.
        let placeholder = changes_rows(&changes.platform).input.unwrap().placeholder;
        assert_eq!(placeholder, "Merge branch 'topic'");
        changes.submit("").unwrap();
        changes.await_status("Created commit");
        let log = changes.git(&["log", "-1", "--format=%P|%B"]);
        let (parents, message) = log.split_once('|').unwrap();
        assert_eq!(
            (parents.split(' ').count(), message.trim()),
            (2, "Merge branch 'topic'")
        );
        assert_eq!(changes.git(&["status", "--porcelain"]), "");
        changes.settle();
        let tree = changes_rows(&changes.platform);
        assert!(tree.bar.is_none() && tree.visible().len() == 1);
    }

    #[test]
    fn a_checked_file_is_saved_first() {
        let mut changes = Fixture::new(|root| {
            fs::write(root.join("src/a.txt"), "staged\n").unwrap();
            git(root, &["add", "."]);
            fs::write(root.join("b.txt"), "saved\n").unwrap();
        });
        let file = changes.root.join("b.txt");
        retrowork_editor::open_source_file(changes.platform.shell_mut(), &file);
        changes.platform.flush_requests().unwrap();
        let session =
            |platform: &Platform| open_document(platform.shell(), &file)?.provider.session();
        await_git(&mut changes.platform, |platform| {
            session(platform).is_some()
        });
        let session = session(&changes.platform).unwrap();
        session.edit("typed\n".into());
        changes.check("b.txt");
        changes.settle();
        assert_eq!(changes.git(&["show", ":b.txt"]), "typed\n");
        assert_eq!(fs::read_to_string(&file).unwrap(), "typed\n");

        // Edits that cannot be saved are not staged, and a commit without
        // them is not made.
        changes.check("b.txt");
        changes.settle();
        session.edit("typed again\n".into());
        fs::write(&file, "from outside\n").unwrap();
        changes.check("b.txt");
        changes.submit("Must not be made").unwrap();
        changes.settle();
        assert_eq!(changes.row("b.txt").check, Some(Staged::No));
        assert_eq!(changes.git(&["log", "-1", "--format=%s"]).trim(), "Base");
    }

    #[test]
    fn a_failed_write_takes_back_the_checkbox_and_the_commit() {
        let mut changes = Fixture::new(|root| {
            fs::write(root.join("b.txt"), "new b\n").unwrap();
            fs::write(root.join(".git/index.lock"), "").unwrap();
        });
        changes.check("b.txt");
        changes.submit("Must not be made").unwrap();
        await_git(&mut changes.platform, |platform| {
            platform.shell().status().contains("index.lock")
        });
        assert_eq!(changes.row("b.txt").check, Some(Staged::No));
        assert!(changes.service().idle().is_ok());
        assert_eq!(changes.git(&["log", "-1", "--format=%s"]).trim(), "Base");
    }

    impl Fixture {
        fn discard(&mut self, path: &str) {
            let select = ViewEvent::TreeSelect(self.id(path));
            send(&mut self.platform, select).unwrap();
            let discard = CommandId::literal("git.discard-file");
            self.platform.execute(&discard, None).unwrap();
        }

        /// The question that Discard Changes asks about the file at `path`.
        fn asked(&mut self, path: &str) -> retrowork_platform::Confirmation {
            self.discard(path);
            question(&mut self.platform)
        }

        /// The entries of the index, with their modes, ids and stages.
        fn index(&self) -> String {
            self.git(&["ls-files", "--stage"])
        }

        fn bytes(&self, path: &str) -> Option<Vec<u8>> {
            fs::read(self.root.join(path)).ok()
        }

        /// Makes Git fail when it writes a file, or lets it succeed again.
        fn break_checkout(&self, broken: bool) {
            let smudge = if broken { "false" } else { "cat" };
            fs::write(self.root.join(".git/info/attributes"), "* filter=test\n").unwrap();
            self.git(&["config", "filter.test.smudge", smudge]);
            self.git(&["config", "filter.test.clean", "cat"]);
            self.git(&["config", "filter.test.required", "true"]);
        }
    }

    #[test]
    fn a_discarded_change_is_gone_from_disk_and_index() {
        let mut changes = Fixture::new(|root| {
            fs::write(root.join("b.txt"), "staged\n").unwrap();
            fs::write(root.join("fresh.txt"), "fresh\n").unwrap();
            fs::remove_file(root.join("gone.txt")).unwrap();
            git(root, &["add", "."]);
            fs::write(root.join("b.txt"), "working\n").unwrap();
            // Out of the next commit, but still on disk.
            git(root, &["rm", "--cached", "from.txt"]);
        });
        for (path, question) in [
            ("b.txt", "What is staged of it will be lost, too."),
            ("fresh.txt", "Delete the new file"),
            ("from.txt", "Undo does not bring them back."),
        ] {
            let asked = changes.asked(path);
            let detail = &asked.question().detail;
            assert!(detail.contains(question), "{detail}");
            changes.platform.answer_confirmation(&asked, true);
            changes.settle();
        }
        changes.discard("gone.txt");
        changes.settle();
        assert_eq!(changes.git(&["status", "--porcelain"]), "");
        assert_eq!(changes.row("").check, None);
        assert_eq!(changes.row("").detail.as_deref(), Some("main · no changes"));
    }

    #[test]
    fn a_deleted_file_comes_back_as_it_was_staged() {
        let mut changes = Fixture::new(|root| {
            fs::write(root.join("b.txt"), "staged\n").unwrap();
            fs::write(root.join("fresh.bin"), b"new\0\xff").unwrap();
            git(root, &["mv", "from.txt", "to.txt"]);
            git(root, &["rm", "gone.txt"]);
            git(root, &["add", "."]);
            for name in ["b.txt", "fresh.bin", "to.txt"] {
                fs::remove_file(root.join(name)).unwrap();
            }
        });
        assert_eq!(
            changes.git(&["status", "--porcelain"]),
            "MD b.txt\nAD fresh.bin\nD  gone.txt\nRD from.txt -> to.txt\n"
        );
        let index = changes.index();
        for (path, bytes) in [
            ("b.txt", b"staged\n".as_slice()),
            ("fresh.bin", b"new\0\xff"),
            ("to.txt", b"from.txt\none\ntwo\n"),
        ] {
            changes.discard(path);
            changes.settle();
            assert_eq!(changes.bytes(path).as_deref(), Some(bytes), "{path}");
            assert_eq!(changes.index(), index, "{path}");
        }

        // Its deletion stays staged until the file is back.
        changes.break_checkout(true);
        changes.discard("gone.txt");
        await_git(&mut changes.platform, |platform| {
            platform.shell().status().contains("smudge filter")
        });
        assert_eq!(changes.bytes("gone.txt"), None);
        assert_eq!(changes.index(), index);
        changes.break_checkout(false);
        changes.settle();
        changes.discard("gone.txt");
        changes.settle();
        assert_eq!(changes.bytes("gone.txt").unwrap(), b"gone.txt\none\ntwo\n");
        assert!(!changes.git(&["status", "--porcelain"]).contains("gone"));
    }

    #[test]
    fn an_answer_does_not_hold_for_what_was_staged_after_the_question() {
        let mut changes = Fixture::new(|root| {
            fs::write(root.join("b.txt"), "staged\n").unwrap();
            git(root, &["add", "."]);
            fs::write(root.join("b.txt"), "working\n").unwrap();
        });
        let asked = changes.asked("b.txt");
        fs::write(changes.root.join("b.txt"), "staged again\n").unwrap();
        changes.git(&["add", "b.txt"]);
        fs::write(changes.root.join("b.txt"), "working\n").unwrap();
        let index = changes.index();
        changes.platform.answer_confirmation(&asked, true);
        changes.await_status(STALE);
        assert_eq!(changes.bytes("b.txt").unwrap(), b"working\n");
        assert_eq!(changes.index(), index);

        // The same when only the index is another one.
        changes.settle();
        let asked = changes.asked("b.txt");
        let blob = changes.git(&["rev-parse", "HEAD:src/a.txt"]);
        let entry = format!("100644,{},b.txt", blob.trim());
        changes.git(&["update-index", "--cacheinfo", &entry]);
        let index = changes.index();
        changes.platform.shell_mut().set_status("");
        changes.platform.answer_confirmation(&asked, true);
        changes.await_status(STALE);
        assert_eq!(changes.bytes("b.txt").unwrap(), b"working\n");
        assert_eq!(changes.index(), index);

        // When Git cannot write the file, both versions stay.
        changes.settle();
        changes.break_checkout(true);
        let asked = changes.asked("b.txt");
        changes.platform.answer_confirmation(&asked, true);
        await_git(&mut changes.platform, |platform| {
            platform.shell().status().contains("smudge filter")
        });
        assert_eq!(changes.bytes("b.txt").unwrap(), b"working\n");
        assert_eq!(changes.index(), index);
        changes.break_checkout(false);
        changes.settle();
        let asked = changes.asked("b.txt");
        changes.platform.answer_confirmation(&asked, true);
        changes.settle();
        assert_eq!(changes.git(&["status", "--porcelain"]), "");
    }

    #[test]
    fn an_edited_rename_is_not_discarded_as_a_new_file() {
        let mut changes = Fixture::new(|root| {
            git(root, &["mv", "from.txt", "to.txt"]);
            fs::write(root.join("to.txt"), "from.txt\none\ntwo\nthree\n").unwrap();
        });
        assert_eq!(
            changes.row("to.txt").display_label(),
            "from.txt → to.txt [Renamed]"
        );
        let select = ViewEvent::TreeSelect(changes.id("to.txt"));
        send(&mut changes.platform, select).unwrap();
        let discard = CommandId::literal("git.discard-file");
        let refusal = changes.platform.execute(&discard, None).unwrap_err();
        assert!(refusal.to_string().contains("Discard this rename"));
    }

    /// Counts two notes in the file that its command is told.
    struct Notes;

    impl Module for Notes {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.notes", "Notes", Version::new(0, 1, 0))
        }

        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            let id = CommandId::literal("notes.count");
            let command = id.clone();
            cx.register_command(CommandDefinition::new(id, "Count Notes", move |cx| {
                let file = cx.args.expect("a file")["file"].as_str().unwrap().into();
                let count = FileCount {
                    count: 2,
                    what: "note",
                    icon: "message-square",
                    tone: Tone::Muted,
                    command: command.clone(),
                };
                cx.set_file_counts(BTreeMap::from([(file, count)]))
            }))
        }
    }

    #[test]
    fn a_row_ends_with_what_another_module_counts_in_its_file() {
        let platform = Platform::builder()
            .module(retrowork_editor::EditorModule)
            .module(retrowork_projects::ProjectsModule::default())
            .module(GitModule)
            .module(Notes)
            .build();
        let mut changes = Fixture::with(platform, |root| {
            fs::write(root.join("src/a.txt"), "new a\n").unwrap();
        });
        assert_eq!(changes.row("src/a.txt").detail.as_deref(), Some("src"));

        let args = serde_json::json!({ "file": changes.root.join("src/a.txt") });
        let count = CommandId::literal("notes.count");
        changes.platform.execute(&count, Some(&args)).unwrap();
        assert_eq!(
            changes.row("src/a.txt").detail.as_deref(),
            Some("src · 2 notes")
        );
    }
}
