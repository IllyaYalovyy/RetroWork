//! Routes Git writes from the Changes tree, comparison and commit field.

use std::cell::Cell;

use retrowork_platform::{
    CommandDefinition, Completion, InputAction, InputModel, MenuContext, ModuleResource, Question,
    document_file::FileIdentity,
    task::{self, TaskEvent, TaskHandle},
};

use super::*;
use crate::git::mutation::{self, HunkSelection, STALE, WriteTask};

const MAX_MESSAGE_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub(super) struct Actions {
    pub(super) busy: Cell<bool>,
    pub(super) process: RefCell<Option<TaskHandle>>,
    worker: RefCell<Option<thread::JoinHandle<()>>>,
    write_task: WriteTask,
    input_root: RefCell<Option<PathBuf>>,
    input_revision: Cell<u64>,
    drafts: RefCell<BTreeMap<PathBuf, String>>,
}

impl Actions {
    pub(super) fn new(inbox: Inbox) -> Self {
        Self {
            write_task: WriteTask::new(inbox),
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    StageFile,
    UnstageFile,
    DiscardFile,
    StageHunk,
    UnstageHunk,
    DiscardHunk,
    StagedPatch,
}

impl Action {
    const ALL: [(Self, &'static str, &'static str); 7] = [
        (Self::StageFile, "stage-file", "Stage File"),
        (Self::UnstageFile, "unstage-file", "Unstage File"),
        (Self::DiscardFile, "discard-file", "Discard Changes"),
        (Self::StageHunk, "stage-hunk", "Stage Hunk"),
        (Self::UnstageHunk, "unstage-hunk", "Unstage Hunk"),
        (Self::DiscardHunk, "discard-hunk", "Discard Hunk"),
        (Self::StagedPatch, "staged-patch", "Review Staged Hunks"),
    ];

    fn file(self) -> bool {
        matches!(
            self,
            Self::StageFile | Self::UnstageFile | Self::DiscardFile
        )
    }
}

impl Git {
    pub(super) fn contribute_actions(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        for (order, (action, name, label)) in Action::ALL.into_iter().enumerate() {
            let id = CommandId::new(&format!("git.{name}")).expect("valid Git command ID");
            let git = self.clone();
            let available = self.clone();
            let command = CommandDefinition::new(id.clone(), label, move |cx| git.act(action, cx))
                .available_when(move |shell, _, _| {
                    available
                        .action_target(action, shell)
                        .map(|_| ())
                        .map_err(|error| error.to_string())
                });
            cx.register_command(if action.file() {
                command.hide_when_unavailable()
            } else {
                command
            })?;
            if action.file() {
                cx.context_menu_item(
                    MenuContext::TreeNode(ViewId::literal(VIEW)),
                    name,
                    label,
                    id,
                    None,
                    170 + order as i32,
                )?;
            } else {
                cx.menu_item(
                    MenuId::literal(retrowork_platform::core::MENU_VIEW),
                    name,
                    label,
                    id,
                    None,
                    170 + order as i32,
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn commit_input(&self, shell: &Shell) -> Option<InputModel> {
        let root = self.commit_root()?;
        let dirty = dirty_paths(
            shell,
            &root,
            self.repositories.borrow().linked_files(&root).as_deref(),
        );
        let mut input_root = self.actions.input_root.borrow_mut();
        if input_root.as_ref() != Some(&root) {
            *input_root = Some(root.clone());
            self.actions
                .input_revision
                .set(self.actions.input_revision.get() + 1);
        }
        Some(InputModel {
            initial_text: self
                .actions
                .drafts
                .borrow()
                .get(&root)
                .cloned()
                .unwrap_or_default(),
            revision: self.actions.input_revision.get(),
            caption: Some(format!(
                "Commit to {}{}",
                root.file_name()
                    .unwrap_or(root.as_os_str())
                    .to_string_lossy(),
                if dirty.is_empty() {
                    ""
                } else {
                    " · Unsaved text excluded"
                }
            )),
            placeholder: "Commit message".into(),
            clear_on_submit: false,
            actions: [("commit", "Commit"), ("amend", "Amend")]
                .into_iter()
                .map(|(id, label)| InputAction {
                    id,
                    label,
                    enabled: !self.actions.busy.get(),
                })
                .collect(),
        })
    }

    pub(super) fn edit_commit_message(&self, text: String) {
        if let Some(root) = self.actions.input_root.borrow().clone() {
            let mut drafts = self.actions.drafts.borrow_mut();
            if text.len() <= MAX_MESSAGE_BYTES {
                drafts.insert(root, text);
            } else {
                drafts.remove(&root);
            }
        }
    }

    pub(super) fn retain_commit_drafts(&self, repositories: &Repositories) {
        self.actions
            .drafts
            .borrow_mut()
            .retain(|root, _| repositories.worktrees.contains_key(root));
    }

    fn clear_commit_draft(&self, root: &Path, submitted: &str) {
        let mut drafts = self.actions.drafts.borrow_mut();
        if drafts.get(root).is_some_and(|draft| draft == submitted) {
            drafts.remove(root);
            if self.actions.input_root.borrow().as_deref() == Some(root) {
                self.actions
                    .input_revision
                    .set(self.actions.input_revision.get() + 1);
            }
        }
    }

    fn commit_root(&self) -> Option<PathBuf> {
        let repos = self.repositories.borrow();
        let selected = self.selection.borrow();
        if let Some(row) = selected.selected.as_deref() {
            if let Some(target) = repos.change_target(row) {
                return Some(target.root);
            }
            let key = row
                .strip_prefix("repo:")
                .or_else(|| row.strip_prefix("Staged:"))
                .or_else(|| row.strip_prefix("Unstaged:"));
            if let Some(root) = key.and_then(navigation::file_id_path)
                && repos
                    .worktrees
                    .get(root.as_ref())
                    .is_some_and(Result::is_ok)
            {
                return Some(root.into_owned());
            }
            // A completed operation can remove the selected file row.
            if let Some(root) = change_root(row)
                && repos.worktrees.get(&root).is_some_and(Result::is_ok)
            {
                return Some(root);
            }
        }
        let project = self.workspace.project()?;
        repos
            .worktree_for_project(&project.root)
            .map(|(root, _)| root.to_owned())
    }

    pub(super) fn commit(
        &self,
        amend: bool,
        message: &str,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.idle()?;
        let root = self
            .commit_root()
            .ok_or_else(|| CommandError::failed("Select a Git worktree"))?;
        if message.trim().is_empty() || message.contains('\0') {
            return Err(CommandError::failed("Enter a commit message"));
        }
        if message.len() > MAX_MESSAGE_BYTES {
            return Err(CommandError::failed("The commit message exceeds 64 KiB"));
        }
        if self.actions.input_root.borrow().as_ref() != Some(&root) {
            return Err(CommandError::failed(
                "Wait for the commit field to show the selected worktree",
            ));
        }
        let input = mutation::input_file(message.as_bytes()).map_err(CommandError::failed)?;
        let message = message.to_owned();
        self.edit_commit_message(message.clone());
        let mut spec =
            mutation::git(&root).args(["commit", "--file", &input.path().to_string_lossy()]);
        if amend {
            spec.args.push("--amend".into());
        }
        spec.merge_output = true;
        let inbox = self.inbox.clone();
        let identities = self.repositories.borrow().linked_files(&root);
        let task = task::spawn(&spec, move |event| {
            // The file must survive until Git and its hooks have finished reading it.
            let _message = &input;
            let completion: Completion =
                match event {
                    TaskEvent::Output(batch) => Box::new(move |cx| {
                        cx.shell
                            .output()
                            .extend(batch.lines.into_iter().map(|line| {
                                retrowork_platform::TextLine {
                                    text: line.text,
                                    tone: Tone::Normal,
                                }
                            }));
                    }),
                    TaskEvent::Finished { outcome, .. } => {
                        let root = root.clone();
                        let message = message.clone();
                        let identities = identities.clone();
                        let label = if amend {
                            "Amended commit"
                        } else {
                            "Created commit"
                        };
                        Box::new(move |cx| {
                            if let Some(git) = cx.services.get::<Git>() {
                                git.actions.process.borrow_mut().take();
                                let result = if outcome.succeeded() {
                                    git.clear_commit_draft(&root, &message);
                                    Ok(label)
                                } else {
                                    cx.shell.show_view(ViewId::literal(
                                        retrowork_platform::core::VIEW_OUTPUT,
                                    ));
                                    Err(format!("Git commit failed ({outcome:?}). See Output."))
                                };
                                git.finish(&root, identities.as_deref(), result, cx);
                            }
                        })
                    }
                };
            let _ = inbox.post_blocking(completion);
        })
        .map_err(CommandError::failed)?;
        self.actions.busy.set(true);
        *self.actions.process.borrow_mut() = Some(task);
        cx.shell.set_status(if amend {
            "Amending commit…"
        } else {
            "Creating commit…"
        });
        Ok(())
    }

    pub(super) fn idle(&self) -> Result<(), CommandError> {
        if self.actions.busy.get() {
            Err(CommandError::failed("Another Git operation is in progress"))
        } else {
            Ok(())
        }
    }

    fn action_target(&self, action: Action, shell: &Shell) -> Result<Target, CommandError> {
        self.idle()?;
        let target = if action.file() {
            let selection = self.selection.borrow();
            (selection.follow)
                .highlighted(selection.selected.as_deref())
                .and_then(|row| self.repositories.borrow().change_target(row))
        } else {
            self.comparison_target(shell)
        }
        .ok_or_else(|| CommandError::failed("Select a change first"))?;
        if target.staged
            != matches!(
                action,
                Action::UnstageFile | Action::UnstageHunk | Action::StagedPatch
            )
        {
            return Err(CommandError::failed(if target.staged {
                "Select an unstaged change"
            } else {
                "Select a staged change"
            }));
        }
        match action {
            Action::StageHunk | Action::DiscardHunk => {
                self.with_working_hunk(shell, |_| ())?;
            }
            Action::UnstageHunk => {
                self.staged_hunk(shell)?;
            }
            _ => {}
        }
        Ok(target)
    }

    fn act(&self, action: Action, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let target = self.action_target(action, cx.shell)?;
        if action == Action::StagedPatch {
            return self.open_staged_patch(cx);
        }
        if matches!(action, Action::DiscardFile | Action::DiscardHunk) {
            let expected = if action == Action::DiscardHunk {
                Some(self.working_hunk(cx.shell)?)
            } else {
                None
            };
            return self.prepare_discard(target, expected, cx);
        }
        let hunk = match action {
            Action::StageHunk => Some(self.working_hunk(cx.shell)?),
            _ => None,
        };
        let staged = if action == Action::UnstageHunk {
            Some(self.staged_hunk(cx.shell)?)
        } else {
            None
        };
        let root = target.root.clone();
        let identities = self.repositories.borrow().linked_files(&root);
        let task = self.actions.write_task.clone();
        self.work(
            cx,
            move || {
                let label = match action {
                    Action::StageFile | Action::UnstageFile => {
                        mutation::file(&task, &target)?;
                        if target.staged {
                            "Unstaged file"
                        } else {
                            "Staged file"
                        }
                    }
                    Action::StageHunk => {
                        let expected = hunk.as_ref().expect("working hunk captured");
                        mutation::index_hunk(
                            &task,
                            &target,
                            HunkSelection::Working(expected.as_bytes()),
                        )?;
                        "Staged hunk"
                    }
                    Action::UnstageHunk => {
                        let (snapshot, index) = staged.expect("staged hunk captured");
                        mutation::index_hunk(
                            &task,
                            &target,
                            HunkSelection::Staged {
                                snapshot: &snapshot,
                                hunk: index,
                            },
                        )?;
                        "Unstaged hunk"
                    }
                    _ => unreachable!("dispatched above"),
                };
                Ok(label)
            },
            move |git, result, cx| git.finish(&root, identities.as_deref(), result, cx),
        )
    }

    fn prepare_discard(
        &self,
        target: Target,
        expected: Option<String>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        discard_guard(cx.shell, &target)?;
        let request = target.clone();
        let single = expected.is_some();
        self.work(
            cx,
            move || {
                let snapshot = mutation::diff(&request, single)?;
                if snapshot.is_empty() {
                    return Err(STALE.into());
                }
                let hunk = expected
                    .map(|expected| {
                        let patch = mutation::discard_hunk(&snapshot, expected.as_bytes())?;
                        let range = expected.lines().next().ok_or(STALE)?.to_owned();
                        Ok::<_, String>((patch, range))
                    })
                    .transpose()?;
                Ok((snapshot, hunk))
            },
            move |git, result, cx| {
                git.actions.busy.set(false);
                let result = result
                    .map_err(CommandError::failed)
                    .and_then(|(snapshot, patch)| git.confirm_discard(target, snapshot, patch, cx));
                if let Err(error) = result {
                    cx.shell.set_status(error.to_string());
                    git.refresh_after_write(cx);
                }
            },
        )
    }

    fn confirm_discard(
        &self,
        target: Target,
        snapshot: Vec<u8>,
        hunk: Option<(Vec<u8>, String)>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        discard_guard(cx.shell, &target)?;
        let detail = match hunk.as_ref() {
            Some((_, range)) => {
                format!(
                    "Discard the working hunk {range} in {}? These saved changes will be lost.",
                    target.root.join(&target.path).display()
                )
            }
            None => {
                let path = target.root.join(&target.path);
                if target.kind == Kind::Untracked {
                    format!(
                        "Delete the untracked file {}? Its entire contents will be lost.",
                        path.display()
                    )
                } else {
                    format!(
                        "Discard all unstaged changes in {}? The working file will match the index.",
                        path.display()
                    )
                }
            }
        };
        cx.confirm_action(
            Question {
                kind: "git-discard",
                title: "Discard Changes".into(),
                detail,
                agree: "Discard",
            },
            move |cx| {
                let git = cx
                    .services
                    .get::<Git>()
                    .ok_or_else(|| CommandError::failed("Git service unavailable"))?;
                git.idle()?;
                let (path, identity) = discard_guard(cx.shell, &target)?;
                let lease = cx
                    .shell
                    .reserve_edit(vec![(path.clone(), identity)])
                    .ok_or_else(|| CommandError::failed("A workspace edit is in progress"))?;
                for session in sessions_for_file(cx.shell, &path, identity) {
                    session
                        .protect_edits(&lease)
                        .map_err(CommandError::failed)?;
                }
                let root = target.root.clone();
                let identities = git.repositories.borrow().linked_files(&root);
                git.work(
                    cx,
                    move || {
                        let single = hunk.is_some();
                        if mutation::diff(&target, single)? != snapshot {
                            return Err(STALE.into());
                        }
                        let patch = hunk
                            .as_ref()
                            .map_or(snapshot.as_slice(), |(patch, _)| patch);
                        mutation::apply(&target, patch, single)?;
                        Ok(if single {
                            "Discarded hunk"
                        } else {
                            "Discarded file changes"
                        })
                    },
                    move |git, result, cx| {
                        drop(lease);
                        git.finish(&root, identities.as_deref(), result, cx);
                    },
                )
            },
        )
        .map_err(CommandError::failed)
    }

    /// Serializes writes and confirmation preparation, leaving the UI responsive.
    pub(super) fn work<T: Send + 'static>(
        &self,
        cx: &mut CommandContext<'_>,
        run: impl FnOnce() -> Result<T, String> + Send + 'static,
        complete: impl FnOnce(&Git, Result<T, String>, &mut CommandContext<'_>) + Send + 'static,
    ) -> Result<(), CommandError> {
        self.idle()?;
        let inbox = self.inbox.clone();
        let worker = thread::Builder::new()
            .name("retrowork-git-action".into())
            .spawn(move || {
                let result = run();
                let _ = inbox.post_blocking(Box::new(move |cx| {
                    if let Some(git) = cx.services.get::<Git>() {
                        complete(&git, result, cx);
                    }
                }));
            })
            .map_err(|error| CommandError::failed(format!("Cannot start Git action: {error}")))?;
        *self.actions.worker.borrow_mut() = Some(worker);
        self.actions.busy.set(true);
        cx.shell.set_status("Checking Git change…");
        Ok(())
    }

    fn finish(
        &self,
        root: &Path,
        identities: Option<&[FileIdentity]>,
        result: Result<&str, String>,
        cx: &mut CommandContext<'_>,
    ) {
        self.actions.busy.set(false);
        let dirty = dirty_paths(cx.shell, root, identities);
        let message = match result {
            Ok(label) if dirty.is_empty() => label.to_owned(),
            Ok(label) => format!(
                "{label}. Staged content may differ from unsaved editor text in {}.",
                dirty.join(", ")
            ),
            Err(error) => {
                cx.shell.output().append(&error, Tone::Error);
                error
            }
        };
        cx.shell.set_status(message);
        self.refresh_after_write(cx);
    }

    pub(super) fn refresh_after_write(&self, cx: &mut CommandContext<'_>) {
        self.invalidate_review();
        self.update_documents(cx);
        self.document_saved(Path::new(""), cx);
    }
}

impl ModuleResource for Git {
    fn shutdown(&self) {
        self.actions.write_task.cancel();
        drop(self.begin_shutdown());
    }

    fn begin_shutdown(&self) -> Option<retrowork_platform::ShutdownWorker> {
        // The platform closes the inbox before joining this worker, so an
        // undelivered completion cannot keep the worker or index lock alive.
        let worker = self.actions.worker.borrow_mut().take();
        let Some(process) = self.actions.process.borrow_mut().take() else {
            return worker.map(Into::into);
        };
        if self.sync.running() {
            process.cancel();
        }
        let fetch_finished = self.sync.fetch_finished.borrow_mut().take();
        Some(
            thread::spawn(move || {
                if let Some(worker) = worker {
                    let _ = worker.join();
                }
                while !process.is_finished() {
                    thread::sleep(Duration::from_millis(10));
                }
                if let Some(finished) = fetch_finished {
                    let _ = finished.recv();
                }
            })
            .into(),
        )
    }
}

fn change_root(row: &str) -> Option<PathBuf> {
    let (_, encoded) = row.split_once(':')?;
    let (length, paths) = encoded.split_once(':')?;
    let (root, _) = paths.split_at_checked(length.parse().ok()?)?;
    Some(navigation::file_id_path(root)?.into_owned())
}

pub(super) fn dirty_paths(
    shell: &Shell,
    root: &Path,
    identities: Option<&[FileIdentity]>,
) -> Vec<String> {
    shell
        .documents()
        .iter()
        .filter_map(|document| {
            let session = document.provider.session()?;
            let path = session.backing_path()?;
            let status = session.status();
            if !status.dirty && !status.saving {
                return None;
            }
            // An incomplete scan cannot rule out an alias of a tracked file.
            let relevant = worktree_file(&path, session.file_identity(), root, identities);
            relevant.then(|| {
                path.strip_prefix(root)
                    .unwrap_or(&path)
                    .display()
                    .to_string()
            })
        })
        .collect()
}

pub(super) fn worktree_file(
    path: &Path,
    identity: Option<FileIdentity>,
    root: &Path,
    identities: Option<&[FileIdentity]>,
) -> bool {
    path.starts_with(root)
        || identities.is_none_or(|identities| {
            identity.is_some_and(|identity| identities.contains(&identity))
        })
}

fn sessions_for_file<'a>(
    shell: &'a Shell,
    path: &'a Path,
    identity: Option<FileIdentity>,
) -> impl Iterator<Item = retrowork_platform::document_session::DocumentSession> + 'a {
    shell.documents().iter().filter_map(move |document| {
        let session = document.provider.session()?;
        (session.backing_path().as_deref() == Some(path)
            || (identity.is_some() && session.file_identity() == identity))
            .then_some(session)
    })
}

fn discard_guard(
    shell: &Shell,
    target: &Target,
) -> Result<(PathBuf, Option<FileIdentity>), CommandError> {
    mutation::reject_directory(target).map_err(CommandError::failed)?;
    let path = target.root.join(&target.path);
    let identity = FileIdentity::at(&path);
    if sessions_for_file(shell, &path, identity).any(|session| {
        let status = session.status();
        status.dirty || status.saving
    }) {
        return Err(CommandError::failed(format!(
            "Cannot discard {} while it has unsaved edits or a save in progress.",
            target.path.display()
        )));
    }
    if shell.documents().iter().any(|document| {
        document.backing_file() == Some(path.as_path()) && document.provider.loaded().is_none()
    }) {
        return Err(CommandError::failed(
            "Wait for the editor to finish opening the file",
        ));
    }
    if let Some(reason) = shell.file_reservation_reason(&path, identity) {
        return Err(CommandError::failed(reason));
    }
    if target.kind == Kind::Conflicted || target.kind == Kind::Renamed {
        return Err(CommandError::failed(
            "Discard this conflict or rename with Git outside the IDE",
        ));
    }
    Ok((path, identity))
}
