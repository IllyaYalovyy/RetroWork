//! Runs Git for the active project's worktree and shows what it prints in the Output
//! pane.

use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};

use retrowork_host::work::Told;
use retrowork_platform::{
    Answer, BarModel, FocusTarget, InputAction, Question, counted, document_session::SaveStatus,
    review::left_to_merge,
};

use super::{
    actions::GitWork,
    branches::{Choice, MERGE, NEW, REBASE, SWITCH},
    conflicts::{is_ended_by_commit, refusal},
    review::{open_at_conflict, save_exactly},
    *,
};
use crate::{
    comparison::short,
    merge::InProgress,
    mutation::{News, Say},
    sync::{DoTask, Fork, Task, TaskEnd},
    upstream::Apart,
};

pub(super) const OUTPUT: &str = "git.output";
const COMMIT: &str = "git.commit";
pub(super) const UNDO_COMMIT: &str = "git.undo-commit";
const PULL: &str = "git.pull";
const PUSH: &str = "git.push";
pub(super) const CONTINUE: &str = "git.continue";
pub(super) const ABORT: &str = "git.abort";
/// How many digits of a commit's id name it.
pub(super) const SHORT_ID: usize = 7;
/// The most commits that a question names.
const MAX_NAMED: usize = 8;
/// What Git writes behind a branch that it does not push, because the remote one has
/// commits that were not fetched yet.
const UNFETCHED: &str = "(fetch first)";
const NOTHING_WAITS: &str = "No merge or rebase in progress";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Operation {
    Switch,
    New,
    Merge,
    Rebase,
    Pick,
    Revert,
    Fetch,
    Pull,
    Push,
    Continue,
    Skip,
    Abort,
    Stash,
    Pop,
    Cancel,
    Output,
}

impl Operation {
    /// Those with a command of their own, with its name, its title and its place in the
    /// Git menu. The others start from a listed commit.
    const ALL: [(Self, &'static str, &'static str, i32); 14] = [
        (Self::Fetch, "fetch", "Fetch", 200),
        (Self::Pull, "pull", "Pull", 201),
        (Self::Push, "push", "Push", 202),
        (Self::Switch, "switch-branch", "Switch Branch…", 300),
        (Self::New, "new-branch", "New Branch…", 301),
        (Self::Merge, "merge-branch", "Merge Branch…", 302),
        (Self::Rebase, "rebase", "Rebase Onto…", 303),
        (Self::Stash, "stash", "Stash", 400),
        (Self::Pop, "pop", "Pop Stash", 401),
        (Self::Continue, "continue", "Continue", 500),
        (Self::Skip, "skip", "Skip This Commit…", 501),
        (Self::Abort, "abort", "Abort…", 502),
        (Self::Cancel, "cancel", "Cancel Git Task", 503),
        (Self::Output, "output", "Git Output", 600),
    ];

    /// The operation that the command `id` starts.
    pub(super) fn of(id: &str) -> Option<Self> {
        let name = id.strip_prefix("git.")?;
        let mut all = Self::ALL.into_iter();
        all.find_map(|(operation, known, ..)| (known == name).then_some(operation))
    }

    /// The list that asks for a branch, if it is about one that exists.
    fn list(self) -> Option<&'static str> {
        match self {
            Self::Switch => Some(SWITCH),
            Self::Merge => Some(MERGE),
            Self::Rebase => Some(REBASE),
            _ => None,
        }
    }

    /// Whether it goes on with what waits for the user, or gives it up.
    pub(super) fn ends_merge(self) -> bool {
        matches!(self, Self::Continue | Self::Skip | Self::Abort)
    }

    /// Whether it can stop at files that Git cannot merge.
    fn merges(self) -> bool {
        matches!(
            self,
            Self::Merge
                | Self::Rebase
                | Self::Pick
                | Self::Revert
                | Self::Continue
                | Self::Skip
                | Self::Pop
        )
    }

    fn writes_files(self) -> bool {
        self.ends_merge()
            || self.merges()
            || matches!(self, Self::Switch | Self::New | Self::Pull | Self::Stash)
    }

    /// What to tell Git. `names` starts with the branch or the commit that the operation
    /// is about.
    fn arguments<'a>(self, names: &[&'a str], state: Option<InProgress>) -> Vec<&'a str> {
        let name = || *names.first().expect("a branch that was chosen");
        match self {
            Self::Switch | Self::New => {
                let mut args = vec![
                    "switch",
                    "--no-guess",
                    "--no-overwrite-ignore",
                    "--no-recurse-submodules",
                ];
                if self == Self::New {
                    args.push("--create");
                    args.extend(names);
                } else {
                    let name = name();
                    if name.starts_with("refs/remotes/") {
                        args.push("--track");
                    }
                    args.extend(["--", name.strip_prefix("refs/heads/").unwrap_or(name)]);
                }
                args
            }
            Self::Merge | Self::Rebase => {
                let mut args = if self == Self::Merge {
                    vec!["merge", "--no-edit", "--no-overwrite-ignore"]
                } else {
                    vec!["rebase"]
                };
                args.extend(["--no-autostash", "--", name()]);
                args
            }
            // A commit whose changes are there already would stop it otherwise.
            Self::Pick => [&["cherry-pick", "--empty=drop"], names].concat(),
            Self::Revert => [&["revert", "--no-edit"], names].concat(),
            Self::Fetch => vec!["fetch"],
            Self::Pull => vec!["pull"],
            // A new branch gets one of the same name in the remote repository.
            Self::Push => [&["-c", "push.autoSetupRemote=true", "push"], names].concat(),
            Self::Stash => vec!["stash", "push"],
            Self::Pop => vec!["stash", "pop"],
            Self::Continue | Self::Skip | Self::Abort => vec![
                state.expect("operation in progress").name(),
                match self {
                    Self::Continue => "--continue",
                    Self::Skip => "--skip",
                    _ => "--abort",
                },
            ],
            Self::Cancel | Self::Output => unreachable!("controls do not start Git"),
        }
    }
}

#[derive(Default)]
pub(super) struct Sync {
    /// The list of branches that was opened last.
    pub(super) choice: RefCell<Option<Choice>>,
    waiting: RefCell<Option<Waiting>>,
    pub(super) output: RefCell<TextLog>,
    pub(super) summary: RefCell<Option<TextLine>>,
    /// The task that Git does now.
    running: GitWork,
}

/// A task that starts as soon as the user's edits are on disk.
struct Waiting {
    operation: Operation,
    root: PathBuf,
    /// The branch or the commit that it is about, and more.
    names: Vec<String>,
}

/// A task that Git does.
struct Action {
    label: String,
    root: PathBuf,
    /// Keeps the editors from changing files that Git may change.
    lease: Option<Arc<()>>,
}

/// Shows what Git printed.
struct Printed(Rc<Git>);

impl Git {
    pub(super) fn contribute_sync(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        let git = self.clone();
        cx.status_menu("status.git", 10, MenuId::literal(MENU_GIT), move |_| {
            git.status_label()
        })?;
        for (operation, name, label, order) in Operation::ALL {
            let id = CommandId::new(&format!("git.{name}")).expect("valid Git command");
            let git = self.clone();
            let available = self.clone();
            let command = CommandDefinition::new(id.clone(), label, move |cx| {
                git.sync_command(operation, cx)
            })
            .available_when(move |shell, _, _| {
                available
                    .sync_available(operation, shell)
                    .map_err(|error| error.to_string())
            });
            // These have a meaning only while Git waits for them.
            let waits = operation.ends_merge() || operation == Operation::Cancel;
            cx.register_command(if waits {
                command.hide_when_unavailable()
            } else {
                command
            })?;
            let title = label.trim_start_matches("Git ");
            cx.menu_item(MenuId::literal(MENU_GIT), name, title, id, None, order)?;
        }
        cx.key_binding("ctrl-shift-k", CommandId::literal(PUSH), None)?;
        self.contribute_commit(cx)?;
        for (command, words) in [
            (COMMIT, &["check in"] as &[_]),
            (SWITCH, &["checkout"] as &[_]),
            (NEW, &["create branch"] as &[_]),
            (MERGE, &["combine"] as &[_]),
            (REBASE, &["branch"] as &[_]),
            (PULL, &["update"] as &[_]),
            (PUSH, &["upload", "publish"] as &[_]),
            (CONTINUE, &["merge", "rebase", "finish"] as &[_]),
            ("git.skip", &["rebase"] as &[_]),
            (ABORT, &["merge", "rebase", "cancel"] as &[_]),
        ] {
            cx.command_keywords(&CommandId::literal(command), words)?;
        }
        self.contribute_branches(cx)?;
        let (view, printed) = (ViewId::literal(OUTPUT), Rc::new(Printed(self.clone())));
        cx.view(view, "Git", ViewLocation::Output, 56, printed)
    }

    /// Registers Commit, which leads to the message of the next commit.
    fn contribute_commit(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        let git = self.clone();
        let command = CommandDefinition::new(CommandId::literal(COMMIT), "Commit…", |cx| {
            let view = ViewId::literal(VIEW);
            cx.shell.show_view(view.clone());
            cx.shell.request_focus(FocusTarget::ViewInput(view));
            Ok(())
        })
        .available_when(move |_, _, _| match git.commit_root() {
            Some(_) => Ok(()),
            None => Err("No Git worktree is open".into()),
        });
        cx.register_command(command)?;
        cx.menu_item(
            MenuId::literal(MENU_GIT),
            "commit",
            "Commit…",
            CommandId::literal(COMMIT),
            None,
            0,
        )?;
        cx.key_binding("ctrl-k", CommandId::literal(COMMIT), None)?;
        let (id, title) = (CommandId::literal(UNDO_COMMIT), "Undo Last Commit");
        let (git, asked, listed) = (self.clone(), self.clone(), self.clone());
        let undo = CommandDefinition::new(id.clone(), title, move |cx| {
            let root = git.root_to_undo(cx.args)?;
            git.undo_commit(root)
        });
        cx.register_command(
            undo.available_when(move |_, _, args| {
                (asked.root_to_undo(args).map(drop)).map_err(|error| error.to_string())
            })
            // The history has older commits as well.
            .in_context_when(move |_, _, _| listed.last_listed().is_some()),
        )?;
        cx.menu_item(MenuId::literal(MENU_GIT), "undo-commit", title, id, None, 0)
    }

    pub(super) fn sync_root(&self) -> Result<PathBuf, CommandError> {
        let project = self
            .workspace
            .project()
            .ok_or_else(|| CommandError::failed("Open a project in a Git worktree"))?;
        match self.repositories.borrow().projects.get(&project.root) {
            Some(Ok(Some(root))) => Ok(root.clone()),
            Some(Err(error)) => Err(CommandError::failed(error)),
            Some(Ok(None)) => Err(CommandError::failed(
                "No Git worktree found for the active project",
            )),
            None => Err(CommandError::failed(self.no_worktree())),
        }
    }

    /// The worktree that `op` is about.
    fn root_for(&self, op: Operation, shell: &Shell) -> Result<PathBuf, CommandError> {
        if !op.ends_merge() {
            return self.sync_root();
        }
        let merge = self.merge_to_end(shell);
        merge
            .map(|(root, _)| root)
            .map_err(|_| CommandError::failed(NOTHING_WAITS))
    }

    /// What waits for the user in the worktree at `root`, if `op` ends it. Refuses an
    /// operation that Git could not do now.
    fn sync_state(&self, root: &Path, op: Operation) -> Result<Option<Arc<Merge>>, CommandError> {
        if matches!(op, Operation::Fetch | Operation::Push) {
            return Ok(None);
        }
        let merge = self.merge_in(root).map_err(CommandError::failed)?;
        let refused = match (&merge, op.ends_merge()) {
            (None, false) => None,
            (Some(merge), false) => Some(refusal(merge)),
            (Some(merge), true) if merge.operation.is_some() => match op {
                Operation::Continue => match self.left(root, merge) {
                    (0, _) => None,
                    (files, conflicts) => Some(left_to_merge(files, conflicts)),
                },
                Operation::Skip if is_ended_by_commit(merge) => {
                    Some("A merge has no commits to skip".to_owned())
                }
                _ => None,
            },
            (_, true) => Some(NOTHING_WAITS.to_owned()),
        };
        refused.map_or(Ok(merge), |reason| Err(CommandError::failed(reason)))
    }

    fn sync_available(&self, op: Operation, shell: &Shell) -> Result<(), CommandError> {
        match op {
            Operation::Output => Ok(()),
            Operation::Cancel if self.sync.running.borrow().is_some() => Ok(()),
            Operation::Cancel => Err(CommandError::failed("No Git task is running")),
            _ => {
                self.idle()?;
                let root = self.root_for(op, shell)?;
                self.sync_state(&root, op)?;
                match self.remote_refusal(op, &root) {
                    Some(reason) => Err(CommandError::failed(reason)),
                    None => Ok(()),
                }
            }
        }
    }

    /// Why Push or Pull would do nothing for the branch in the worktree at `root`.
    fn remote_refusal(&self, op: Operation, root: &Path) -> Option<String> {
        let repos = self.repositories.borrow();
        let upstream = repos.upstreams.get(root)?;
        match (op, upstream) {
            (Operation::Push | Operation::Pull, Err(reason)) => Some((*reason).to_owned()),
            (Operation::Pull, Ok(upstream)) if upstream.follows.is_none() => {
                Some("The branch is only here. Push makes a remote one".to_owned())
            }
            (Operation::Push, Ok(upstream)) => {
                let (apart, label) = (&upstream.apart, upstream.label());
                (apart.here == 0 && apart.there > 0)
                    .then(|| format!("Nothing to push: {label} has {} more", commits(apart.there)))
            }
            _ => None,
        }
    }

    /// Leads to the commits that wait to be pushed or pulled, in the worktree that
    /// Changes is about.
    pub(super) fn sync_bar(&self) -> Option<BarModel> {
        let root = self.commit_root()?;
        // Both commands are about the active project.
        self.sync_root().ok().filter(|active| *active == root)?;
        let repos = self.repositories.borrow();
        let Apart { here, there, new } = &repos.upstream(&root)?.apart;
        let is_idle = self.idle().is_ok();
        let action = |id, verb: &str, count: usize, more: &str| {
            let noun = if count == 1 { "Commit" } else { "Commits" };
            InputAction {
                id,
                label: format!("{verb} {} {noun}{more}", number(count)),
                enabled: is_idle,
            }
        };
        let mut actions = Vec::new();
        if !new.is_empty() {
            actions.push(action(PULL, "Pull", new.len(), ""));
        }
        if *here > 0 {
            let asks = if *there > 0 { "…" } else { "" };
            actions.push(action(PUSH, "Push", *here, asks));
        }
        (!actions.is_empty()).then(|| BarModel {
            actions,
            ..BarModel::default()
        })
    }

    pub(super) fn sync_command(
        &self,
        op: Operation,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.sync_available(op, cx.shell)?;
        if let Some(list) = op.list() {
            return self.choose_branch(op, list, cx);
        }
        match op {
            Operation::Output => cx.shell.show_view(ViewId::literal(OUTPUT)),
            Operation::Cancel => {
                if let Some(task) = &*self.sync.running.borrow() {
                    task.send(Say::Stop);
                }
            }
            Operation::New => self.new_branch(cx)?,
            _ if op.ends_merge() => self.end_merge(op, self.root_for(op, cx.shell)?, cx)?,
            Operation::Push => self.push(&self.sync_root()?, cx)?,
            _ => self.start_sync(op, &self.sync_root()?, &[], cx)?,
        }
        Ok(())
    }

    /// Pushes the branch in the worktree at `root`. If the remote one has commits that
    /// this one has not, it asks before it replaces them.
    fn push(&self, root: &Path, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let upstream = self.repositories.borrow().upstream(root).cloned();
        let replaced = upstream.as_ref().and_then(|upstream| {
            let tip = upstream.ends.1.filter(|_| upstream.apart.there > 0)?;
            Some((&upstream.apart, upstream.follows.as_ref()?, tip))
        });
        let Some((apart, follows, tip)) = replaced else {
            return self.start_sync(Operation::Push, root, &[], cx);
        };
        let label = follows.label();
        let detail = if apart.new.is_empty() {
            format!(
                "You rebased or amended commits that are in {label} already. Push puts your {} in \
                 the place of {} there. Nothing is lost.",
                commits(apart.here),
                commits(apart.there)
            )
        } else {
            let named = (apart.new.iter().take(MAX_NAMED))
                .map(|commit| format!("{} {}", commit.id, commit.subject));
            let more = apart.new.len().saturating_sub(MAX_NAMED);
            let more = (more > 0).then(|| format!("and {} more", commits(more)));
            let named: Vec<_> = named.chain(more).collect();
            format!(
                "Push removes {} from {label} that your branch does not have:\n\n{}\n\nTo keep \
                 what is there, cancel and use Pull.",
                commits(apart.new.len()),
                named.join("\n")
            )
        };
        let question = Question {
            kind: "git-replace",
            title: format!("Replace the commits of {label}?"),
            detail,
            agree: "Replace",
            enter: Answer::Cancel,
        };
        // Git refuses if someone else has pushed since.
        let lease = format!("--force-with-lease={}:{tip}", follows.there);
        let root = root.to_owned();
        cx.confirm_action(question, move |cx| {
            Git::service(cx)?.start_sync(Operation::Push, &root, &[&lease], cx)
        })
        .map_err(CommandError::failed)
    }

    /// Ends a pull whose sides both have commits, as Git's settings tell or else as the
    /// user answers.
    fn join(&self, root: PathBuf, fork: Fork, cx: &mut CommandContext<'_>) {
        let Fork {
            with,
            label,
            apart,
            rebases,
        } = fork;
        if apart.new.is_empty() {
            let message = format!("{label} has nothing new. You rebased or amended its commits");
            return self.finish_sync(message, Tone::Warning, cx);
        }
        let new = commits(apart.there);
        self.finish_sync(format!("Fetched {new} of {label}"), Tone::Info, cx);
        let started = match rebases {
            Some(rebases) => {
                let join = if rebases {
                    Operation::Rebase
                } else {
                    Operation::Merge
                };
                (self.start_sync(join, &root, &[&with], cx)).map_err(|error| error.to_string())
            }
            None => {
                let question = Question {
                    kind: "git-pull",
                    title: format!("Rebase onto {label}?"),
                    detail: format!(
                        "{label} has {new} that you do not have, and you have {} of your own. \
                         Rebase puts yours on top.\n\nTo join both with a merge commit instead, \
                         cancel and use Merge Branch.",
                        commits(apart.here)
                    ),
                    agree: "Rebase",
                    enter: Answer::Agree,
                };
                cx.confirm_action(question, move |cx| {
                    Git::service(cx)?.start_sync(Operation::Rebase, &root, &[&with], cx)
                })
            }
        };
        if let Err(error) = started {
            cx.shell.report_failure(error);
        }
    }

    /// Goes on with what waits for the user in the worktree at `root`, or gives it up.
    /// That asks first, because it loses what the user decided.
    pub(super) fn end_merge(
        &self,
        op: Operation,
        root: PathBuf,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.idle()?;
        let merge = self.sync_state(&root, op)?;
        let merge = merge.ok_or_else(|| CommandError::failed(NOTHING_WAITS))?;
        let name = merge.operation.map_or("merge", InProgress::name);
        let (kind, title, detail, agree) = match op {
            Operation::Continue if is_ended_by_commit(&merge) => {
                return self.commit_merge(root, cx);
            }
            Operation::Continue => return self.start_sync(op, &root, &[], cx),
            Operation::Skip => (
                "git-skip",
                "Skip this commit?".to_owned(),
                format!(
                    "{}\n\nThe {name} goes on without its changes. What you decided about them \
                     is lost.",
                    merge.title
                ),
                "Skip",
            ),
            _ => (
                "git-abort",
                format!("Abort the {name}?"),
                format!(
                    "{}\n\nEverything is as before the {name} again. What you decided since then \
                     is lost.",
                    merge.title
                ),
                "Abort",
            ),
        };
        let question = Question {
            kind,
            title,
            detail,
            agree,
            enter: Answer::Cancel,
        };
        cx.confirm_action(question, move |cx| {
            Git::service(cx)?.start_sync(op, &root, &[], cx)
        })
        .map_err(CommandError::failed)
    }

    /// Starts `op` in the worktree at `root`, after the user's edits there were saved if
    /// Git changes files. `names` starts with the branch or the commit that it is about.
    pub(super) fn start_sync(
        &self,
        op: Operation,
        root: &Path,
        names: &[&str],
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.idle()?;
        let state = self.sync_state(root, op)?.and_then(|merge| merge.operation);
        let lease = if op.writes_files() {
            if self.save_first(op, root, names, cx)? {
                return Ok(());
            }
            Some(self.reserve_worktree(root, cx.shell)?)
        } else {
            None
        };
        let args = op.arguments(names, state);
        let label = match names.first() {
            _ if op == Operation::Push => "Git push".to_owned(),
            Some(name) => {
                let (verb, name) = match op {
                    Operation::New => ("new branch", *name),
                    Operation::Merge => ("merge", short(name)),
                    Operation::Rebase => ("rebase", short(name)),
                    Operation::Pick => ("cherry-pick", &name[..SHORT_ID]),
                    Operation::Revert => ("revert", &name[..SHORT_ID]),
                    _ => ("switch", short(name)),
                };
                format!("Git {verb} {name}")
            }
            None if op.ends_merge() || matches!(op, Operation::Stash | Operation::Pop) => {
                format!("Git {}", args.join(" "))
            }
            None => format!("Git {}", args[0]),
        };
        let task = if op == Operation::Pull {
            Task::Pull
        } else {
            Task::Run {
                args: args.into_iter().map(str::to_owned).collect(),
                merges: op.merges(),
                adds: matches!(op, Operation::Merge | Operation::Rebase | Operation::Pick),
            }
        };
        let mut output = self.sync.output.borrow_mut();
        output.clear();
        let line = format!("{label} · {}", root.display());
        output.push(TextLine::new(line, Tone::Info));
        drop(output);
        self.report_sync(format!("{label} running…"), Tone::Info, cx.shell);
        cx.shell.trace_mut().record("git.task-started", &label);
        self.actions.busy.set(true);
        let root = root.to_owned();
        let work = DoTask {
            root: root.clone(),
            task,
        };
        let mut action = Some(Action { label, root, lease });
        let running = self.host.start(work, move |told, cx| {
            let Some(git) = cx.services.get::<Git>() else {
                return;
            };
            match told {
                Told::Event(News::Asks(asked)) => {
                    let title = action.as_ref().map_or("Git", |action| &action.label);
                    actions::ask(title, asked, &git.sync.running, cx);
                }
                Told::Event(News::Printed(lines)) => {
                    let lines = (lines.iter()).map(|line| TextLine::output(line, Tone::Normal));
                    git.sync.output.borrow_mut().extend(lines);
                }
                Told::Ended(answer) => {
                    if let Some(action) = action.take() {
                        git.end_task(action, answer, cx);
                    }
                }
            }
        });
        self.sync.running.replace(Some(running));
        Ok(())
    }

    /// Has the editors save what the user changed in the worktree at `root`, since `op`
    /// works with the files on disk. Returns whether it starts by itself after that.
    fn save_first(
        &self,
        op: Operation,
        root: &Path,
        names: &[&str],
        cx: &mut CommandContext<'_>,
    ) -> Result<bool, CommandError> {
        let unsaved = self.unsaved_in(root, cx.shell);
        if unsaved.is_empty() {
            return Ok(false);
        }
        let waiting = Waiting {
            operation: op,
            root: root.to_owned(),
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        };
        if !self.workspace.asks_before_saving() {
            return self.save_for(waiting, cx).map(|()| true);
        }
        let question = Question {
            kind: "save-before-git",
            title: "Save files before Git changes them?".into(),
            detail: format!(
                "Git works with the files on disk. Files to save or wait for:\n{}",
                actions::named(&unsaved, root)
            ),
            agree: "Save and Continue",
            enter: Answer::Agree,
        };
        cx.confirm_action(question, move |cx| Git::service(cx)?.save_for(waiting, cx))
            .map_err(CommandError::failed)?;
        Ok(true)
    }

    /// Saves the edits in the worktree of `waiting`, which starts when that is done.
    fn save_for(&self, waiting: Waiting, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.idle()?;
        let unsaved = self.unsaved_in(&waiting.root, cx.shell);
        let files = actions::named(&unsaved, &waiting.root);
        for (file, status) in &unsaved {
            if !status.saving && !save_exactly(file, cx)? {
                return Err(CommandError::failed(format!("Cannot save {files}")));
            }
        }
        cx.shell.set_status(format!("Saving {files}…"));
        self.sync.waiting.replace(Some(waiting));
        self.actions.busy.set(true);
        Ok(())
    }

    /// Goes on with the task that waits for the user's edits, once these are on disk.
    pub(super) fn start_waiting(&self, cx: &mut CommandContext<'_>) {
        let Some(waiting) = self.sync.waiting.take() else {
            return;
        };
        let mut unsaved = self.unsaved_in(&waiting.root, cx.shell);
        if unsaved.values().any(|status| status.saving) {
            self.sync.waiting.replace(Some(waiting));
            return;
        }
        self.actions.busy.set(false);
        unsaved.retain(|_, status| status.error.is_some());
        let started = if unsaved.is_empty() {
            let names: Vec<_> = waiting.names.iter().map(String::as_str).collect();
            self.start_sync(waiting.operation, &waiting.root, &names, cx)
        } else {
            let files = actions::named(&unsaved, &waiting.root);
            Err(CommandError::failed(format!("cannot save {files}")))
        };
        if let Err(error) = started {
            (cx.shell).report_failure(format!("Git did not start: {error}"));
        }
    }

    fn unsaved_in(&self, root: &Path, shell: &Shell) -> BTreeMap<PathBuf, SaveStatus> {
        let identities = self.repositories.borrow().linked_files(root);
        actions::unsaved_files(shell, root, identities.as_deref())
    }

    /// Tells how a task ended, and leads the user on if there is more to do.
    fn end_task(&self, action: Action, end: Result<TaskEnd, String>, cx: &mut CommandContext<'_>) {
        let Action { label, root, lease } = action;
        let writes_files = lease.is_some();
        drop(lease);
        let end = match end {
            Ok(TaskEnd {
                fork: Some(fork), ..
            }) => return self.join(root, fork, cx),
            Ok(end) => end,
            Err(error) => {
                return self.finish_sync(format!("{label} failed: {error}"), Tone::Error, cx);
            }
        };
        if writes_files {
            self.end_review_of_file(&root, cx.shell);
        }
        let is_behind = |line: &TextLine| line.text.trim_end().ends_with(UNFETCHED);
        let (result, tone) = match end.outcome {
            TaskOutcome::Exited(0) if end.is_unchanged => {
                let reason = "changed nothing: the branch has all of it already";
                (reason.into(), Tone::Info)
            }
            TaskOutcome::Exited(0) => ("completed".into(), Tone::Info),
            TaskOutcome::Exited(_) if self.sync.output.borrow().iter().any(is_behind) => {
                return self.pull_first(root, cx);
            }
            TaskOutcome::Exited(_) if end.conflicts > 0 => {
                // The user goes on there.
                cx.shell.show_view(ViewId::literal(VIEW));
                open_at_conflict(cx.shell, &root);
                let files = counted(end.conflicts, "file");
                (format!("stopped at conflicts in {files}"), Tone::Warning)
            }
            TaskOutcome::Cancelled => ("cancelled".into(), Tone::Warning),
            TaskOutcome::Exited(code) => (format!("failed (exit {code})"), Tone::Error),
            TaskOutcome::Signalled(signal) => (format!("failed (signal {signal})"), Tone::Error),
        };
        self.finish_sync(format!("{label} {result}"), tone, cx);
    }

    /// Offers a pull after a push that would have lost commits of someone else.
    fn pull_first(&self, root: PathBuf, cx: &mut CommandContext<'_>) {
        self.finish_sync("Git push refused".into(), Tone::Warning, cx);
        let question = Question {
            kind: "git-pull-first",
            title: "Pull first?".into(),
            detail: "The remote branch has commits that you do not have, so Git refused the \
                     push. Pull gets them, and then you can push again."
                .into(),
            agree: "Pull",
            enter: Answer::Agree,
        };
        let asked = cx.confirm_action(question, move |cx| {
            Git::service(cx)?.start_sync(Operation::Pull, &root, &[], cx)
        });
        if let Err(error) = asked {
            cx.shell.report_failure(error);
        }
    }

    /// Only what failed brings the text of Git to the front. The status bar tells
    /// the rest.
    fn finish_sync(&self, message: String, tone: Tone, cx: &mut CommandContext<'_>) {
        if tone == Tone::Error {
            cx.shell.show_failure(&ViewId::literal(OUTPUT));
        }
        self.sync.running.replace(None);
        self.actions.busy.set(false);
        cx.shell.trace_mut().record("git.task-finished", &message);
        self.report_sync(message, tone, cx.shell);
        self.count_write();
        self.refresh_after_write(cx);
    }

    pub(super) fn report_sync(&self, message: String, tone: Tone, shell: &mut Shell) {
        let summary = TextLine::new(message.as_str(), tone);
        self.sync.summary.replace(Some(summary));
        match tone {
            Tone::Error => shell.set_failure(message, ViewId::literal(OUTPUT)),
            _ => shell.set_status(message),
        }
    }

    /// Keeps the open files, which have no unsaved edits, as they are until native Git
    /// exits.
    fn reserve_worktree(&self, root: &Path, shell: &mut Shell) -> Result<Arc<()>, CommandError> {
        let identities = self.repositories.borrow().linked_files(root);
        let mut files = Vec::new();
        let mut sessions = Vec::new();
        for doc in shell.documents() {
            let Some(session) = doc.provider.session() else {
                continue;
            };
            let Some(path) = session.backing_path() else {
                continue;
            };
            let identity = session.file_identity();
            if actions::worktree_file(&path, identity, root, identities.as_deref()) {
                if let Some(reason) = shell.file_reservation_reason(&path, identity) {
                    return Err(CommandError::failed(reason));
                }
                files.push((path, identity));
                if !session.is_read_only() {
                    sessions.push(session);
                }
            }
        }
        let lease = shell
            .reserve_edit(files)
            .ok_or_else(|| CommandError::failed("A workspace edit is in progress"))?;
        for session in sessions {
            session
                .protect_edits(&lease)
                .map_err(CommandError::failed)?;
        }
        Ok(lease)
    }
}

impl ViewProvider for Printed {
    fn content(&self, _: &Shell) -> ViewContent {
        let output = self.0.sync.output.borrow();
        ViewContent::Text(TextModel {
            lines: output.clone(),
            empty_hint: "Git task output appears here".into(),
            header: self.0.sync.summary.borrow().clone().map(|mut line| {
                if output.dropped() != 0 {
                    let note = format!(" · {} older lines omitted", output.dropped());
                    line.text.push_str(&note);
                }
                line
            }),
            ..TextModel::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::tests::{await_git, changes_rows, platform, send},
        *,
    };
    use crate::repository::tests::{git, printed};
    use retrowork_platform::Platform;
    use std::{fs, time::Instant};

    /// The buttons above the changed files.
    fn waiting(platform: &Platform) -> Vec<String> {
        let bar = changes_rows(platform).bar.unwrap_or_default();
        let ready = bar.actions.into_iter().filter(|action| action.enabled);
        ready.map(|action| action.label).collect()
    }

    /// Presses the button of `command` above the changed files once it is `label`.
    fn press(platform: &mut Platform, command: &str, label: &str) {
        await_git(platform, |platform| {
            waiting(platform).iter().any(|waiting| waiting == label)
        });
        let (action, text) = (command.to_owned(), String::new());
        send(platform, ViewEvent::InputAction { action, text }).unwrap();
        platform.flush_requests().unwrap();
    }

    /// Waits for a question, answers it, and returns what it said.
    fn answer(platform: &mut Platform, agreed: bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        let question = loop {
            if let Some(question) = platform.shell_mut().take_confirmation() {
                break question;
            }
            assert!(Instant::now() < deadline, "{}", platform.shell().status());
            platform.wait(Duration::from_millis(50));
            platform.pump();
        };
        platform.answer_confirmation(&question, agreed);
        question.question().detail.clone()
    }

    /// Waits until there is nothing to push and nothing to pull.
    fn await_even(platform: &mut Platform) {
        await_git(platform, |platform| changes_rows(platform).bar.is_none());
    }

    #[test]
    fn commits_that_wait_are_pushed_and_pulled_without_losing_any() {
        let directory = tempfile::tempdir().unwrap();
        let folder = directory.path().canonicalize().unwrap();
        let [hub, root, other] = ["hub", "root", "other"].map(|name| folder.join(name));
        fs::create_dir(&hub).unwrap();
        git(&hub, &["init", "-q", "--bare", "-b", "main"]);
        let clone = |to: &Path| {
            git(
                &folder,
                &["clone", "-q", hub.to_str().unwrap(), to.to_str().unwrap()],
            );
            for (key, value) in [("user.name", "T"), ("user.email", "t@example.com")] {
                git(to, &["config", key, value]);
            }
            git(to, &["config", "commit.gpgsign", "false"]);
        };
        let commit = |root: &Path, name: &str| {
            fs::write(root.join(name), name).unwrap();
            git(root, &["add", name]);
            let author = format!("--author=T <{}>", root.display());
            git(root, &["commit", "-q", "-m", name, &author]);
        };
        let tip = |root: &Path, name: &str| printed(root, &["rev-parse", name]);
        let pushed = || fs::read(hub.join("refs/heads/topic")).unwrap();
        clone(&root);
        // Opening a folder as a project gives it a configuration.
        fs::write(root.join(".git/info/exclude"), ".retrowork\n").unwrap();
        commit(&root, "base");
        git(&root, &["push", "-q", "-u", "origin", "HEAD:main"]);
        git(&root, &["switch", "-q", "-c", "topic"]);
        commit(&root, "one");

        let mut platform = platform();
        let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
        let project = serde_json::json!({ "directory": root });
        platform.execute(&open, Some(&project)).unwrap();
        // The new branch gets one with the same name there.
        press(&mut platform, PUSH, "Push 1 Commit");
        await_even(&mut platform);
        assert_eq!(pushed(), tip(&root, "topic"));

        // The amended commit takes the place of the one before.
        git(&root, &["commit", "-q", "--amend", "-m", "One"]);
        press(&mut platform, PUSH, "Push 1 Commit…");
        assert!(answer(&mut platform, true).ends_with("Nothing is lost."));
        await_even(&mut platform);
        assert_eq!(pushed(), tip(&root, "topic"));

        // Someone else pushes to the branch as well.
        clone(&other);
        git(&other, &["switch", "-q", "topic"]);
        commit(&other, "two");
        git(&other, &["push", "-q"]);
        commit(&root, "three");
        press(&mut platform, PUSH, "Push 1 Commit");
        assert!(answer(&mut platform, true).contains("Git refused the push"));
        assert!(answer(&mut platform, false).contains("1 commit of your own"));
        press(&mut platform, PUSH, "Push 1 Commit…");
        let lost = answer(&mut platform, false);
        assert!(
            lost.starts_with("Push removes 1 commit from origin/topic"),
            "{lost}"
        );
        assert!(lost.contains(" two\n"), "{lost}");
        press(&mut platform, PULL, "Pull 1 Commit");
        assert!(answer(&mut platform, true).contains("1 commit of your own"));
        press(&mut platform, PUSH, "Push 1 Commit");
        assert_eq!(tip(&root, "topic~1"), tip(&other, "topic"));
        await_even(&mut platform);
        assert_eq!(pushed(), tip(&root, "topic"));
    }
}
