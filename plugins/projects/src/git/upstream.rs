//! How the branch that is checked out differs from the remote one that it
//! follows. That one is as the last fetch left it: nothing here asks the network.

use std::collections::{BTreeMap, BTreeSet};

use gix::{ObjectId, refs::FullNameRef, remote::Direction};
use serde::{Deserialize, Serialize};

use super::comparison::{Title, followed, main_branch, short, tip};

/// The most commits that are looked at on one side.
const MAX_COMMITS: usize = 1_000;

/// A remote branch that a local one follows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Followed {
    /// Its full name here, such as `refs/remotes/origin/main`.
    pub(super) name: String,
    /// Its full name in the remote repository, such as `refs/heads/main`.
    pub(super) there: String,
}

impl Followed {
    /// The one of the branch with the full name `branch`, with its last commit.
    pub(super) fn read(repo: &gix::Repository, branch: &FullNameRef) -> Option<(Self, ObjectId)> {
        let there = repo.branch_remote_ref_name(branch, Direction::Fetch)?;
        let there = there.ok()?.as_bstr().to_string();
        let name = followed(repo, &branch.as_bstr().to_string())?;
        let tip = tip(repo, &name)?;
        Some((Self { name, there }, tip))
    }

    /// What the user calls it, such as `origin/main`.
    pub(super) fn label(&self) -> &str {
        short(&self.name)
    }
}

/// What Push and Pull of the branch that is checked out are about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Upstream {
    /// `None` for a branch that is only here. Push makes a remote one then.
    pub(super) follows: Option<Followed>,
    /// The last commit here, and the one that it is compared with: that of the remote
    /// branch, or else of the main one there.
    pub(super) ends: (ObjectId, Option<ObjectId>),
    pub(super) apart: Apart,
}

impl Upstream {
    /// Compares the branch that is checked out in `repo`, or says why there is
    /// nothing to compare. While no branch has moved, that is what is `known` already.
    pub(super) fn read(
        repo: &gix::Repository,
        known: Option<&Self>,
    ) -> gix::Result<Result<Self, &'static str>> {
        let head = repo.head()?;
        let Some(branch) = head.referent_name() else {
            return Ok(Err("No branch is checked out"));
        };
        let Some(here) = head.id() else {
            return Ok(Err("The branch has no commit yet"));
        };
        let (follows, there) = Followed::read(repo, branch).unzip();
        if follows.is_none() && repo.remote_default_name(Direction::Push).is_none() {
            return Ok(Err("The repository has no remote"));
        }
        let there = there.or_else(|| {
            let main = main_branch(repo)?;
            let is_there = main.starts_with("refs/remotes/");
            tip(
                repo,
                &if is_there {
                    main
                } else {
                    followed(repo, &main)?
                },
            )
        });
        let ends = (here.detach(), there);
        if let Some(known) = known.filter(|known| known.ends == ends && known.follows == follows) {
            return Ok(Ok(known.clone()));
        }
        let mut apart = Apart::read(repo, ends.0, ends.1)?;
        if follows.is_none() {
            // The main branch has nothing to do with a pull of this one.
            (apart.there, apart.new) = (0, Vec::new());
        }
        Ok(Ok(Self {
            follows,
            ends,
            apart,
        }))
    }

    /// What the user calls the remote branch.
    pub(super) fn label(&self) -> &str {
        (self.follows.as_ref()).map_or("a new remote branch", Followed::label)
    }
}

/// What only one of two ends of a history has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Apart {
    /// How many commits only this end has.
    pub(super) here: usize,
    /// How many only the other end has.
    pub(super) there: usize,
    /// Those of them that this end does not have in another form either.
    pub(super) new: Vec<Title>,
}

impl Apart {
    /// Compares the commits that lead to `here` with those that lead to `there`.
    ///
    /// A commit that was rebased or amended has another id, but still the same author
    /// and time of writing. And if any commit here has exactly the files of the
    /// other end, nothing of it is missing, however the commits are cut.
    pub(super) fn read(
        repo: &gix::Repository,
        here: ObjectId,
        there: Option<ObjectId>,
    ) -> gix::Result<Self> {
        let mine = only(repo, here, there)?;
        let mut apart = Self {
            here: mine.len(),
            there: 0,
            new: Vec::new(),
        };
        let Some(there) = there else {
            return Ok(apart);
        };
        let theirs = only(repo, there, Some(here))?;
        apart.there = theirs.len();
        let mut written = BTreeMap::<_, usize>::new();
        let mut files = BTreeSet::new();
        for commit in &mine {
            *written.entry(origin(commit)?).or_default() += 1;
            files.insert(commit.tree_id()?.detach());
        }
        if !files.contains(&repo.find_commit(there)?.tree_id()?.detach()) {
            for commit in &theirs {
                match written.get_mut(&origin(commit)?) {
                    Some(left) if *left > 0 => *left -= 1,
                    _ => apart.new.push(Title::of(commit)?),
                }
            }
        }
        Ok(apart)
    }
}

/// The commits that lead to `end` and not to `other`, the last one first.
fn only(
    repo: &gix::Repository,
    end: ObjectId,
    other: Option<ObjectId>,
) -> gix::Result<Vec<gix::Commit<'_>>> {
    if Some(end) == other {
        return Ok(Vec::new());
    }
    let commits = repo.rev_walk([end]).with_hidden(other).all()?;
    (commits.take(MAX_COMMITS))
        .map(|commit| commit?.object())
        .collect()
}

/// Who wrote a commit, and when. A rebase keeps both.
fn origin(commit: &gix::Commit<'_>) -> gix::Result<(String, String)> {
    let author = commit.author()?;
    Ok((author.email.to_string(), author.time.to_string()))
}

/// Says how many commits there are.
pub(super) fn commits(count: usize) -> String {
    match number(count) {
        one if one == "1" => "1 commit".to_owned(),
        number => format!("{number} commits"),
    }
}

/// The number of commits, as far as they were counted.
pub(super) fn number(count: usize) -> String {
    let more = if count < MAX_COMMITS { "" } else { "+" };
    format!("{count}{more}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::repository::tests::{git, init};
    use std::{fs, path::Path};

    /// Commits a file of its own, written in this second of a minute.
    fn commit(root: &Path, subject: &str, second: u8) {
        fs::write(root.join(subject), subject).unwrap();
        git(root, &["add", "."]);
        let date = format!("--date=2026-01-01T00:00:{second:02}Z");
        git(root, &["commit", "-m", subject, &date]);
    }

    /// The remote branch, how many commits only this and only that one has, and what
    /// of the latter is new.
    fn read(root: &Path) -> Result<(String, usize, usize, String), &'static str> {
        let repo = gix::open(root).unwrap();
        let upstream = Upstream::read(&repo, None).unwrap()?;
        let known = Upstream::read(&repo, Some(&upstream)).unwrap();
        assert_eq!(known.as_ref(), Ok(&upstream));
        let Apart { here, there, new } = &upstream.apart;
        let new: Vec<_> = new.iter().map(|title| &*title.subject).collect();
        Ok((upstream.label().to_owned(), *here, *there, new.join(", ")))
    }

    #[test]
    fn what_was_only_rewritten_here_is_nothing_to_pull() {
        let directory = tempfile::tempdir().unwrap();
        let (hub, root) = (directory.path().join("hub"), directory.path().join("root"));
        for folder in [&hub, &root] {
            fs::create_dir(folder).unwrap();
        }
        git(&hub, &["init", "-q", "--bare"]);
        init(&root);
        assert_eq!(read(&root), Err("The branch has no commit yet"));
        commit(&root, "base", 0);
        assert_eq!(read(&root), Err("The repository has no remote"));
        git(&root, &["remote", "add", "hub", hub.to_str().unwrap()]);
        let expect = |label: &str, here, there, new: &str| {
            assert_eq!(read(&root), Ok((label.into(), here, there, new.into())));
        };
        expect("a new remote branch", 1, 0, "");
        git(&root, &["push", "-u", "hub", "main"]);
        expect("hub/main", 0, 0, "");

        // A new branch has to push only what the main one there has not.
        git(&root, &["switch", "-c", "topic"]);
        commit(&root, "one", 1);
        commit(&root, "two", 2);
        expect("a new remote branch", 2, 0, "");
        git(&root, &["push", "-u", "hub", "topic"]);
        // Another message, and then both commits in one with another after it.
        git(&root, &["commit", "--amend", "-m", "Two"]);
        expect("hub/topic", 1, 1, "");
        git(&root, &["reset", "--soft", "HEAD~2"]);
        git(&root, &["commit", "-m", "Both"]);
        commit(&root, "three", 3);
        expect("hub/topic", 2, 2, "");
        // Without the second one, that is something to pull.
        git(&root, &["reset", "--hard", "hub/topic~1"]);
        commit(&root, "other", 4);
        expect("hub/topic", 1, 1, "two");
        git(&root, &["switch", "--detach"]);
        assert_eq!(read(&root), Err("No branch is checked out"));
    }
}
