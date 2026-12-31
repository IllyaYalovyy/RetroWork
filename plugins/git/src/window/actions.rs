//! The commands of a changed file, the commit field and the work of Git.

use std::{cell::Cell, path::PathBuf, rc::Rc};

use retrowork_host::{
    ask::Asked,
    work::{Never, Told, Work},
};
use retrowork_platform::{
    Answer, CommandDefinition, InputAction, InputModel, MenuContext, Question,
    document_file::FileIdentity,
    document_session::{DocumentSession, SaveStatus},
    review::left_to_merge,
};
use serde_json::Value;

use super::{
    changes::Change,
    conflicts::{is_ended_by_commit, prepared_message, refusal},
    history::LISTED,
    sync::OUTPUT,
    *,
};
use crate::{
    commit::{LastCommit, MakeCommit, ReadLastCommit, UndoCommit},
    mutation::{FindInGit, Found, News, RESOLVED, STALE, Say, Seen, Version, WriteFile},
};

const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// Something that Git does or did, which can need answers of the user.
pub(super) type GitWork = Rc<RefCell<Option<Running<Say>>>>;

/// Lets the user answer a question of what `work` does.
pub(super) fn ask(title: &str, asked: Asked, work: &GitWork, cx: &mut CommandContext<'_>) {
    let work = Rc::clone(work);
    cx.ask_for_program(title, asked, move |answer| {
        if let Some(running) = &*work.borrow() {
            running.send(Say::Answer(answer));
        }
    });
}

#[derive(Default)]
pub(super) struct Actions {
    /// Whether Git does something for the user.
    pub(super) busy: Cell<bool>,
    /// Whether the Output pane has what the last write printed.
    is_in_output: Cell<bool>,
    /// The last write that it did.
    writing: GitWork,
    input_root: RefCell<Option<PathBuf>>,
    input_revision: Cell<u64>,
    drafts: RefCell<BTreeMap<PathBuf, String>>,
    /// A commit that waits until the index has what the checkboxes show.
    next_commit: RefCell<Option<MakeCommit>>,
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
        let commit = MakeCommit {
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
        let commit = MakeCommit {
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
        self.look(ReadLastCommit(root.clone()), move |git, last, cx| {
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
                        "{}\n\nOnly your branch goes back. The commit stays in {label}, and Push \
                         will ask before it replaces it there. Revert This Commit in the history \
                         takes it back for everybody.",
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
        })
    }

    /// Moves the branch in the worktree at `root` to the commit before `last`.
    fn take_back(
        &self,
        root: PathBuf,
        last: LastCommit,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let undo = UndoCommit {
            root: root.clone(),
            last: last.clone(),
        };
        self.look(undo, move |git, result, cx| {
            let message = format!("Undid the commit “{}”", last.subject());
            let result = result.map(|()| {
                git.return_commit_message(&root, &last.message);
                cx.shell.show_view(ViewId::literal(VIEW));
                &*message
            });
            git.finish(&root, result, cx);
        })
        .inspect(|()| cx.shell.set_status("Undoing the last commit…"))
    }

    fn start_commit(
        &self,
        commit: MakeCommit,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (root, message, amend) = (commit.root.clone(), commit.message.clone(), commit.amend);
        self.write(commit, move |git, outcome, cx| {
            let result = outcome.and_then(|outcome| {
                if outcome.succeeded() {
                    git.clear_commit_draft(&root, &message);
                    return Ok(if amend {
                        "Amended commit"
                    } else {
                        "Created commit"
                    });
                }
                // A hook can refuse without a word.
                git.begin_output();
                Err(format!("Git commit failed ({outcome:?}). See Output."))
            });
            git.finish(&root, result, cx);
        })?;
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
            // One that was resolved and is gone from disk comes back as it is staged.
            (Action::Discard, _) if change.status.unstaged != Some(Kind::Deleted) => {
                (change.merged.as_ref()).map(|merged| match merged.resolved {
                    Staged::No => "Take one side of the file instead".into(),
                    _ => RESOLVED.into(),
                })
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
            Action::Open if change.status.change() == Some(Kind::Deleted) => {
                Err(CommandError::failed("The file is gone from disk"))
            }
            Action::Open => open_working_file(cx.shell, &change.file()),
            Action::Stage | Action::Unstage => {
                self.ask_staged(vec![change], action == Action::Stage, cx)
            }
            Action::Discard => {
                let kind = change.status.change().expect("changed file");
                let staged = change.status.staged.is_some();
                let target = Target {
                    root: change.root,
                    path: change.path.into(),
                    staged: false,
                    kind,
                    renamed_from: None,
                };
                self.discard(target, staged, cx)
            }
        }
    }

    /// Undoes every change of `target` on disk: back to what is in the index,
    /// or with `staged` back to the last commit in the index as well. A file that is
    /// gone from disk comes back as it is staged. Anything that loses work for good
    /// asks first.
    pub(super) fn discard(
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
        if target.kind != Kind::Deleted {
            write_guard(cx.shell, &target, None)?;
        }
        self.look(FindInGit(target.clone()), move |git, seen, cx| {
            let root = target.root.clone();
            let done = seen.map_err(CommandError::failed).and_then(|seen| {
                let Seen { found, .. } = seen;
                if found.is_unmerged() {
                    return Err(CommandError::failed(STALE));
                }
                if found.is_on_disk() {
                    return confirm_discard(target, staged, found, cx);
                }
                let write = WriteFile {
                    target,
                    version: Version::Older { staged },
                    found,
                };
                let root = root.clone();
                git.write(write, move |git, written, cx| {
                    git.finish(&root, written.map(|_| "Restored the file"), cx);
                })
            });
            if let Err(error) = done {
                git.finish(&root, Err(error.to_string()), cx);
            }
        })
    }

    /// Makes the file of `target` on disk another version that Git has. Until that is
    /// done nobody edits or saves the file in the IDE. The text that it loses is reported,
    /// and `label` tells the user what was done.
    pub(super) fn write_file(
        &self,
        write: WriteFile,
        label: &'static str,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.idle()?;
        let identity = write.found.identity();
        let path = write_guard(cx.shell, &write.target, identity)?;
        let lease = (cx.shell)
            .reserve_edit(vec![(path.clone(), identity)])
            .ok_or_else(|| CommandError::failed("A workspace edit is in progress"))?;
        for session in sessions_for_file(cx.shell, &path, identity) {
            session
                .protect_edits(&lease)
                .map_err(CommandError::failed)?;
        }
        let root = write.target.root.clone();
        self.write(write, move |git, written, cx| {
            drop(lease);
            let result = written.map(|written| {
                if !written.is_there {
                    cx.shell.close_files(&path);
                }
                let lost = written.lost.map(|lost| (path, lost));
                cx.shell.files_replaced(lost.into_iter().collect());
                label
            });
            git.finish(&root, result, cx);
        })
    }

    /// Lets Git write, and gives the answer to `done`. No other operation of Git can begin
    /// before. What Git prints replaces what the last task printed.
    pub(super) fn write<W: Work<Request = Say, Event = News>>(
        &self,
        write: W,
        done: impl FnOnce(&Git, W::Answer, &mut CommandContext<'_>) + 'static,
    ) -> Result<(), CommandError> {
        self.idle()?;
        self.actions.busy.set(true);
        self.actions.is_in_output.set(false);
        let mut done = Some(done);
        let running = self.host.start(write, move |told, cx| match told {
            Told::Event(News::Printed(lines)) => {
                if let Some(git) = cx.services.get::<Git>() {
                    git.begin_output();
                    let lines = (lines.iter()).map(|line| TextLine::output(line, Tone::Normal));
                    git.sync.output.borrow_mut().extend(lines);
                }
            }
            Told::Event(News::Asks(asked)) => {
                if let Some(git) = cx.services.get::<Git>() {
                    ask("Git", asked, &git.actions.writing, cx);
                }
            }
            Told::Ended(answer) => {
                if let Some((git, done)) = cx.services.get::<Git>().zip(done.take()) {
                    git.actions.busy.set(false);
                    done(&git, answer, cx);
                }
            }
        });
        self.actions.writing.replace(Some(running));
        Ok(())
    }

    /// Makes room in the Output pane for the current write, unless it is there already.
    fn begin_output(&self) {
        if !self.actions.is_in_output.replace(true) {
            self.sync.output.borrow_mut().clear();
            self.sync.summary.take();
        }
    }

    /// Asks what a write needs to know, and gives the answer to `then`. No operation of
    /// Git can begin before.
    pub(super) fn look<W: Work<Event = Never>>(
        &self,
        question: W,
        then: impl FnOnce(&Git, W::Answer, &mut CommandContext<'_>) + 'static,
    ) -> Result<(), CommandError> {
        self.idle()?;
        self.actions.busy.set(true);
        self.actions.is_in_output.set(false);
        let asking = self.host.ask(question, move |answer, cx| {
            if let Some(git) = cx.services.get::<Git>() {
                git.actions.busy.set(false);
                then(&git, answer, cx);
            }
        });
        asking.detach();
        Ok(())
    }

    /// Tells how an operation in the worktree at `root` ended, and has Git read again.
    pub(super) fn finish(
        &self,
        root: &Path,
        result: Result<&str, String>,
        cx: &mut CommandContext<'_>,
    ) {
        if result.is_ok() {
            self.end_review_of_file(root, cx.shell);
        }
        let identities = self.repositories.borrow().linked_files(root);
        let unsaved = unsaved_files(cx.shell, root, identities.as_deref());
        if let Ok(label) = result
            && self.actions.is_in_output.get()
        {
            let summary = TextLine::new(label, Tone::Info);
            self.sync.summary.replace(Some(summary));
        }
        match result {
            Ok(label) if unsaved.is_empty() => cx.shell.set_status(label),
            Ok(label) => cx.shell.set_status(format!(
                "{label}. Staged content may differ from unsaved editor text in {}.",
                named(&unsaved, root)
            )),
            Err(error) => self.report_failed_write(error, cx.shell),
        }
        self.refresh_after_write(cx);
    }

    /// Tells why a write failed, and shows what Git printed if it is in the Output pane.
    pub(super) fn report_failed_write(&self, error: String, shell: &mut Shell) {
        if self.actions.is_in_output.get() {
            shell.show_failure(&ViewId::literal(OUTPUT));
            self.report_sync(error, Tone::Error, shell);
        } else {
            shell.report_failure(error);
        }
    }

    pub(super) fn refresh_after_write(&self, cx: &mut CommandContext<'_>) {
        self.look_again();
        self.write_next(cx);
    }
}

/// Asks whether to lose the changes of `target`, and undoes them when the user agrees and
/// the file is still as it was `found`.
fn confirm_discard(
    target: Target,
    staged: bool,
    found: Found,
    cx: &mut CommandContext<'_>,
) -> Result<(), CommandError> {
    let path = write_guard(cx.shell, &target, found.identity())?;
    let mut detail = if found.has_older(staged) {
        format!(
            "Discard the changes in {}? Undo does not bring them back.",
            path.display()
        )
    } else {
        format!(
            "Delete the new file {}? Its entire contents will be lost.",
            path.display()
        )
    };
    if staged && found.has_staged_work() {
        detail.push_str(" What is staged of it will be lost, too.");
    }
    let question = Question {
        kind: "git-discard",
        title: "Discard Changes".into(),
        detail,
        agree: "Discard",
        enter: Answer::Cancel,
    };
    let write = WriteFile {
        target,
        version: Version::Older { staged },
        found,
    };
    cx.confirm_action(question, move |cx| {
        Git::service(cx)?.write_file(write, "Discarded file changes", cx)
    })
    .map_err(CommandError::failed)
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
) -> impl Iterator<Item = DocumentSession> + 'a {
    shell.documents().iter().filter_map(move |document| {
        let session = document.provider.session()?;
        (session.backing_path().as_deref() == Some(path)
            || (identity.is_some() && session.file_identity() == identity))
            .then_some(session)
    })
}

/// The path of the file of `target`, if Git can change it on disk without a loss of what the
/// user does with it in the IDE. The file may be open under another path when it has the
/// `identity` there.
fn write_guard(
    shell: &Shell,
    target: &Target,
    identity: Option<FileIdentity>,
) -> Result<PathBuf, CommandError> {
    let path = target.file();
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
    Ok(path)
}
