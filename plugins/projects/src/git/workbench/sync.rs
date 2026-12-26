//! Branch dialogs and native synchronization for the active project's worktree.

use std::{cell::Cell, os::unix::ffi::OsStrExt as _};

use retrowork_platform::{FocusTarget, InputAction, InputModel};

use super::*;
use crate::git::mutation;

const OUTPUT: &str = "git.output";
const SWITCH: &str = "git.switch-branch";
const NEW: &str = "git.new-branch";
const COMMIT: &str = "git.commit";
const MAX_BRANCHES: usize = 10_000;
const MAX_MATCHES: usize = 100;

/// The native operation whose metadata is present in this worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InProgress {
    Merge,
    Rebase,
}

impl InProgress {
    pub(super) fn description(self) -> &'static str {
        match self {
            Self::Merge => " · Merge in progress",
            Self::Rebase => " · Rebase in progress",
        }
    }

    fn command(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Rebase => "rebase",
        }
    }
}

/// Uses Git's per-worktree metadata location, including linked worktrees.
pub(super) fn in_progress(root: &Path) -> Result<Option<InProgress>, String> {
    let output = git_query(root, ["rev-parse", "--absolute-git-dir"])?;
    let directory = Path::new(std::ffi::OsStr::from_bytes(
        output.strip_suffix(b"\n").ok_or("Missing Git directory")?,
    ));
    let exists = |marker: &str| {
        directory
            .join(marker)
            .try_exists()
            .map_err(|error| format!("Cannot read Git repository state ({marker}): {error}"))
    };
    if exists("rebase-merge")? || exists("rebase-apply/rebasing")? {
        Ok(Some(InProgress::Rebase))
    } else if exists("MERGE_HEAD")? {
        Ok(Some(InProgress::Merge))
    } else {
        Ok(None)
    }
}

fn git_query<const N: usize>(root: &Path, args: [&str; N]) -> Result<Vec<u8>, String> {
    mutation::checked(task::capture_bytes(
        &mutation::git(root).args(args),
        64 * 1024,
        Duration::from_secs(2),
        &task::Cancellation::default(),
    )?)
}

fn current_branch(root: &Path) -> Result<String, String> {
    let branch = git_query(root, ["symbolic-ref", "--quiet", "HEAD"])
        .map_err(|error| format!("Cannot read the current branch: {error}"))?;
    String::from_utf8(branch.strip_suffix(b"\n").unwrap_or(&branch).to_vec())
        .map_err(|_| "The current branch name is not UTF-8".into())
}

/// Identifies the branch and the temporary ref owned by one Pull.
struct PullSource {
    branch: String,
    reference: String,
    _name: tempfile::TempDir,
}

impl PullSource {
    fn remove(&self, root: &Path) -> Result<(), String> {
        git_query(root, ["update-ref", "--no-deref", "-d", &self.reference])
            .map(drop)
            .map_err(|error| format!("Cannot remove temporary ref {}: {error}", self.reference))
    }

    /// Runs after Git exits, even if the fetch failed or was cancelled after publishing its ref.
    fn finish_fetch(
        &self,
        root: &Path,
        fetched: bool,
    ) -> Result<Option<task::ProcessSpec>, String> {
        let merge = fetched.then(|| pull_merge(root, self)).transpose();
        self.remove(root)?;
        merge
    }
}

/// Fetches the configured source explicitly into a ref that no other Pull shares.
fn pull_fetch(root: &Path) -> Result<(task::ProcessSpec, PullSource), String> {
    let branch = current_branch(root)?;
    let target = git_query(
        root,
        [
            "for-each-ref",
            "--format=%(upstream:remotename)%00%(upstream:remoteref)",
            &branch,
        ],
    )?;
    let target = std::str::from_utf8(&target).map_err(|_| "The upstream name is not UTF-8")?;
    let (remote, reference) = target
        .strip_suffix('\n')
        .and_then(|target| target.split_once('\0'))
        .filter(|(remote, reference)| {
            !remote.is_empty()
                && reference.starts_with("refs/")
                && !reference.contains(['*', ':', '\n', '\0'])
        })
        .ok_or("The current branch has no configured upstream to fetch")?;
    let name = tempfile::Builder::new()
        .prefix("pull-")
        .rand_bytes(24)
        .tempdir()
        .map_err(|error| format!("Cannot reserve a temporary Git ref name: {error}"))?;
    let temporary_ref = format!(
        "refs/worktree/retrowork/{}",
        name.path()
            .file_name()
            .expect("temporary directory name")
            .to_string_lossy()
    );
    let refspec = format!("{reference}:{temporary_ref}");
    let mut fetch = mutation::git(root).args([
        "fetch",
        "--no-all",
        "--no-recurse-submodules",
        "--no-write-fetch-head",
        "--",
        remote,
        &refspec,
    ]);
    fetch.merge_output = true;
    fetch.env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
    Ok((
        fetch,
        PullSource {
            branch,
            reference: temporary_ref,
            _name: name,
        },
    ))
}

/// Resolves the fetched commit before removing the temporary ref.
fn pull_merge(root: &Path, source: &PullSource) -> Result<task::ProcessSpec, String> {
    if current_branch(root)? != source.branch {
        return Err("The current branch changed during Pull".into());
    }
    let output = git_query(
        root,
        [
            "rev-parse",
            "--verify",
            &format!("{}^{{commit}}", source.reference),
        ],
    )?;
    let oid = std::str::from_utf8(&output)
        .map_err(|_| "Git returned an invalid commit ID")?
        .trim_end_matches('\n');
    // Native pull does not forward the ignored-file overwrite guard to merge.
    let mut merge = mutation::git(root).args([
        "-c",
        "submodule.recurse=false",
        "merge",
        "--ff-only",
        "--no-overwrite-ignore",
        "--no-autostash",
        "--no-squash",
        oid,
    ]);
    merge.merge_output = true;
    Ok(merge)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Switch,
    New,
    Fetch,
    Pull,
    Push,
    Abort,
    Continue,
    Stash,
    Pop,
    Cancel,
    Output,
}

impl Operation {
    /// Every operation with its name, its title and its place in the Git menu.
    const ALL: [(Self, &'static str, &'static str, i32); 11] = [
        (Self::Fetch, "fetch", "Fetch", 200),
        (Self::Pull, "pull", "Pull", 201),
        (Self::Push, "push", "Push", 202),
        (Self::Switch, "switch-branch", "Switch Branch…", 300),
        (Self::New, "new-branch", "New Branch…", 301),
        (Self::Stash, "stash", "Stash", 400),
        (Self::Pop, "pop", "Pop Stash", 401),
        (Self::Continue, "continue", "Continue", 500),
        (Self::Abort, "abort", "Abort", 501),
        (Self::Cancel, "cancel", "Cancel Git Task", 502),
        (Self::Output, "output", "Git Output", 600),
    ];

    fn writes_files(self) -> bool {
        matches!(
            self,
            Self::Switch
                | Self::New
                | Self::Pull
                | Self::Abort
                | Self::Continue
                | Self::Stash
                | Self::Pop
        )
    }

    fn arguments(self, name: Option<&str>, state: Option<InProgress>) -> Vec<&str> {
        match self {
            Self::Switch | Self::New => {
                let name = name.expect("branch chosen in the dialog");
                let mut args = vec![
                    "switch",
                    "--no-guess",
                    "--no-overwrite-ignore",
                    "--no-recurse-submodules",
                ];
                if self == Self::New {
                    args.extend(["--create", name]);
                } else {
                    if name.starts_with("refs/remotes/") {
                        args.push("--track");
                    }
                    args.extend(["--", name.strip_prefix("refs/heads/").unwrap_or(name)]);
                }
                args
            }
            Self::Fetch => vec!["fetch"],
            Self::Pull => vec!["pull"],
            Self::Push => vec!["push"],
            Self::Stash => vec!["stash", "push"],
            Self::Pop => vec!["stash", "pop"],
            Self::Abort | Self::Continue => vec![
                state.expect("operation in progress").command(),
                if self == Self::Abort {
                    "--abort"
                } else {
                    "--continue"
                },
            ],
            Self::Cancel | Self::Output => unreachable!("controls do not start Git"),
        }
    }
}

pub(super) struct Branch {
    /// Its full name.
    pub(super) reference: String,
    /// Its short name and whether it is a local or a remote one.
    pub(super) label: String,
    search: String,
}

/// Lists the local and the remote branches. Performs repository I/O.
pub(super) fn read_branches(root: &Path) -> Result<Vec<Branch>, String> {
    let read = || -> Result<Vec<Branch>, String> {
        let repo = repository::discover(root)
            .map_err(|error| error.to_string())?
            .filter(|repo| repo.workdir() == Some(root))
            .ok_or("The worktree changed")?;
        let refs = repo.references().map_err(|error| error.to_string())?;
        let mut branches = Vec::new();
        for (iter, prefix, kind) in [
            (
                refs.local_branches().map_err(|error| error.to_string())?,
                "refs/heads/",
                "Local",
            ),
            (
                refs.remote_branches().map_err(|error| error.to_string())?,
                "refs/remotes/",
                "Remote",
            ),
        ] {
            for (index, reference) in iter.enumerate() {
                if index == MAX_BRANCHES {
                    return Err("Too many Git branches to list".into());
                }
                let reference = reference.map_err(|error| error.to_string())?;
                if matches!(reference.target(), gix::refs::TargetRef::Symbolic(_)) {
                    continue;
                }
                let Ok(full_name) = std::str::from_utf8(reference.name().as_bstr()) else {
                    continue;
                };
                if let Some(name) = full_name.strip_prefix(prefix) {
                    let label = format!("{name} · {kind}");
                    branches.push(Branch {
                        reference: full_name.to_owned(),
                        search: label.to_lowercase(),
                        label,
                    });
                }
            }
        }
        branches.sort_unstable_by(|a, b| a.label.cmp(&b.label));
        Ok(branches)
    };
    read().map_err(|error| format!("Cannot read Git branches: {error}"))
}

#[derive(Default)]
struct BranchForm {
    root: PathBuf,
    revision: u64,
    branches: Vec<Branch>,
    filter: String,
    selected: Option<String>,
    error: Option<String>,
}

impl BranchForm {
    fn matches<'a>(&'a self, filter: &str) -> impl Iterator<Item = &'a Branch> {
        let filter = filter.to_lowercase();
        self.branches
            .iter()
            .filter(move |branch| branch.search.contains(&filter))
    }

    fn input(&self, operation: Operation, enabled: bool) -> InputModel {
        let (placeholder, id, label) = if operation == Operation::New {
            ("Branch name", "create", "Create")
        } else {
            ("Filter branches", "switch", "Switch")
        };
        InputModel {
            revision: self.revision,
            placeholder: placeholder.into(),
            actions: vec![InputAction {
                id,
                label: label.into(),
                enabled,
            }],
            ..InputModel::default()
        }
    }
}

#[derive(Default)]
pub(super) struct Sync {
    form: RefCell<BranchForm>,
    output: RefCell<TextLog>,
    summary: RefCell<Option<TextLine>>,
    running: Cell<bool>,
    cancelled: Cell<bool>,
    pub(super) fetch_finished: RefCell<Option<Receiver<()>>>,
}

impl Sync {
    pub(super) fn running(&self) -> bool {
        self.running.get()
    }
}

struct SyncView(Rc<Git>, Operation);

impl Git {
    pub(super) fn contribute_sync(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        cx.menu(MenuId::literal(MENU_GIT), "Git", 170)?;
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
            .available_when(move |_, _, _| {
                available
                    .sync_available(operation)
                    .map_err(|error| error.to_string())
            });
            // These have a meaning only while Git waits for them.
            let waits = matches!(
                operation,
                Operation::Continue | Operation::Abort | Operation::Cancel
            );
            cx.register_command(if waits {
                command.hide_when_unavailable()
            } else {
                command
            })?;
            let title = label.trim_start_matches("Git ");
            cx.menu_item(MenuId::literal(MENU_GIT), name, title, id, None, order)?;
        }
        cx.key_binding("ctrl-alt-b", CommandId::literal("git.switch-branch"), None)?;
        self.contribute_commit(cx)?;
        for (command, words) in [
            (COMMIT, &["check in"] as &[_]),
            (SWITCH, &["checkout"] as &[_]),
            (NEW, &["create branch"] as &[_]),
            ("git.pull", &["update"] as &[_]),
            ("git.push", &["upload"] as &[_]),
        ] {
            cx.command_keywords(&CommandId::literal(command), words)?;
        }
        for (view, title, location, operation) in [
            (
                SWITCH,
                "Switch Branch",
                ViewLocation::Dialog,
                Operation::Switch,
            ),
            (NEW, "New Branch", ViewLocation::Dialog, Operation::New),
            (
                OUTPUT,
                "Git Output",
                ViewLocation::Bottom,
                Operation::Output,
            ),
        ] {
            cx.view(
                ViewId::literal(view),
                title,
                location,
                56,
                Rc::new(SyncView(self.clone(), operation)),
            )?;
        }
        cx.view_on_demand(&ViewId::literal(OUTPUT))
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
        cx.key_binding("ctrl-k", CommandId::literal(COMMIT), None)
    }

    fn sync_root(&self) -> Result<PathBuf, CommandError> {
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

    fn sync_state(&self, root: &Path, op: Operation) -> Result<Option<InProgress>, CommandError> {
        if matches!(op, Operation::Fetch | Operation::Push) {
            return Ok(None);
        }
        let repos = self.repositories.borrow();
        let state = repos
            .operations
            .get(root)
            .ok_or_else(|| CommandError::failed("Waiting for Git repository state"))?;
        let state = state.as_ref().map_err(CommandError::failed)?;
        match (state, op) {
            (Some(_), Operation::Abort | Operation::Continue) => Ok(*state),
            (None, Operation::Abort | Operation::Continue) => {
                Err(CommandError::failed("No merge or rebase in progress"))
            }
            (Some(_), _) => Err(CommandError::failed(
                "Abort or continue the merge or rebase first",
            )),
            (None, _) => Ok(None),
        }
    }

    fn sync_available(&self, op: Operation) -> Result<(), CommandError> {
        match op {
            Operation::Output => Ok(()),
            Operation::Cancel if self.sync.running() => Ok(()),
            Operation::Cancel => Err(CommandError::failed("No Git task is running")),
            _ => {
                self.idle()?;
                self.sync_state(&self.sync_root()?, op)?;
                Ok(())
            }
        }
    }

    fn sync_command(&self, op: Operation, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.sync_available(op)?;
        match op {
            Operation::Output => cx.shell.show_view(ViewId::literal(OUTPUT)),
            Operation::Cancel => {
                self.sync.cancelled.set(true);
                if let Some(task) = self.actions.process.borrow().as_ref() {
                    task.cancel();
                }
            }
            Operation::Switch => {
                let root = self.sync_root()?;
                let target = root.clone();
                self.work(
                    move || read_branches(&target),
                    move |git, result, cx| {
                        git.actions.busy.set(false);
                        match result {
                            Ok(branches) if git.sync_root().as_ref().ok() == Some(&root) => {
                                cx.shell.set_status("");
                                git.show_branch_form(root, branches, SWITCH, cx);
                            }
                            Ok(_) => cx.shell.set_status("The active Git worktree changed"),
                            Err(error) => cx.shell.set_status(error),
                        }
                    },
                )?;
                cx.shell.set_status("Reading Git branches…");
            }
            Operation::New => self.show_branch_form(self.sync_root()?, Vec::new(), NEW, cx),
            _ => self.start_sync(op, &self.sync_root()?, None, cx)?,
        }
        Ok(())
    }

    fn show_branch_form(
        &self,
        root: PathBuf,
        branches: Vec<Branch>,
        view: &'static str,
        cx: &mut CommandContext<'_>,
    ) {
        let revision = self.sync.form.borrow().revision + 1;
        *self.sync.form.borrow_mut() = BranchForm {
            root,
            revision,
            branches,
            ..BranchForm::default()
        };
        cx.shell.show_view(ViewId::literal(view));
        cx.shell
            .request_focus(FocusTarget::ViewInput(ViewId::literal(view)));
    }

    fn start_sync(
        &self,
        op: Operation,
        root: &Path,
        branch: Option<&str>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.idle()?;
        if self.sync_root()? != root {
            return Err(CommandError::failed("The active Git worktree changed"));
        }
        let state = self.sync_state(root, op)?;
        let lease = if op.writes_files() {
            Some(self.reserve_worktree(root, cx.shell)?)
        } else {
            None
        };
        let args = op.arguments(branch, state);
        let mut spec = mutation::git(root).args(args.iter().copied());
        spec.merge_output = true;
        spec.env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
        if op == Operation::Continue {
            spec.env.insert("GIT_EDITOR".into(), ":".into());
        }
        let action = match branch {
            Some(name) if op == Operation::New => format!("Git new branch {name}"),
            Some(name) => format!(
                "Git switch {}",
                name.strip_prefix("refs/heads/")
                    .or_else(|| name.strip_prefix("refs/remotes/"))
                    .unwrap_or(name)
            ),
            None if matches!(
                op,
                Operation::Abort | Operation::Continue | Operation::Stash | Operation::Pop
            ) =>
            {
                format!("Git {}", args.join(" "))
            }
            None => format!("Git {}", args[0]),
        };
        self.sync.cancelled.set(false);
        let launch = if op == Operation::Pull {
            let root = root.to_owned();
            let action = action.clone();
            self.work(
                move || pull_fetch(&root),
                move |git, result, cx| {
                    if git.sync.cancelled.get() {
                        drop(lease);
                        git.finish_sync(format!("{action} cancelled"), Tone::Warning, cx);
                    } else {
                        match result {
                            Ok((spec, source)) => {
                                git.launch_sync(spec, Some(source), lease, action, cx)
                            }
                            Err(error) => {
                                drop(lease);
                                git.finish_sync(
                                    format!("{action} failed: {error}"),
                                    Tone::Error,
                                    cx,
                                );
                            }
                        }
                    }
                },
            )?;
            self.sync.running.set(true);
            None
        } else {
            Some((spec, lease))
        };
        let mut output = self.sync.output.borrow_mut();
        output.clear();
        let task = format!("{action} · {}", root.display());
        output.push(TextLine::new(task, Tone::Info));
        drop(output);
        cx.shell.show_view(ViewId::literal(OUTPUT));
        self.report_sync(format!("{action} running…"), Tone::Info, cx.shell);
        cx.shell.trace_mut().record("git.task-started", &action);
        if let Some((spec, lease)) = launch {
            self.launch_sync(spec, None, lease, action, cx);
        }
        Ok(())
    }

    /// Retains the worktree lease until the final command and its output are delivered.
    fn launch_sync(
        &self,
        spec: task::ProcessSpec,
        pull: Option<PullSource>,
        lease: Option<Arc<()>>,
        action: String,
        cx: &mut CommandContext<'_>,
    ) {
        let inbox = self.inbox.clone();
        let title = action.clone();
        let root = spec.cwd.clone();
        let pull = pull.map(Arc::new);
        let fetch = pull.clone();
        let (finished, receive) = mpsc::channel();
        let mut finished = Some(finished);
        let task = task::spawn(&spec, move |event| {
            let completion: retrowork_platform::Completion = match event {
                TaskEvent::Output(batch) => Box::new(move |cx| {
                    if let Some(git) = cx.services.get::<Git>() {
                        let lines = batch.lines.iter().map(|line| line.shown(Tone::Normal));
                        git.sync.output.borrow_mut().extend(lines);
                    }
                }),
                TaskEvent::Finished { outcome, .. } => {
                    let action = action.clone();
                    let lease = lease.clone();
                    let integrate = fetch.as_deref().map_or(Ok(None), |source| {
                        source.finish_fetch(&root, outcome.succeeded())
                    });
                    // Shutdown can wait for ref cleanup without waiting for inbox delivery.
                    drop(finished.take());
                    Box::new(move |cx| {
                        if let Some(git) = cx.services.get::<Git>() {
                            git.sync_stage_finished(integrate, lease, action, outcome, cx);
                        }
                    })
                }
            };
            let _ = inbox.post_blocking(completion);
        });
        match task {
            Ok(task) => {
                self.sync.running.set(true);
                self.actions.busy.set(true);
                *self.actions.process.borrow_mut() = Some(task);
                *self.sync.fetch_finished.borrow_mut() = pull.is_some().then_some(receive);
            }
            Err(error) => {
                let message = format!("{title} could not start: {error}");
                if let Some(source) = pull {
                    self.clean_failed_fetch(source, spec.cwd, message, cx);
                } else {
                    self.finish_sync(message, Tone::Error, cx);
                }
            }
        }
    }

    /// A runner startup failure can happen after the Git process was launched.
    fn clean_failed_fetch(
        &self,
        source: Arc<PullSource>,
        root: PathBuf,
        message: String,
        cx: &mut CommandContext<'_>,
    ) {
        self.actions.busy.set(false);
        let remove = source.clone();
        let directory = root.clone();
        let report = message.clone();
        if self
            .work(
                move || remove.remove(&directory),
                move |git, result, cx| {
                    let message = result
                        .err()
                        .map_or(report.clone(), |error| format!("{report}. {error}"));
                    git.finish_sync(message, Tone::Error, cx);
                },
            )
            .is_err()
        {
            let message = source
                .remove(&root)
                .err()
                .map_or(message.clone(), |error| format!("{message}. {error}"));
            self.finish_sync(message, Tone::Error, cx);
        }
    }

    fn sync_stage_finished(
        &self,
        integrate: Result<Option<task::ProcessSpec>, String>,
        lease: Option<Arc<()>>,
        action: String,
        mut outcome: TaskOutcome,
        cx: &mut CommandContext<'_>,
    ) {
        match integrate {
            Ok(Some(spec)) if !self.sync.cancelled.get() => {
                self.launch_sync(spec, None, lease, action, cx);
                return;
            }
            Ok(Some(_)) => outcome = TaskOutcome::Cancelled,
            Ok(None) => {}
            Err(error) => {
                drop(lease);
                self.finish_sync(format!("{action} failed: {error}"), Tone::Error, cx);
                return;
            }
        }
        drop(lease);
        let (result, tone) = match outcome {
            TaskOutcome::Exited(0) => ("completed".into(), Tone::Info),
            TaskOutcome::Cancelled => ("cancelled".into(), Tone::Warning),
            TaskOutcome::Exited(code) => (format!("failed (exit {code})"), Tone::Error),
            TaskOutcome::Signalled(signal) => (format!("failed (signal {signal})"), Tone::Error),
        };
        self.finish_sync(format!("{action} {result}"), tone, cx);
    }

    fn finish_sync(&self, message: String, tone: Tone, cx: &mut CommandContext<'_>) {
        self.actions.process.borrow_mut().take();
        self.sync.fetch_finished.borrow_mut().take();
        self.actions.busy.set(false);
        self.sync.running.set(false);
        cx.shell.trace_mut().record("git.task-finished", &message);
        self.report_sync(message, tone, cx.shell);
        self.refresh_after_write(cx);
    }

    fn report_sync(&self, message: String, tone: Tone, shell: &mut Shell) {
        let summary = TextLine::new(message.as_str(), tone);
        self.sync.summary.replace(Some(summary));
        shell.set_status(message);
    }

    /// Excludes pending saves and keeps open buffers clean until native Git exits.
    fn reserve_worktree(&self, root: &Path, shell: &mut Shell) -> Result<Arc<()>, CommandError> {
        let identities = self.repositories.borrow().linked_files(root);
        let dirty = actions::dirty_paths(shell, root, identities.as_deref());
        if !dirty.is_empty() {
            return Err(CommandError::failed(format!(
                "Save open edits: {}",
                dirty.join(", ")
            )));
        }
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

impl ViewProvider for SyncView {
    fn content(&self, _: &Shell) -> ViewContent {
        if self.1 == Operation::Output {
            let output = self.0.sync.output.borrow();
            return ViewContent::Text(TextModel {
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
            });
        }
        let form = self.0.sync.form.borrow();
        if self.1 == Operation::New {
            let task = format!("Create and switch to a branch in {}", form.root.display());
            let mut lines = vec![TextLine::new(task, Tone::Normal)];
            lines.extend((form.error.iter()).map(|error| TextLine::new(error, Tone::Error)));
            return ViewContent::InputForm(lines, form.input(self.1, true));
        }
        let mut matches = form.matches(&form.filter);
        let roots: Vec<_> = matches
            .by_ref()
            .take(MAX_MATCHES)
            .map(|branch| TreeNode::leaf(branch.reference.clone(), branch.label.clone()))
            .collect();
        let enabled = roots.len() == 1
            || roots
                .iter()
                .any(|node| Some(&node.id) == form.selected.as_ref());
        let mut input = form.input(self.1, enabled);
        input.caption = form.error.clone().or_else(|| {
            matches.next().map(|_| {
                format!("Showing the first {MAX_MATCHES} matches. Filter to narrow the list.")
            })
        });
        ViewContent::Tree(TreeModel {
            roots,
            selected: form.selected.clone(),
            empty_hint: "No matching branches".into(),
            input: Some(input),
            ..TreeModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let mut form = self.0.sync.form.borrow_mut();
        let branch = match (self.1, event) {
            (Operation::Switch, ViewEvent::InputEdited(filter)) => {
                form.filter = filter;
                form.selected = None;
                form.error = None;
                return Ok(());
            }
            (Operation::Switch, ViewEvent::TreeSelect(id)) => {
                form.selected = Some(id);
                return Ok(());
            }
            (Operation::Switch, ViewEvent::TreeActivate(id)) => id,
            (
                Operation::Switch,
                ViewEvent::InputSubmitted(text) | ViewEvent::InputAction { text, .. },
            ) => {
                if let Some(selected) = &form.selected {
                    selected.clone()
                } else {
                    let mut matches = form.matches(&text);
                    let only = matches.next().filter(|_| matches.next().is_none());
                    only.map(|branch| branch.reference.clone()).ok_or_else(|| {
                        CommandError::failed("Filter to one branch or select a branch")
                    })?
                }
            }
            (
                Operation::New,
                ViewEvent::InputSubmitted(text) | ViewEvent::InputAction { text, .. },
            ) => text,
            (Operation::New, ViewEvent::InputEdited(_)) => {
                form.error = None;
                return Ok(());
            }
            _ => return Ok(()),
        };
        let valid = if self.1 == Operation::New {
            !branch.trim().is_empty()
                && !branch.starts_with('-')
                && !branch.starts_with("@{-")
                && branch.len() <= 1024
                && !branch.contains('\0')
        } else {
            form.branches
                .iter()
                .any(|candidate| candidate.reference == branch)
        };
        let result = if valid {
            self.0.start_sync(self.1, &form.root, Some(&branch), cx)
        } else {
            Err(CommandError::failed(
                "Enter or select a valid Git branch name",
            ))
        };
        match result {
            Ok(()) => cx.shell.close_dialog(),
            Err(error) => {
                form.error = Some(error.to_string());
                return Err(error);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::repository::tests::{git, init};
    use std::fs;

    #[test]
    fn pull_keeps_its_own_tip_when_another_fetch_replaces_fetch_head() {
        let directory = tempfile::tempdir().unwrap();
        let remote = directory.path().join("remote");
        fs::create_dir(&remote).unwrap();
        init(&remote);
        git(&remote, &["commit", "--allow-empty", "-m", "Base"]);
        let root = directory.path().join("local");
        git(
            directory.path(),
            &["clone", remote.to_str().unwrap(), root.to_str().unwrap()],
        );
        let base = git_query(&root, ["rev-parse", "HEAD"]).unwrap();
        git(&remote, &["commit", "--allow-empty", "-m", "Upstream"]);
        let upstream = git_query(&remote, ["rev-parse", "HEAD"]).unwrap();
        git(&remote, &["switch", "-c", "other", "HEAD^"]);
        git(&remote, &["commit", "--allow-empty", "-m", "Other tip"]);
        let other = git_query(&remote, ["rev-parse", "HEAD"]).unwrap();

        let run = |spec: &task::ProcessSpec| {
            mutation::checked(
                task::capture_bytes(
                    spec,
                    64 * 1024,
                    Duration::from_secs(5),
                    &task::Cancellation::default(),
                )
                .unwrap(),
            )
            .unwrap();
        };
        let (fetch, interrupted) = pull_fetch(&root).unwrap();
        run(&fetch);
        assert_eq!(
            git_query(&root, ["rev-parse", "--verify", &interrupted.reference]).unwrap(),
            upstream
        );
        assert!(interrupted.finish_fetch(&root, false).unwrap().is_none());
        assert!(git_query(&root, ["rev-parse", "--verify", &interrupted.reference]).is_err());
        assert_eq!(git_query(&root, ["rev-parse", "HEAD"]).unwrap(), base);

        let (retry, source) = pull_fetch(&root).unwrap();
        assert_ne!(source.reference, interrupted.reference);
        run(&retry);
        git(&root, &["fetch", "origin", "refs/heads/other"]);
        assert_eq!(
            git_query(&root, ["rev-parse", "FETCH_HEAD"]).unwrap(),
            other
        );
        git(
            &root,
            &["merge-base", "--is-ancestor", "HEAD", "FETCH_HEAD"],
        );
        assert_ne!(upstream, other);

        let merge = source.finish_fetch(&root, true).unwrap().unwrap();
        assert!(git_query(&root, ["rev-parse", "--verify", &source.reference]).is_err());
        run(&merge);
        assert_eq!(git_query(&root, ["rev-parse", "HEAD"]).unwrap(), upstream);
    }

    #[test]
    fn git_sync_reads_worktree_state_and_packed_branch_refs() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        init(&root);
        git(&root, &["commit", "--allow-empty", "-m", "Base"]);
        git(&root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(
            &root,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        git(&root, &["pack-refs", "--all"]);
        let linked = root.join("linked");
        git(
            &root,
            &["worktree", "add", linked.to_str().unwrap(), "-b", "linked"],
        );

        let references = read_branches(&linked).unwrap();
        assert_eq!(
            references
                .iter()
                .map(|branch| branch.reference.as_str())
                .collect::<Vec<_>>(),
            [
                "refs/heads/linked",
                "refs/heads/main",
                "refs/remotes/origin/main"
            ]
        );
        assert_eq!(in_progress(&linked), Ok(None));
        let metadata = root.join(".git/worktrees/linked");
        fs::write(metadata.join("MERGE_HEAD"), "").unwrap();
        assert_eq!(in_progress(&linked), Ok(Some(InProgress::Merge)));
        assert_eq!(in_progress(&root), Ok(None));
        fs::remove_file(metadata.join("MERGE_HEAD")).unwrap();
        let rebase = metadata.join("rebase-apply");
        fs::create_dir(&rebase).unwrap();
        fs::write(rebase.join("applying"), "").unwrap();
        assert_eq!(in_progress(&linked), Ok(None));
        fs::remove_file(rebase.join("applying")).unwrap();
        fs::write(rebase.join("rebasing"), "").unwrap();
        assert_eq!(in_progress(&linked), Ok(Some(InProgress::Rebase)));
        fs::remove_dir_all(rebase).unwrap();
        assert_eq!(in_progress(&linked), Ok(None));
    }
}
