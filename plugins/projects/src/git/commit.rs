//! Makes commits, and takes the last one back.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use gix::bstr::ByteSlice as _;
use retrowork_host::{
    AtEnd,
    place::Place,
    task::{self, TaskOutcome},
    work::{Cancellation, Link, Lost, Question, Told, Work},
};
use serde::{Deserialize, Serialize};

use super::mutation::{News, Say, Writer, checked, git, input_file};

/// Commits what is staged.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct MakeCommit {
    pub(super) root: PathBuf,
    /// Git has one of its own when this is empty, such as that of a merge.
    pub(super) message: String,
    /// Whether the commit takes the place of the last one.
    pub(super) amend: bool,
}

impl Work for MakeCommit {
    const NAME: &'static str = "make a commit";
    type Request = Say;
    type Event = News;
    type Answer = Result<TaskOutcome, String>;

    fn run(self, place: &Place, link: &Link<Say, News>) -> Self::Answer {
        // Git and its hooks read the file until they end.
        let input = input_file(place.files(), self.message.as_bytes())?;
        let file = input.path().to_string_lossy();
        let text = if self.message.trim().is_empty() {
            // The remarks about conflicts in it do not belong to it.
            ["--no-edit", "--cleanup=strip"]
        } else {
            ["--file", &file]
        };
        let mut spec = git(&self.root).args(["commit"]).args(text);
        if self.amend {
            spec.args.push("--amend".into());
        }
        // Once begun it is made, also when the window closes meanwhile.
        let writer = Writer::new(place, link).with_questions();
        writer.run(spec, AtEnd::Wait)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }

    fn unheard(told: Told<&News, &Self::Answer>) -> Option<String> {
        let reason = match told {
            Told::Ended(Err(reason)) => reason.clone(),
            Told::Ended(Ok(outcome)) if !outcome.succeeded() => {
                format!("Git ended with {outcome:?}")
            }
            _ => return None,
        };
        // Without a connection it is not known whether the commit was made.
        Some(format!("There is a problem with the last commit: {reason}"))
    }
}

/// The commit that is checked out, to be taken back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LastCommit {
    id: String,
    /// The one before it, unless it is the first.
    before: Option<String>,
    pub(super) message: String,
}

impl LastCommit {
    /// Fails for a merge, which has two before it.
    fn read(root: &Path) -> Result<Self, String> {
        let read = || -> gix::Result<_> {
            let repo = gix::open(root)?;
            let commit = repo.head_commit()?;
            let before: Vec<_> = commit.parent_ids().map(|id| id.to_string()).collect();
            let message = commit.message_raw()?.to_str_lossy().trim().to_owned();
            Ok((commit.id.to_string(), before, message))
        };
        let (id, before, message) =
            read().map_err(|error| format!("Cannot read the last commit: {error}"))?;
        if before.len() > 1 {
            return Err("The last commit is a merge. Revert it in the history instead".into());
        }
        Ok(Self {
            id,
            before: before.into_iter().next(),
            message,
        })
    }

    pub(super) fn subject(&self) -> &str {
        self.message.lines().next().unwrap_or("No message")
    }
}

/// Reads the last commit in the worktree at this root, which is to be taken back.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ReadLastCommit(pub(super) PathBuf);

impl Question for ReadLastCommit {
    const NAME: &'static str = "read the last commit";
    type Answer = Result<LastCommit, String>;

    fn answer(self, _: &Place) -> Self::Answer {
        LastCommit::read(&self.0)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Moves the branch in the worktree at `root` to the commit before `last`. Fails if
/// `last` is not its last one any more.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct UndoCommit {
    pub(super) root: PathBuf,
    pub(super) last: LastCommit,
}

impl Question for UndoCommit {
    const NAME: &'static str = "undo the last commit";
    type Answer = Result<(), String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let Self { root, last } = &self;
        let log = format!("undo: {}", last.subject());
        let spec = match &last.before {
            None => git(root).args(["update-ref", "-d", "HEAD", &last.id]),
            Some(before) => git(root).args(["update-ref", "-m", &log, "HEAD", before, &last.id]),
        };
        let (limit, stop) = (Duration::from_secs(10), Cancellation::default());
        checked(task::capture_bytes(place, &spec, 64 * 1024, limit, &stop)?).map(drop)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}
