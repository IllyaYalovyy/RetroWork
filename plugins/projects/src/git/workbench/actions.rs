//! The commands of a changed file, the commit field and the work of Git.

use std::cell::Cell;

use gix::bstr::ByteSlice as _;
use retrowork_platform::{
    Answer, CommandDefinition, Completion, InputAction, InputModel, MenuContext, ModuleResource,
    Question,
    document_file::FileIdentity,
    document_session::SaveStatus,
    review::left_to_merge,
    task::{self, TaskEvent, TaskHandle},
};
use serde_json::Value;

use super::{
    changes::Change,
    conflicts::{is_ended_by_commit, prepared_message, refusal},
    history::LISTED,
    *,
};
use crate::git::{
    merge::Merge,
    mutation::{self, STALE, WriteTask},
    review::working_text,
};

const MAX_MESSAGE_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub(super) struct Actions {
    pub(super) busy: Cell<bool>,
    pub(super) process: RefCell<Option<TaskHandle>>,
    worker: RefCell<Option<thread::JoinHandle<()>>>,
    pub(super) write_task: WriteTask,
    input_root: RefCell<Option<PathBuf>>,
    input_revision: Cell<u64>,
    drafts: RefCell<BTreeMap<PathBuf, String>>,
    /// A commit that waits until the index has what the checkboxes show.
    next_commit: RefCell<Option<Commit>>,
}

/// A commit the user asked for.
struct Commit {
    root: PathBuf,
    amend: bool,
    message: String,
}

/// The commit that is checked out, to be taken back.
struct LastCommit {
    id: String,
    parents: Vec<String>,
    message: String,
}

impl LastCommit {
    /// Performs repository I/O.
    fn read(root: &Path) -> Result<Self, String> {
        let read = || -> gix::Result<Self> {
            let repo = gix::open(root)?;
            let commit = repo.head_commit()?;
            Ok(Self {
                id: commit.id.to_string(),
                parents: commit.parent_ids().map(|id| id.to_string()).collect(),
                message: commit.message_raw()?.to_str_lossy().trim().to_owned(),
            })
        };
        read().map_err(|error| format!("Cannot read the last commit: {error}"))
    }

    fn subject(&self) -> &str {
        self.message.lines().next().unwrap_or("No message")
    }

    /// What moves the branch back to the commit before, if this one is still its last.
    fn undone_by(&self) -> Result<Vec<String>, String> {
        let log = format!("undo: {}", self.subject());
        let args = match &self.parents[..] {
            [] => vec!["update-ref", "-d", "HEAD", &self.id],
            [before] => vec!["update-ref", "-m", &log, "HEAD", before, &self.id],
            _ => return Err("The last commit is a merge. Revert it in the history instead".into()),
        };
        Ok(args.into_iter().map(str::to_owned).collect())
    }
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
    Open,
    Stage,
    Unstage,
    Discard,
}

impl Action {
    /// Each with its command, title and place in the context menu.
    const ALL: [(Self, &'static str, &'static str, i32); 4] = [
        (Self::Open, "open-file", "Open File", 0),
        (Self::Stage, "stage-file", "Stage File", 100),
        (Self::Unstage, "unstage-file", "Unstage File", 101),
        (Self::Discard, "discard-file", "Discard Changes", 200),
    ];
}

impl Git {
    pub(super) fn contribute_actions(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        for (action, name, label, order) in Action::ALL {
            let id = CommandId::new(&format!("git.{name}")).expect("valid Git command ID");
            let git = self.clone();
            let available = self.clone();
            let command = CommandDefinition::new(id.clone(), label, move |cx| git.act(action, cx))
                .available_when(move |_, _, _| {
                    (available.selected_change(action).map(drop)).map_err(|error| error.to_string())
                });
            cx.register_command(command.hide_when_unavailable())?;
            cx.context_menu_item(
                MenuContext::TreeNode(ViewId::literal(VIEW)),
                name,
                label,
                id,
                None,
                order,
            )?;
        }
        Ok(())
    }

    /// The field for the message of the next commit, which holds the files
    /// with a pressed checkbox.
    pub(super) fn commit_input(&self) -> Option<InputModel> {
        let root = self.commit_root()?;
        let staged = self.count_staged(&root);
        let merge = self.merge_in(&root).ok().flatten();
        let is_decided = (merge.as_ref()).is_none_or(|merge| self.left(&root, merge).0 == 0);
        let goes_on = (merge.as_deref()).is_some_and(Merge::makes_commit);
        let ends_merge = (merge.as_deref()).is_some_and(is_ended_by_commit);
        // Git has a message for the commit if the user writes none.
        let prepared = merge.as_deref().and_then(prepared_message);
        let placeholder = match prepared {
            Some(prepared) => prepared,
            None if goes_on => "Continue keeps the message",
            None => "Message (Ctrl+Enter commits)",
        };
        // A commit can follow the checkboxes at once: it waits for them.
        let idle = !self.actions.busy.get() || self.wishes.borrow().unwritten();
        let is_ready = idle && is_decided && !goes_on;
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
            // With one worktree there is no doubt about where a commit goes.
            caption: (self.repositories.borrow().worktrees.len() > 1)
                .then(|| format!("Commit to {}", changes::folder_name(&root))),
            placeholder: placeholder.into(),
            multi_line: true,
            actions: vec![
                InputAction {
                    id: "commit",
                    label: match staged {
                        _ if ends_merge => "Commit Merge".into(),
                        0 => "Commit".into(),
                        1 => "Commit 1 File".into(),
                        count => format!("Commit {count} Files"),
                    },
                    enabled: is_ready && (staged > 0 || ends_merge),
                },
                InputAction {
                    id: "amend",
                    label: "Amend".into(),
                    enabled: is_ready && prepared.is_none(),
                },
            ],
            ..InputModel::default()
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

    /// Puts `message` into the field in front of what the user wrote there.
    fn return_commit_message(&self, root: &Path, message: &str) {
        let mut drafts = self.actions.drafts.borrow_mut();
        let draft = drafts.entry(root.to_owned()).or_default();
        let written = std::mem::take(draft);
        *draft = [message, &written].join("\n\n").trim().to_owned();
        let revision = self.actions.input_revision.get();
        self.actions.input_revision.set(revision + 1);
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

    pub(super) fn commit_root(&self) -> Option<PathBuf> {
        let repos = self.repositories.borrow();
        let selected = self.selection.borrow();
        // The selected file may have been in the commit that was just made.
        let row = selected.selected.as_deref().and_then(changes::row_place);
        if let Some((root, _)) = row
            && repos.worktrees.get(&root).is_some_and(Result::is_ok)
        {
            return Some(root);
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
        let waits = self.wishes.borrow().unwritten();
        if !waits {
            self.idle()?;
        }
        let root = self
            .commit_root()
            .ok_or_else(|| CommandError::failed("Select a Git worktree"))?;
        let merge = self.merge_in(&root).map_err(CommandError::failed)?;
        let has_prepared =
            (merge.as_deref()).is_some_and(|merge| prepared_message(merge).is_some());
        if let Some(merge) = &merge {
            let (files, conflicts) = self.left(&root, merge);
            if files > 0 {
                return Err(CommandError::failed(left_to_merge(files, conflicts)));
            }
            if merge.makes_commit() || amend && has_prepared {
                return Err(CommandError::failed(refusal(merge)));
            }
        }
        if message.contains('\0') || (message.trim().is_empty() && !has_prepared) {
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
        let ends_merge = merge.as_deref().is_some_and(is_ended_by_commit);
        if !amend && !ends_merge && self.count_staged(&root) == 0 {
            return Err(CommandError::failed(
                "Check the files to commit in Changes first",
            ));
        }
        self.edit_commit_message(message.to_owned());
        let commit = Commit {
            root,
            amend,
            message: message.to_owned(),
        };
        if waits {
            *self.actions.next_commit.borrow_mut() = Some(commit);
            return Ok(());
        }
        self.start_commit(commit, cx)
    }

    /// Ends the merge in the worktree at `root` with a commit. It gets the message in
    /// the field, or else the one that Git prepared.
    pub(super) fn commit_merge(
        &self,
        root: PathBuf,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.idle()?;
        let message = self.actions.drafts.borrow().get(&root).cloned();
        let commit = Commit {
            root,
            amend: false,
            message: message.unwrap_or_default(),
        };
        self.start_commit(commit, cx)
    }

    /// Makes the commit that waited for the checkboxes once Git is idle.
    pub(super) fn commit_next(&self, cx: &mut CommandContext<'_>) {
        if self.actions.busy.get() || self.wishes.borrow().unwritten() {
            return;
        }
        let commit = self.actions.next_commit.borrow_mut().take();
        if let Some(Err(error)) = commit.map(|commit| self.start_commit(commit, cx)) {
            cx.shell.report_failure(error.to_string());
        }
    }

    /// A commit without the files the user checked is not what was asked for.
    pub(super) fn forget_next_commit(&self) {
        self.actions.next_commit.borrow_mut().take();
    }

    /// The worktree whose last commit can be undone: that of the selected commit in the
    /// history if `args` ask for it, or else that of the next commit.
    pub(super) fn root_to_undo(&self, args: Option<&Value>) -> Result<PathBuf, CommandError> {
        self.idle()?;
        let root = if args.and_then(Value::as_str) == Some(LISTED) {
            let root = self.last_listed();
            root.ok_or_else(|| CommandError::failed("Only the last commit can be undone"))?
        } else {
            let root = self.commit_root();
            root.ok_or_else(|| CommandError::failed("No Git worktree is open"))?
        };
        if let Some(merge) = self.merge_in(&root).map_err(CommandError::failed)? {
            return Err(CommandError::failed(refusal(&merge)));
        }
        if self.repositories.borrow().checked_out(&root).is_none() {
            return Err(CommandError::failed("There is no commit yet"));
        }
        Ok(root)
    }

    /// Takes the last commit back. The files stay as they are, with the changes of the
    /// commit staged, and its message is in the field again. Asks before it does so with
    /// one that the remote branch has.
    pub(super) fn undo_commit(&self, root: PathBuf) -> Result<(), CommandError> {
        let read = root.clone();
        self.work(
            move || LastCommit::read(&read),
            move |git, last, cx| {
                git.actions.busy.set(false);
                let done = last.map_err(CommandError::failed).and_then(|last| {
                    let repos = git.repositories.borrow();
                    let pushed = (repos.upstream(&root)).filter(|it| it.apart.here == 0);
                    let Some(pushed) = pushed.and_then(|it| it.follows.as_ref()) else {
                        drop(repos);
                        return git.take_back(root, last, cx);
                    };
                    let label = pushed.label();
                    let question = Question {
                        kind: "git-undo",
                        title: format!("Undo a commit that {label} has?"),
                        detail: format!(
                            "{}\n\nOnly your branch goes back. The commit stays in {label}, \
                             and Push will ask before it replaces it there. Revert This Commit \
                             in the history takes it back for everybody.",
                            last.subject()
                        ),
                        agree: "Undo",
                        enter: Answer::Cancel,
                    };
                    cx.confirm_action(question, move |cx| {
                        Git::service(cx)?.take_back(root, last, cx)
                    })
                    .map_err(CommandError::failed)
                });
                if let Err(error) = done {
                    cx.shell.report_failure(error.to_string());
                }
            },
        )
    }

    /// Moves the branch in the worktree at `root` to the commit before `last`.
    fn take_back(
        &self,
        root: PathBuf,
        last: LastCommit,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let args = last.undone_by().map_err(CommandError::failed)?;
        let identities = self.repositories.borrow().linked_files(&root);
        let spec = mutation::git(&root).args(args);
        self.work(
            move || {
                let limit = Duration::from_secs(10);
                let stop = task::Cancellation::default();
                mutation::checked(task::capture_bytes(&spec, MAX_MESSAGE_BYTES, limit, &stop)?)
            },
            move |git, result, cx| {
                let message = format!("Undid the commit “{}”", last.subject());
                let result = result.map(|_| {
                    git.return_commit_message(&root, &last.message);
                    cx.shell.show_view(ViewId::literal(VIEW));
                    &*message
                });
                git.finish(&root, identities.as_deref(), result, cx);
            },
        )
        .inspect(|()| cx.shell.set_status("Undoing the last commit…"))
    }

    fn start_commit(
        &self,
        commit: Commit,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let Commit {
            root,
            amend,
            message,
        } = commit;
        let input = mutation::input_file(message.as_bytes()).map_err(CommandError::failed)?;
        let file = input.path().to_string_lossy();
        let text = if message.trim().is_empty() {
            // Git has one, with remarks about the conflicts that do not belong to it.
            ["--no-edit", "--cleanup=strip"]
        } else {
            ["--file", &file]
        };
        let mut spec = mutation::git(&root).args(["commit"]).args(text);
        if amend {
            spec.args.push("--amend".into());
        }
        spec.merge_output = true;
        let inbox = self.inbox.clone();
        let identities = self.repositories.borrow().linked_files(&root);
        let task = task::spawn(&spec, move |event| {
            // The file must survive until Git and its hooks have finished reading it.
            let _message = &input;
            let completion: Completion = match event {
                TaskEvent::Output(batch) => Box::new(move |cx| {
                    let lines = batch.lines.iter().map(|line| line.shown(Tone::Normal));
                    cx.shell.output().extend(lines);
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

    /// The change of the highlighted row, if `action` can be done with it.
    fn selected_change(&self, action: Action) -> Result<Change, CommandError> {
        let selection = self.selection.borrow();
        let change = (selection.follow)
            .highlighted(selection.selected.as_deref())
            .and_then(|row| self.repositories.borrow().change(row))
            .ok_or_else(|| CommandError::failed("Select an uncommitted change first"))?;
        let refused = match (action, self.shown_state(&change)) {
            (Action::Stage, Staged::Yes) => Some("The file is staged already".into()),
            (Action::Stage, _) => self.undecided(&change, true),
            (Action::Unstage, Staged::No) => Some("The file is not staged".into()),
            (Action::Discard, _) if change.merged.is_some() => {
                Some("Take one side of the file instead".into())
            }
            _ => None,
        };
        refused.map_or(Ok(change), |reason: String| {
            Err(CommandError::failed(reason))
        })
    }

    fn act(&self, action: Action, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let change = self.selected_change(action)?;
        match action {
            Action::Open => {
                if open_working_file(cx.shell, &change.file())? {
                    Ok(())
                } else {
                    Err(CommandError::failed("The file is gone from disk"))
                }
            }
            Action::Stage | Action::Unstage => {
                self.ask_staged(vec![change], action == Action::Stage, cx)
            }
            Action::Discard => {
                let kind = change.status.change().expect("changed file");
                let staged = change.status.staged.is_some();
                let target = Target {
                    root: change.root,
                    path: change.path,
                    staged: false,
                    kind,
                    renamed_from: None,
                };
                self.discard(target, staged, cx)
            }
        }
    }

    /// Undoes every change of `target` on disk: back to what is in the index,
    /// or with `staged` back to the last commit in the index as well.
    /// Anything that loses work for good asks first.
    pub(super) fn discard(
        &self,
        mut target: Target,
        staged: bool,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        match target.kind {
            Kind::Added => target.kind = Kind::Untracked,
            Kind::Deleted => return self.bring_back(target, staged),
            _ => {}
        }
        self.prepare_discard(target, staged, cx)
    }

    /// Writes a deleted file as it was.
    fn bring_back(&self, target: Target, staged: bool) -> Result<(), CommandError> {
        let task = self.actions.write_task.clone();
        let root = target.root.clone();
        let identities = self.repositories.borrow().linked_files(&root);
        self.work(
            move || {
                if staged {
                    mutation::files(&task, &target.root, &target.paths(), false)?;
                }
                mutation::restore(&target)?;
                Ok("Restored the file")
            },
            move |git, result, cx| git.finish(&root, identities.as_deref(), result, cx),
        )
    }

    /// Asks whether to lose the change of `target`, and undoes it on disk when
    /// the user agrees and the file is still the same. `staged` tells that a
    /// new file is in the index too, which it then leaves first.
    pub(super) fn prepare_discard(
        &self,
        target: Target,
        staged: bool,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let refused = match target.kind {
            Kind::Conflicted => Some("Take one side of the file instead"),
            Kind::Renamed => Some("Discard this rename with Git outside the IDE"),
            _ => None,
        };
        if let Some(reason) = refused {
            return Err(CommandError::failed(reason));
        }
        write_guard(cx.shell, &target)?;
        let request = target.clone();
        self.work(
            move || {
                let patch = mutation::diff(&request, staged)?;
                if patch.is_empty() {
                    return Err(STALE.into());
                }
                Ok(patch)
            },
            move |git, result, cx| {
                git.actions.busy.set(false);
                let result = result
                    .map_err(CommandError::failed)
                    .and_then(|patch| git.confirm_discard(target, staged, patch, cx));
                if let Err(error) = result {
                    cx.shell.report_failure(error.to_string());
                    git.refresh_after_write(cx);
                }
            },
        )
    }

    fn confirm_discard(
        &self,
        target: Target,
        staged: bool,
        patch: Vec<u8>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        write_guard(cx.shell, &target)?;
        let path = target.root.join(&target.path);
        let detail = if target.kind == Kind::Untracked {
            format!(
                "Delete the new file {}? Its entire contents will be lost.",
                path.display()
            )
        } else {
            format!(
                "Discard the changes in {}? Undo does not bring them back.",
                path.display()
            )
        };
        cx.confirm_action(
            Question {
                kind: "git-discard",
                title: "Discard Changes".into(),
                detail,
                agree: "Discard",
                enter: retrowork_platform::Answer::Cancel,
            },
            move |cx| {
                let git = Git::service(cx)?;
                let task = git.actions.write_task.clone();
                let write = {
                    let target = target.clone();
                    move || {
                        if mutation::diff(&target, staged)? != patch {
                            return Err(STALE.into());
                        }
                        if staged {
                            mutation::files(&task, &target.root, &target.paths(), false)?;
                        }
                        mutation::undo(&target, &patch)?;
                        Ok("Discarded file changes")
                    }
                };
                git.write_file(&target, write, cx)
            },
        )
        .map_err(CommandError::failed)
    }

    /// Runs `write`, which changes the file of `target` on disk or deletes it. Until
    /// it is done nobody edits or saves the file in the IDE. The text that `write`
    /// returns tells the user what it did. The text that the file loses is reported.
    pub(super) fn write_file(
        &self,
        target: &Target,
        write: impl FnOnce() -> Result<&'static str, String> + Send + 'static,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.idle()?;
        let (path, identity) = write_guard(cx.shell, target)?;
        let lease = (cx.shell)
            .reserve_edit(vec![(path.clone(), identity)])
            .ok_or_else(|| CommandError::failed("A workspace edit is in progress"))?;
        for session in sessions_for_file(cx.shell, &path, identity) {
            session
                .protect_edits(&lease)
                .map_err(CommandError::failed)?;
        }
        let root = target.root.clone();
        let identities = self.repositories.borrow().linked_files(&root);
        let replaced = path.clone();
        let write = move || {
            let lost = working_text(&replaced).ok().flatten();
            write().map(|message| (message, lost))
        };
        self.work(write, move |git, result, cx| {
            drop(lease);
            let result = result.map(|(message, lost)| {
                if path.symlink_metadata().is_err() {
                    cx.shell.close_files(&path);
                }
                let lost = lost.map(|lost| (path, lost));
                cx.shell.files_replaced(lost.into_iter().collect());
                message
            });
            git.finish(&root, identities.as_deref(), result, cx);
        })
    }

    /// Serializes writes and confirmation preparation, leaving the UI responsive.
    pub(super) fn work<T: Send + 'static>(
        &self,
        run: impl FnOnce() -> Result<T, String> + Send + 'static,
        complete: impl FnOnce(&Git, Result<T, String>, &mut CommandContext<'_>) + Send + 'static,
    ) -> Result<(), CommandError> {
        self.idle()?;
        let worker = self.in_background(run, complete)?;
        *self.actions.worker.borrow_mut() = Some(worker);
        self.actions.busy.set(true);
        Ok(())
    }

    /// Runs `run` on a thread of its own and gives the result to `complete`.
    pub(super) fn in_background<T: Send + 'static>(
        &self,
        run: impl FnOnce() -> T + Send + 'static,
        complete: impl FnOnce(&Git, T, &mut CommandContext<'_>) + Send + 'static,
    ) -> Result<thread::JoinHandle<()>, CommandError> {
        let inbox = self.inbox.clone();
        thread::Builder::new()
            .name("retrowork-git-action".into())
            .spawn(move || {
                let result = run();
                let _ = inbox.post_blocking(Box::new(move |cx| {
                    if let Some(git) = cx.services.get::<Git>() {
                        complete(&git, result, cx);
                    }
                }));
            })
            .map_err(|error| CommandError::failed(format!("Cannot start Git action: {error}")))
    }

    pub(super) fn finish(
        &self,
        root: &Path,
        identities: Option<&[FileIdentity]>,
        result: Result<&str, String>,
        cx: &mut CommandContext<'_>,
    ) {
        self.actions.busy.set(false);
        if result.is_ok() {
            self.end_review_of_file(root, cx.shell);
        }
        let unsaved = unsaved_files(cx.shell, root, identities);
        match result {
            Ok(label) if unsaved.is_empty() => cx.shell.set_status(label),
            Ok(label) => cx.shell.set_status(format!(
                "{label}. Staged content may differ from unsaved editor text in {}.",
                named(&unsaved, root)
            )),
            Err(error) => cx.shell.report_failure(error),
        }
        self.refresh_after_write(cx);
    }

    pub(super) fn refresh_after_write(&self, cx: &mut CommandContext<'_>) {
        self.update_documents(cx);
        self.document_saved(Path::new(""), cx);
        self.write_next(cx);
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
        let process = self.actions.process.borrow_mut().take();
        if let Some(process) = &process
            && self.sync.running()
        {
            process.cancel();
        }
        let fetch_finished = self.sync.fetch_finished.borrow_mut().take();
        let trials = self.end_trials();
        let marks = self.marks.clone();
        Some(
            thread::spawn(move || {
                let _ = marks.save();
                for worker in worker.into_iter().chain(trials) {
                    let _ = worker.join();
                }
                while (process.as_ref()).is_some_and(|process| !process.is_finished()) {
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

/// The files of the worktree at `root` whose text in the editor is not on disk yet.
pub(super) fn unsaved_files(
    shell: &Shell,
    root: &Path,
    identities: Option<&[FileIdentity]>,
) -> BTreeMap<PathBuf, SaveStatus> {
    (shell.documents().iter())
        .filter_map(|document| {
            let session = document.provider.session()?;
            let path = session.backing_path()?;
            let status = session.status();
            // An incomplete scan cannot rule out an alias of a tracked file.
            let is_inside = worktree_file(&path, session.file_identity(), root, identities);
            ((status.dirty || status.saving) && is_inside).then_some((path, status))
        })
        .collect()
}

/// The names of `files` in the worktree at `root`.
pub(super) fn named(files: &BTreeMap<PathBuf, SaveStatus>, root: &Path) -> String {
    let names =
        (files.keys()).map(|file| file.strip_prefix(root).unwrap_or(file).to_string_lossy());
    names.collect::<Vec<_>>().join(", ")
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

/// The path and the identity of the file of `target`, if Git can change it on disk
/// without a loss of what the user does with it in the IDE.
fn write_guard(
    shell: &Shell,
    target: &Target,
) -> Result<(PathBuf, Option<FileIdentity>), CommandError> {
    let path = target.file();
    mutation::reject_directory(&path).map_err(CommandError::failed)?;
    let identity = FileIdentity::at(&path);
    if sessions_for_file(shell, &path, identity).any(|session| {
        let status = session.status();
        status.dirty || status.saving
    }) {
        return Err(CommandError::failed(format!(
            "{} has unsaved edits. Save them or take them back first.",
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
    Ok((path, identity))
}
