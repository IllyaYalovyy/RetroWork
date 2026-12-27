//! Branch dialogs and native synchronization for the active project's worktree.

use std::{cell::Cell, iter};

use gix::{ObjectId, bstr::ByteSlice as _, config::Boolean};
use retrowork_platform::{
    Answer, BarModel, FocusTarget, InputAction, InputModel, Question, counted,
    review::left_to_merge,
};

use super::{
    conflicts::{is_ended_by_commit, refusal},
    review::open_at_conflict,
    *,
};
use crate::git::{
    comparison::short,
    merge::InProgress,
    mutation,
    upstream::{Apart, Followed},
};

const OUTPUT: &str = "git.output";
const SWITCH: &str = "git.switch-branch";
const NEW: &str = "git.new-branch";
const MERGE: &str = "git.merge-branch";
const REBASE: &str = "git.rebase";
const COMMIT: &str = "git.commit";
pub(super) const UNDO_COMMIT: &str = "git.undo-commit";
const PULL: &str = "git.pull";
const PUSH: &str = "git.push";
pub(super) const CONTINUE: &str = "git.continue";
pub(super) const ABORT: &str = "git.abort";
const MAX_BRANCHES: usize = 10_000;
const MAX_MATCHES: usize = 100;
/// How many digits of a commit's id name it.
const SHORT_ID: usize = 7;
/// The most commits that a question names.
const MAX_NAMED: usize = 8;
/// What Git writes behind a branch that it does not push, because the remote one has
/// commits that were not fetched yet.
const UNFETCHED: &str = "(fetch first)";
const NOTHING_WAITS: &str = "No merge or rebase in progress";

fn git_query<const N: usize>(root: &Path, args: [&str; N]) -> Result<Vec<u8>, String> {
    mutation::checked(task::capture_bytes(
        &mutation::git(root).args(args),
        64 * 1024,
        Duration::from_secs(2),
        &task::Cancellation::default(),
    )?)
}

/// The commit that is checked out in the worktree at `root`. Performs repository I/O.
fn head(root: &Path) -> Option<ObjectId> {
    Some(gix::open(root).ok()?.head_id().ok()?.detach())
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
    fn finish_fetch(&self, root: &Path, fetched: bool) -> Result<Next, String> {
        let next = if fetched {
            pull_merge(root, self)
        } else {
            Ok(Next::Nothing)
        };
        self.remove(root)?;
        next
    }
}

/// What follows the first step of an operation.
enum Next {
    Nothing,
    Run(task::ProcessSpec),
    Join(Box<Fork>),
}

/// The two sides of a pull that both have commits of their own.
struct Fork {
    /// The remote side as Git knows it, and as the user does.
    with: String,
    label: String,
    apart: Apart,
    /// How the settings of Git join them.
    join: Option<Operation>,
}

impl Fork {
    /// Compares the branch of a pull with `there`, the last commit that it fetched.
    /// Returns `None` if one side has all commits. Performs repository I/O.
    fn read(root: &Path, branch: &str, there: &str) -> gix::Result<Option<Self>> {
        let repo = repository::discover(root)?.filter(|repo| repo.workdir() == Some(root));
        let Some(repo) = repo else {
            return Ok(None);
        };
        let head = repo.head()?;
        let (Some(name), Some(here)) = (head.referent_name(), head.id()) else {
            return Ok(None);
        };
        let there = ObjectId::from_hex(there.as_bytes()).map_err(gix::Error::from_error)?;
        let apart = Apart::read(&repo, here.detach(), Some(there))?;
        if apart.here == 0 || apart.there == 0 {
            return Ok(None);
        }
        let followed = Followed::read(&repo, name);
        let label =
            (followed.as_ref()).map_or("the remote branch", |(followed, _)| followed.label());
        let label = label.to_owned();
        // A merge names what it merges in its message.
        let with = (followed.filter(|(_, tip)| *tip == there))
            .map_or_else(|| there.to_string(), |(followed, _)| followed.name);
        let config = repo.config_snapshot();
        let own = config.string(&*format!("branch.{}.rebase", short(branch)));
        let join = own.or_else(|| config.string("pull.rebase")).map(|way| {
            // Other values than these name kinds of a rebase.
            match Boolean::try_from(way.as_bstr()) {
                Ok(way) if !way.is_true() => Operation::Merge,
                _ => Operation::Rebase,
            }
        });
        Ok(Some(Self {
            with,
            label,
            apart,
            join,
        }))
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

/// Resolves the fetched commit before removing the temporary ref. The branch moves to
/// it if it has no commits of its own.
fn pull_merge(root: &Path, source: &PullSource) -> Result<Next, String> {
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
    let fork = Fork::read(root, &source.branch, oid)
        .map_err(|error| format!("Cannot compare the fetched commits: {error}"))?;
    if let Some(fork) = fork {
        return Ok(Next::Join(Box::new(fork)));
    }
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
    Ok(Next::Run(merge))
}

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

    /// The dialog that asks for the branch, if it needs one.
    fn dialog(self) -> Option<&'static str> {
        match self {
            Self::Switch => Some(SWITCH),
            Self::New => Some(NEW),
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

pub(super) struct Branch {
    /// Its full name.
    pub(super) reference: String,
    /// What to call it in a merge: its short name, unless a tag has that name, too.
    name: String,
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
                    let tag = repo.try_find_reference(&format!("refs/tags/{name}"));
                    let is_tag = matches!(tag, Ok(Some(_)));
                    branches.push(Branch {
                        name: if is_tag { full_name } else { name }.to_owned(),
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
    /// The commit at which a new branch starts, with its subject, unless it is the one
    /// that is checked out.
    start: Option<(ObjectId, String)>,
    /// The branch that is checked out.
    current: String,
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
        let current = &self.current;
        let (placeholder, id, label) = match operation {
            Operation::New => ("Branch name".to_owned(), "create", "Create"),
            Operation::Merge => (format!("Branch to merge into {current}"), "merge", "Merge"),
            Operation::Rebase => (format!("Branch to put {current} onto"), "rebase", "Rebase"),
            _ => ("Filter branches".to_owned(), "switch", "Switch"),
        };
        InputModel {
            revision: self.revision,
            placeholder,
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

/// What a Git task is called, and whether it can stop at files that Git cannot merge.
#[derive(Clone)]
struct Action {
    label: String,
    merges: bool,
    /// The commit that was checked out before, if the task does nothing when the branch
    /// has everything already.
    before: Option<ObjectId>,
}

/// How a Git task ended, and how many files of the worktree it left with conflicts.
struct Ended {
    root: PathBuf,
    outcome: TaskOutcome,
    conflicts: usize,
    /// Whether it was about commits that the branch has already.
    is_unchanged: bool,
}

struct SyncView(Rc<Git>, Operation);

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
        cx.key_binding("ctrl-alt-b", CommandId::literal(SWITCH), None)?;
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
        for (view, title, location, operation) in [
            (
                SWITCH,
                "Switch Branch",
                ViewLocation::Dialog,
                Operation::Switch,
            ),
            (NEW, "New Branch", ViewLocation::Dialog, Operation::New),
            (
                MERGE,
                "Merge Branch",
                ViewLocation::Dialog,
                Operation::Merge,
            ),
            (
                REBASE,
                "Rebase Onto",
                ViewLocation::Dialog,
                Operation::Rebase,
            ),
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
            Operation::Cancel if self.sync.running() => Ok(()),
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
        match op {
            Operation::Output => cx.shell.show_view(ViewId::literal(OUTPUT)),
            Operation::Cancel => {
                self.sync.cancelled.set(true);
                if let Some(task) = self.actions.process.borrow().as_ref() {
                    task.cancel();
                }
            }
            Operation::New => {
                self.show_branch_form(op, self.sync_root()?, Vec::new(), None, cx.shell)
            }
            _ if op.dialog().is_some() => {
                let root = self.sync_root()?;
                let target = root.clone();
                self.work(
                    move || read_branches(&target),
                    move |git, result, cx| {
                        git.actions.busy.set(false);
                        match result {
                            Ok(branches) if git.sync_root().as_ref().ok() == Some(&root) => {
                                cx.shell.set_status("");
                                git.show_branch_form(op, root, branches, None, cx.shell);
                            }
                            Ok(_) => cx.shell.set_status("The active Git worktree changed"),
                            Err(error) => cx.shell.set_status(error),
                        }
                    },
                )?;
                cx.shell.set_status("Reading Git branches…");
            }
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
            join,
        } = fork;
        if apart.new.is_empty() {
            let message = format!("{label} has nothing new. You rebased or amended its commits");
            return self.finish_sync(message, Tone::Warning, cx);
        }
        let new = commits(apart.there);
        self.finish_sync(format!("Fetched {new} of {label}"), Tone::Info, cx);
        let started = match join {
            Some(join) => {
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

    /// Asks for the name of a branch in the worktree at `root` that begins at the commit
    /// `start`, which comes with its subject.
    pub(super) fn ask_for_branch(
        &self,
        root: PathBuf,
        start: (ObjectId, String),
        shell: &mut Shell,
    ) {
        self.show_branch_form(Operation::New, root, Vec::new(), Some(start), shell);
    }

    fn show_branch_form(
        &self,
        op: Operation,
        root: PathBuf,
        mut branches: Vec<Branch>,
        start: Option<(ObjectId, String)>,
        shell: &mut Shell,
    ) {
        let status = self.repositories.borrow();
        let status = status
            .worktrees
            .get(&root)
            .and_then(|status| status.as_ref().ok());
        let current = status.map_or_else(|| "HEAD".to_owned(), |status| status.branch.clone());
        if op != Operation::Switch {
            // Nothing would happen with the branch that is checked out.
            let reference = format!("refs/heads/{current}");
            branches.retain(|branch| branch.reference != reference);
        }
        let revision = self.sync.form.borrow().revision + 1;
        *self.sync.form.borrow_mut() = BranchForm {
            root,
            start,
            current,
            revision,
            branches,
            ..BranchForm::default()
        };
        let view = ViewId::literal(op.dialog().expect("an operation that asks for a branch"));
        shell.show_view(view.clone());
        shell.request_focus(FocusTarget::ViewInput(view));
    }

    /// Starts `op` in the worktree at `root`. `names` starts with the branch or the commit
    /// that it is about.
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
            Some(self.reserve_worktree(root, cx.shell)?)
        } else {
            None
        };
        let args = op.arguments(names, state);
        let mut spec = mutation::git(root).args(args.iter().copied());
        spec.merge_output = true;
        spec.env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
        // Nobody could type into one, so messages stay as they are.
        spec.env.insert("GIT_EDITOR".into(), ":".into());
        let action = match names.first() {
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
        let adds = matches!(op, Operation::Merge | Operation::Rebase | Operation::Pick);
        let action = Action {
            label: action,
            merges: op.merges(),
            before: adds.then(|| head(root)).flatten(),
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
                        let message = format!("{} cancelled", action.label);
                        git.finish_sync(message, Tone::Warning, cx);
                    } else {
                        match result {
                            Ok((spec, source)) => {
                                git.launch_sync(spec, Some(source), lease, action, cx)
                            }
                            Err(error) => {
                                drop(lease);
                                let message = format!("{} failed: {error}", action.label);
                                git.finish_sync(message, Tone::Error, cx);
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
        let label = &action.label;
        let task = format!("{label} · {}", root.display());
        output.push(TextLine::new(task, Tone::Info));
        drop(output);
        self.report_sync(format!("{label} running…"), Tone::Info, cx.shell);
        cx.shell.trace_mut().record("git.task-started", label);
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
        mut lease: Option<Arc<()>>,
        action: Action,
        cx: &mut CommandContext<'_>,
    ) {
        let inbox = self.inbox.clone();
        let title = action.label.clone();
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
                    // Only the next command holds the files, not this thread as well.
                    let lease = lease.take();
                    let next = fetch.as_deref().map_or(Ok(Next::Nothing), |source| {
                        source.finish_fetch(&root, outcome.succeeded())
                    });
                    let conflicts = if outcome.succeeded() || !action.merges {
                        0
                    } else {
                        mutation::versions(&root).map_or(0, |[left, _]| left.len())
                    };
                    let is_unchanged = outcome.succeeded()
                        && action.before.is_some()
                        && head(&root) == action.before;
                    // Shutdown can wait for ref cleanup without waiting for inbox delivery.
                    drop(finished.take());
                    let ended = Ended {
                        root: root.clone(),
                        outcome,
                        conflicts,
                        is_unchanged,
                    };
                    Box::new(move |cx| {
                        if let Some(git) = cx.services.get::<Git>() {
                            git.sync_stage_finished(next, lease, action, ended, cx);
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
        next: Result<Next, String>,
        lease: Option<Arc<()>>,
        action: Action,
        ended: Ended,
        cx: &mut CommandContext<'_>,
    ) {
        let mut outcome = ended.outcome;
        match next {
            Ok(Next::Nothing) => {}
            Ok(_) if self.sync.cancelled.get() => outcome = TaskOutcome::Cancelled,
            Ok(Next::Run(spec)) => {
                self.launch_sync(spec, None, lease, action, cx);
                return;
            }
            Ok(Next::Join(fork)) => {
                drop(lease);
                self.join(ended.root, *fork, cx);
                return;
            }
            Err(error) => {
                drop(lease);
                let message = format!("{} failed: {error}", action.label);
                self.finish_sync(message, Tone::Error, cx);
                return;
            }
        }
        if lease.is_some() {
            self.end_review_of_file(&ended.root, cx.shell);
        }
        drop(lease);
        let is_behind = |line: &TextLine| line.text.trim_end().ends_with(UNFETCHED);
        let (result, tone) = match outcome {
            TaskOutcome::Exited(0) if ended.is_unchanged => {
                let reason = "changed nothing: the branch has all of it already";
                (reason.into(), Tone::Info)
            }
            TaskOutcome::Exited(0) => ("completed".into(), Tone::Info),
            TaskOutcome::Exited(_) if self.sync.output.borrow().iter().any(is_behind) => {
                return self.pull_first(ended.root, cx);
            }
            TaskOutcome::Exited(_) if ended.conflicts > 0 => {
                // The user goes on there.
                cx.shell.show_view(ViewId::literal(VIEW));
                open_at_conflict(cx.shell, &ended.root);
                let files = counted(ended.conflicts, "file");
                (format!("stopped at conflicts in {files}"), Tone::Warning)
            }
            TaskOutcome::Cancelled => ("cancelled".into(), Tone::Warning),
            TaskOutcome::Exited(code) => (format!("failed (exit {code})"), Tone::Error),
            TaskOutcome::Signalled(signal) => (format!("failed (signal {signal})"), Tone::Error),
        };
        self.finish_sync(format!("{} {result}", action.label), tone, cx);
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
            cx.shell.show_view(ViewId::literal(OUTPUT));
        }
        self.actions.process.borrow_mut().take();
        self.sync.fetch_finished.borrow_mut().take();
        self.actions.busy.set(false);
        self.sync.running.set(false);
        cx.shell.trace_mut().record("git.task-finished", &message);
        self.report_sync(message, tone, cx.shell);
        self.count_write();
        self.refresh_after_write(cx);
    }

    fn report_sync(&self, message: String, tone: Tone, shell: &mut Shell) {
        let summary = TextLine::new(message.as_str(), tone);
        self.sync.summary.replace(Some(summary));
        match tone {
            Tone::Error => shell.set_failure(message, ViewId::literal(OUTPUT)),
            _ => shell.set_status(message),
        }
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
            let root = form.root.display();
            let task = match &form.start {
                None => format!("Create and switch to a branch in {root}"),
                Some((id, subject)) => {
                    let id = id.to_hex_with_len(SHORT_ID);
                    format!("Create and switch to a branch at {id} “{subject}” in {root}")
                }
            };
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
        if self.1.dialog().is_none() {
            return Ok(());
        }
        let is_new = self.1 == Operation::New;
        let mut form = self.0.sync.form.borrow_mut();
        let branch = match event {
            ViewEvent::InputEdited(filter) => {
                form.filter = filter;
                form.selected = None;
                form.error = None;
                return Ok(());
            }
            ViewEvent::TreeSelect(id) => {
                form.selected = Some(id);
                return Ok(());
            }
            ViewEvent::TreeActivate(id) => id,
            ViewEvent::InputSubmitted(text) | ViewEvent::InputAction { text, .. } if is_new => text,
            ViewEvent::InputSubmitted(text) | ViewEvent::InputAction { text, .. } => {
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
            _ => return Ok(()),
        };
        let name = if is_new {
            let is_valid = !branch.trim().is_empty()
                && !branch.starts_with('-')
                && !branch.starts_with("@{-")
                && branch.len() <= 1024
                && !branch.contains('\0');
            is_valid.then_some(&*branch)
        } else {
            let mut known = form.branches.iter();
            let chosen = known.find(|candidate| candidate.reference == branch);
            chosen.map(|chosen| match self.1 {
                Operation::Merge => &*chosen.name,
                _ => &*chosen.reference,
            })
        };
        let result = match name {
            Some(name) => {
                let start = form.start.as_ref().map(|(id, _)| id.to_string());
                let names: Vec<_> = iter::once(name).chain(start.as_deref()).collect();
                self.0.start_sync(self.1, &form.root, &names, cx)
            }
            None => Err(CommandError::failed(
                "Enter or select a valid Git branch name",
            )),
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
    use super::{
        super::tests::{await_git, changes_rows, platform, send},
        *,
    };
    use crate::git::repository::tests::{git, init};
    use retrowork_platform::Platform;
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
        let next = interrupted.finish_fetch(&root, false);
        assert!(matches!(next, Ok(Next::Nothing)));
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

        let Ok(Next::Run(merge)) = source.finish_fetch(&root, true) else {
            panic!("the branch can move to the fetched commit");
        };
        assert!(git_query(&root, ["rev-parse", "--verify", &source.reference]).is_err());
        run(&merge);
        assert_eq!(git_query(&root, ["rev-parse", "HEAD"]).unwrap(), upstream);
    }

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
        let tip = |root: &Path, name: &str| git_query(root, ["rev-parse", name]).unwrap();
        let pushed = || fs::read(hub.join("refs/heads/topic")).unwrap();
        clone(&root);
        // Opening a folder as a project gives it a configuration.
        fs::write(root.join(".git/info/exclude"), ".retrowork\n").unwrap();
        commit(&root, "base");
        git(&root, &["push", "-q", "-u", "origin", "HEAD:main"]);
        git(&root, &["switch", "-q", "-c", "topic"]);
        commit(&root, "one");

        let mut platform = platform();
        let open = CommandId::literal(crate::COMMAND_OPEN);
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

    #[test]
    fn branches_are_read_from_packed_refs_in_a_linked_worktree() {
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
    }
}
