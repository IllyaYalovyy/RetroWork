//! The tasks that the user gives to Git in a worktree, such as a merge or a pull.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use gix::{ObjectId, config::Boolean};
use retrowork_host::{
    AtEnd, Stop,
    files::TemporaryFolder,
    place::Place,
    task::{self, ProcessSpec, TaskOutcome},
    work::{Cancellation, Link, Lost, Work},
};
use serde::{Deserialize, Serialize};

use super::{
    comparison::short,
    mutation::{self, Printed, Writer},
    repository,
    upstream::{Apart, Followed},
};

/// Does a task of Git in the worktree at `root`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct DoTask {
    pub(super) root: PathBuf,
    pub(super) task: Task,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum Task {
    /// Runs Git once.
    Run {
        args: Vec<String>,
        /// Whether it can stop at files that Git cannot merge.
        merges: bool,
        /// Whether it only does something if the branch gets new commits.
        adds: bool,
    },
    /// Fetches the remote branch, and moves the one that is checked out there if it has
    /// no commits of its own.
    Pull,
}

/// How a task ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TaskEnd {
    pub(super) outcome: TaskOutcome,
    /// How many files it left with conflicts.
    pub(super) conflicts: usize,
    /// Whether the branch had all of it already.
    pub(super) is_unchanged: bool,
    /// What a pull leaves to be joined.
    pub(super) fork: Option<Fork>,
}

impl From<TaskOutcome> for TaskEnd {
    fn from(outcome: TaskOutcome) -> Self {
        Self {
            outcome,
            conflicts: 0,
            is_unchanged: false,
            fork: None,
        }
    }
}

/// The two sides of a pull that both have commits of their own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Fork {
    /// The remote side as Git knows it, and as the user does.
    pub(super) with: String,
    pub(super) label: String,
    pub(super) apart: Apart,
    /// Whether the settings of Git put the own commits on top of the others, or merge
    /// them, if they say so.
    pub(super) rebases: Option<bool>,
}

impl Work for DoTask {
    const NAME: &'static str = "do a task of Git";
    type Request = Stop;
    type Event = Printed;
    /// Fails when Git cannot start, or when a pull cannot go on.
    type Answer = Result<TaskEnd, String>;

    fn run(self, place: &Place, link: &Link<Stop, Printed>) -> Self::Answer {
        let writer = Writer { place, link };
        let root = &*self.root;
        let Task::Run { args, merges, adds } = self.task else {
            return pull(&writer, root);
        };
        let mut spec = mutation::git(root).args(args);
        spec.env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
        // Nobody could type into one, so messages stay as they are.
        spec.env.insert("GIT_EDITOR".into(), ":".into());
        let before = adds.then(|| head(root)).flatten();
        let outcome = writer.run(spec, AtEnd::Stop)?;
        let has_worked = outcome.succeeded();
        let conflicts = if has_worked || !merges {
            0
        } else {
            mutation::versions(place, root).map_or(0, |[left, _]| left.len())
        };
        Ok(TaskEnd {
            conflicts,
            is_unchanged: has_worked && before.is_some() && head(root) == before,
            ..outcome.into()
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// The commit that is checked out in the worktree at `root`.
fn head(root: &Path) -> Option<ObjectId> {
    Some(gix::open(root).ok()?.head_id().ok()?.detach())
}

fn query<const N: usize>(place: &Place, root: &Path, args: [&str; N]) -> Result<Vec<u8>, String> {
    mutation::checked(task::capture_bytes(
        place,
        &mutation::git(root).args(args),
        64 * 1024,
        Duration::from_secs(2),
        &Cancellation::default(),
    )?)
}

fn current_branch(place: &Place, root: &Path) -> Result<String, String> {
    let branch = query(place, root, ["symbolic-ref", "--quiet", "HEAD"])
        .map_err(|error| format!("Cannot read the current branch: {error}"))?;
    String::from_utf8(branch.strip_suffix(b"\n").unwrap_or(&branch).to_vec())
        .map_err(|_| "The current branch name is not UTF-8".into())
}

/// Whether the user or the end of the window wants nothing more to begin.
fn is_stopped(link: &Link<Stop, Printed>) -> bool {
    link.is_over() || link.requests().try_recv().is_ok()
}

fn pull(writer: &Writer<'_>, root: &Path) -> Result<TaskEnd, String> {
    let place = writer.place;
    let source = Source::find(place, root)?;
    let fetched = writer.run(source.fetch(root), AtEnd::Stop);
    let next = match &fetched {
        Ok(outcome) if outcome.succeeded() => source.next(place, root).map(Some),
        _ => Ok(None),
    };
    // A fetch that failed or was stopped can have left it, too.
    source.remove(place, root)?;
    match (fetched?, next?) {
        (_, Some(_)) if is_stopped(writer.link) => Ok(TaskOutcome::Cancelled.into()),
        (_, Some(Next::Move(merge))) => writer.run(merge, AtEnd::Stop).map(TaskEnd::from),
        (outcome, Some(Next::Join(fork))) => Ok(TaskEnd {
            fork: Some(fork),
            ..outcome.into()
        }),
        (outcome, None) => Ok(outcome.into()),
    }
}

/// What a pull does after its fetch.
enum Next {
    /// Moves the branch to the fetched commit.
    Move(ProcessSpec),
    /// Nothing, as both sides have commits of their own.
    Join(Fork),
}

/// Where a pull gets the remote branch from, and where it puts it. No other fetch
/// writes there.
struct Source {
    branch: String,
    remote: String,
    /// The remote branch, and a reference that is only for this pull.
    theirs: String,
    ours: String,
    /// Keeps the name from being given again.
    _name: TemporaryFolder,
}

impl Source {
    /// Finds what the branch that is checked out follows.
    fn find(place: &Place, root: &Path) -> Result<Self, String> {
        let branch = current_branch(place, root)?;
        let format = "--format=%(upstream:remotename)%00%(upstream:remoteref)";
        let target = query(place, root, ["for-each-ref", format, &branch])?;
        let target = String::from_utf8(target).map_err(|_| "The upstream name is not UTF-8")?;
        let (remote, theirs) = target
            .strip_suffix('\n')
            .and_then(|target| target.split_once('\0'))
            .filter(|(remote, theirs)| {
                !remote.is_empty()
                    && theirs.starts_with("refs/")
                    && !theirs.contains(['*', ':', '\n', '\0'])
            })
            .ok_or("The current branch has no configured upstream to fetch")?;
        let name = TemporaryFolder::new(place.files(), &std::env::temp_dir(), "pull-")
            .map_err(|error| format!("Cannot reserve a temporary Git ref name: {error}"))?;
        let own = name
            .path()
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        Ok(Self {
            ours: format!("refs/worktree/retrowork/{own}"),
            branch,
            remote: remote.to_owned(),
            theirs: theirs.to_owned(),
            _name: name,
        })
    }

    fn fetch(&self, root: &Path) -> ProcessSpec {
        let mut fetch = mutation::git(root).args([
            "fetch",
            "--no-all",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--",
            &self.remote,
            &format!("{}:{}", self.theirs, self.ours),
        ]);
        fetch.env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
        fetch
    }

    /// Finds out how to go on with the fetched commit.
    fn next(&self, place: &Place, root: &Path) -> Result<Next, String> {
        if current_branch(place, root)? != self.branch {
            return Err("The current branch changed during Pull".into());
        }
        let commit = format!("{}^{{commit}}", self.ours);
        let there = query(place, root, ["rev-parse", "--verify", &commit])?;
        let there = String::from_utf8(there).map_err(|_| "Git returned an invalid commit ID")?;
        let there = there.trim_end_matches('\n');
        let fork = Fork::read(place, root, &self.branch, there)
            .map_err(|error| format!("Cannot compare the fetched commits: {error}"))?;
        // Native pull does not forward the ignored-file overwrite guard to merge.
        let merge = || {
            mutation::git(root).args([
                "-c",
                "submodule.recurse=false",
                "merge",
                "--ff-only",
                "--no-overwrite-ignore",
                "--no-autostash",
                "--no-squash",
                there,
            ])
        };
        Ok(fork.map_or_else(|| Next::Move(merge()), Next::Join))
    }

    fn remove(&self, place: &Place, root: &Path) -> Result<(), String> {
        query(place, root, ["update-ref", "--no-deref", "-d", &self.ours])
            .map(drop)
            .map_err(|error| format!("Cannot remove temporary ref {}: {error}", self.ours))
    }
}

impl Fork {
    /// Compares the branch of a pull with `there`, the last commit that it fetched.
    /// Returns `None` if one side has all commits.
    fn read(place: &Place, root: &Path, branch: &str, there: &str) -> gix::Result<Option<Self>> {
        let repo = repository::discover(place.files(), root)?;
        let Some(repo) = repo.filter(|repo| repo.workdir() == Some(root)) else {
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
        let way = own.or_else(|| config.string("pull.rebase"));
        // Other values than yes and no name kinds of a rebase.
        let rebases = way.map(|way| Boolean::try_from(way).map_or(true, |way| way.is_true()));
        Ok(Some(Self {
            with,
            label,
            apart,
            rebases,
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::git::repository::tests::{git, init, place};

    #[test]
    fn a_pull_keeps_its_own_tip_when_another_fetch_replaces_fetch_head() {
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
        let place = place();
        let commit = |root: &Path, name: &str| query(&place, root, ["rev-parse", "--verify", name]);
        git(&remote, &["commit", "--allow-empty", "-m", "Upstream"]);
        let upstream = commit(&remote, "HEAD").unwrap();
        git(&remote, &["switch", "-c", "other", "HEAD^"]);
        git(&remote, &["commit", "--allow-empty", "-m", "Other tip"]);

        let run = |spec: ProcessSpec| {
            let (limit, stop) = (Duration::from_secs(5), Cancellation::default());
            let output = task::capture_bytes(&place, &spec, 64 * 1024, limit, &stop);
            mutation::checked(output.unwrap()).unwrap();
        };
        let source = Source::find(&place, &root).unwrap();
        run(source.fetch(&root));
        assert_eq!(commit(&root, &source.ours).unwrap(), upstream);
        git(&root, &["fetch", "origin", "refs/heads/other"]);
        assert_ne!(commit(&root, "FETCH_HEAD").unwrap(), upstream);

        let Ok(Next::Move(merge)) = source.next(&place, &root) else {
            panic!("the branch can move to the fetched commit");
        };
        source.remove(&place, &root).unwrap();
        assert!(commit(&root, &source.ours).is_err());
        run(merge);
        assert_eq!(commit(&root, "HEAD").unwrap(), upstream);

        let next = Source::find(&place, &root).unwrap();
        assert_ne!(next.ours, source.ours);
    }
}
