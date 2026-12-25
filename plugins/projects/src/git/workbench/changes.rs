//! The Changes view: every file that differs from the last commit, with a
//! checkbox that puts it into the next one, below the field for the message.
//! The files of a review since an older commit follow, each with a checkbox
//! that tells whether the user reviewed it.

use retrowork_platform::{CommandDefinition, FocusTarget, RowAction, review::FileChange};

use super::{
    review::{Progress, open_document, save_exactly},
    *,
};
use crate::git::{mutation, repository::FileStatus};

/// The most files listed for one worktree. The checkbox of the worktree is
/// about all of them.
const MAX_FILES: usize = 500;

/// The ids of the rows of a review start with this. The rest names the place
/// as the id of a row above them does.
const REVIEW: &str = "review/";

/// A changed file of a worktree.
pub(super) struct Change {
    pub(super) root: PathBuf,
    /// Relative to the root.
    pub(super) path: PathBuf,
    pub(super) status: FileStatus,
}

impl Change {
    pub(super) fn file(&self) -> PathBuf {
        self.root.join(&self.path)
    }

    /// The entries of the index that staging the change, or taking it back,
    /// is about. A rename has two.
    fn paths(&self, staged: bool) -> Vec<PathBuf> {
        let side = if staged {
            self.status.unstaged
        } else {
            self.status.staged
        };
        let from = (self.status.renamed_from.clone()).filter(|_| side == Some(Kind::Renamed));
        std::iter::once(self.path.clone()).chain(from).collect()
    }
}

/// What the user asked for with the checkbox of a file. Its row shows this
/// until the status that was read after the write takes its place.
struct Asked {
    staged: bool,
    paths: Vec<PathBuf>,
    progress: Progress,
}

impl Asked {
    fn shown(&self) -> Staged {
        if self.staged { Staged::Yes } else { Staged::No }
    }
}

/// The files with such a wish, by worktree.
#[derive(Default)]
pub(super) struct Wishes(BTreeMap<PathBuf, BTreeMap<PathBuf, Asked>>);

impl Wishes {
    /// How much of the change of a file is in the next commit, once what the
    /// user asked for is done.
    fn shown(&self, root: &Path, path: &Path, status: &FileStatus) -> Staged {
        (self.0.get(root).and_then(|files| files.get(path)))
            .map_or_else(|| status.in_index(), Asked::shown)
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

fn changed_files(status: &Status) -> impl Iterator<Item = (&PathBuf, &FileStatus, Kind)> {
    (status.files.iter()).filter_map(|(path, file)| Some((path, file, file.change()?)))
}

pub(super) fn worktree_row_id(root: &Path) -> String {
    format!("repo:{}", navigation::file_id(root))
}

pub(super) fn change_row_id(root: &Path, path: &Path) -> String {
    let root = navigation::file_id(root);
    format!("change:{}:{root}:{}", root.len(), navigation::file_id(path))
}

/// The worktree of a row, and the file if it is the row of one. The file may
/// be unchanged by now.
pub(super) fn row_place(id: &str) -> Option<(PathBuf, Option<PathBuf>)> {
    change_place(id.strip_prefix(REVIEW).unwrap_or(id))
}

/// The same for a row that stands for uncommitted changes.
fn change_place(id: &str) -> Option<(PathBuf, Option<PathBuf>)> {
    if let Some(root) = id.strip_prefix("repo:") {
        return Some((navigation::file_id_path(root)?.into_owned(), None));
    }
    let (length, paths) = id.strip_prefix("change:")?.split_once(':')?;
    let (root, path) = paths.split_at_checked(length.parse().ok()?)?;
    let root = navigation::file_id_path(root)?.into_owned();
    let path = navigation::file_id_path(path.strip_prefix(':')?)?.into_owned();
    Some((root, Some(path)))
}

pub(super) fn folder_name(root: &Path) -> String {
    let name = root.file_name().unwrap_or(root.as_os_str());
    name.to_string_lossy().into_owned()
}

/// A worktree whose changes cannot be told.
fn failed_row(root: &Path, error: &str) -> TreeNode {
    let id = format!("error:{}", navigation::file_id(root));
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
        let Some(Ok(status)) = self.worktrees.get(&root) else {
            return Vec::new();
        };
        changed_files(status)
            .filter(|(file, ..)| path.as_ref().is_none_or(|path| path == *file))
            .map(|(path, status, _)| Change {
                root: root.clone(),
                path: path.clone(),
                status: status.clone(),
            })
            .collect()
    }

    /// The uncommitted change of a row.
    pub(super) fn change(&self, id: &str) -> Option<Change> {
        let (root, path) = change_place(id)?;
        let path = path?;
        let status = (self.worktrees.get(&root)?.as_ref().ok()?.files).get(&path)?;
        status.change()?;
        Some(Change {
            status: status.clone(),
            root,
            path,
        })
    }

    /// The folders with generated files, relative to the worktree at `root`.
    fn generated(&self, root: &Path, projects: &[crate::OpenProject]) -> Vec<PathBuf> {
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
    fn content(&self, _: &Shell) -> ViewContent {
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
        let (selected, follows) = (selection.follow).shown(VIEW, selection.selected.as_deref());
        ViewContent::Tree(TreeModel {
            roots,
            selected,
            follows,
            input: self.commit_input(),
            empty_hint: "Open a project inside a Git worktree.".into(),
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
            MenuId::literal(retrowork_platform::core::MENU_VIEW),
            "git-changes",
            "Git Changes",
            command.clone(),
            None,
            165,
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
        let shown = |path: &Path, file: &FileStatus| wishes.shown(root, path, file);
        let mut rows: Vec<_> = changed_files(status)
            .take(MAX_FILES)
            .map(|(path, file, kind)| {
                let row = change_row(root, path, file, kind, shown(path, file));
                row.of_kind(navigation::file_kind(&generated, path))
            })
            .collect();
        let count = changed_files(status).count();
        let more = (count > rows.len())
            .then(|| format!("{} more changed files are not listed.", count - rows.len()));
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
            1 => "1 file".to_owned(),
            count => format!("{count} files"),
        };
        TreeNode {
            detail: Some(format!("{} · {summary}", status.branch)),
            title: Some(root.display().to_string()),
            check: together(changed_files(status).map(|(path, file, _)| shown(path, file))),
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
            let path = navigation::file_id_path(&file.id)?;
            let row = file_row(
                format!("{REVIEW}{}", change_row_id(root, &path)),
                &path,
                file.old_path.as_deref().map(Path::new),
                review::kind_of(file.change),
                review.reviewed(file),
            );
            Some(row.of_kind(navigation::file_kind(&generated, &path)))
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
        (self.wishes.borrow()).shown(&change.root, &change.path, &change.status)
    }

    /// How many changed files of the worktree at `root` have a part in the
    /// next commit.
    pub(super) fn count_staged(&self, root: &Path) -> usize {
        let repos = self.repositories.borrow();
        let wishes = self.wishes.borrow();
        let Some(Ok(status)) = repos.worktrees.get(root) else {
            return 0;
        };
        changed_files(status)
            .filter(|(path, file, _)| wishes.shown(root, path, file) != Staged::No)
            .count()
    }

    /// Puts changes into the next commit or takes them out of it. The rows
    /// show it at once, and the writes follow one after another. Unsaved
    /// edits are saved first, so that they are not left out.
    pub(super) fn ask_staged(
        &self,
        changes: Vec<Change>,
        staged: bool,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let wish = if staged { Staged::Yes } else { Staged::No };
        for change in changes {
            if self.shown_state(&change) == wish {
                continue;
            }
            if staged {
                save_exactly(&change.file(), cx)?;
            }
            let asked = Asked {
                staged,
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
                        || !asked.staged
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
                            && !(asked.staged && unsaved(&root.join(path)).is_some())
                    })
                    .map(|(_, asked)| asked)
                    .collect();
                let staged = ready.first()?.staged;
                ready.retain(|asked| asked.staged == staged);
                for asked in &mut ready {
                    asked.progress = Progress::Writing;
                }
                let count = ready.len();
                let paths: Vec<_> = ready.into_iter().flat_map(|a| a.paths.clone()).collect();
                Some((root.clone(), staged, count, paths))
            })
        };
        let Some((root, staged, count, paths)) = next else {
            return;
        };
        let verb = if staged { "Staged" } else { "Unstaged" };
        let label = match count {
            1 => format!("{verb} file"),
            count => format!("{verb} {count} files"),
        };
        let task = self.actions.write_task.clone();
        let worktree = root.clone();
        let started = self.work(move || mutation::files(&task, &worktree, &paths, staged), {
            let (root, label) = (root.clone(), label.clone());
            move |git, result, cx| git.finish_wishes(&root, &label, result, cx)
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
        let identities = self.repositories.borrow().linked_files(root);
        self.finish(root, identities.as_deref(), result.map(|()| label), cx);
    }

    /// Highlights the change of the active document and opens the row above it.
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
            let above = format!("{list}{}", worktree_row_id(&root));
            Some((above, format!("{list}{}", change_row_id(&root, &path))))
        });
        selection.follow.row = rows.map(|(above, row)| {
            selection.collapsed.remove(&above);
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
        changed_files(status.as_ref().ok()?)
            .take(MAX_FILES)
            .any(|(changed, ..)| changed == path)
            .then(|| (root.clone(), path.to_owned()))
    }
}

/// The row of a file with uncommitted changes.
fn change_row(root: &Path, path: &Path, file: &FileStatus, kind: Kind, staged: Staged) -> TreeNode {
    TreeNode {
        actions: vec![RowAction {
            command: CommandId::literal("git.discard-file"),
            args: None,
            icon: "undo-2",
            title: "Discard Changes",
        }],
        ..file_row(
            change_row_id(root, path),
            path,
            file.renamed_from.as_deref(),
            kind,
            staged,
        )
    }
}

/// The row of a changed file: its name first and then its folder, or the path
/// it had before.
fn file_row(id: String, path: &Path, from: Option<&Path>, kind: Kind, check: Staged) -> TreeNode {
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
        mark: Some(kind.mark()),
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
        super::tests::{await_git, changes_rows, platform, send},
        *,
    };
    use crate::git::repository::tests::{git, init};

    /// The Changes view of an open project in a repository.
    struct Fixture {
        platform: Platform,
        root: PathBuf,
        _directory: tempfile::TempDir,
    }

    impl Fixture {
        /// Commits a few files, calls `change` with the worktree, and opens it.
        fn new(change: impl FnOnce(&Path)) -> Self {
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
                platform: platform(),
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
            let repositories = Repositories::read(std::slice::from_ref(&self.root));
            *self.service().repositories.borrow_mut() = Arc::new(repositories);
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

    #[test]
    fn a_discarded_change_is_gone_from_disk_and_index() {
        let mut changes = Fixture::new(|root| {
            fs::write(root.join("b.txt"), "staged\n").unwrap();
            fs::write(root.join("fresh.txt"), "fresh\n").unwrap();
            fs::remove_file(root.join("gone.txt")).unwrap();
            git(root, &["add", "."]);
            fs::write(root.join("b.txt"), "working\n").unwrap();
        });
        let discard = CommandId::literal("git.discard-file");
        for (path, question) in [
            ("b.txt", Some("This cannot be undone.")),
            ("fresh.txt", Some("Delete the new file")),
            ("gone.txt", None),
        ] {
            let event = ViewEvent::TreeSelect(changes.id(path));
            send(&mut changes.platform, event).unwrap();
            changes.platform.execute(&discard, None).unwrap();
            if let Some(question) = question {
                let mut asked = None;
                let deadline = Instant::now() + Duration::from_secs(5);
                while asked.is_none() && Instant::now() < deadline {
                    changes.platform.pump();
                    asked = changes.platform.shell_mut().take_confirmation();
                    thread::sleep(Duration::from_millis(5));
                }
                let asked = asked.expect("a question");
                let detail = &asked.question().detail;
                assert!(detail.contains(question), "{detail}");
                changes.platform.answer_confirmation(&asked, true);
            }
            changes.settle();
        }
        assert_eq!(changes.git(&["status", "--porcelain"]), "");
        assert_eq!(changes.row("").check, None);
        assert_eq!(changes.row("").detail.as_deref(), Some("main · no changes"));
    }
}
