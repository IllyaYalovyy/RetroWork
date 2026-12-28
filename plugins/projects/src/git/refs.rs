//! Finds what a repository has names for: its branches, its tags and its latest commits.

use std::{
    cmp::Reverse,
    collections::HashMap,
    path::{Path, PathBuf},
};

use gix::{
    bstr::ByteSlice as _, revision::walk::Sorting, traverse::commit::simple::CommitTimeOrder,
};
use retrowork_host::{
    place::Place,
    work::{Lost, Question},
};
use serde::{Deserialize, Serialize};

use super::comparison::{Since, Title};

const MAX_BRANCHES: usize = 100_000;
/// The commits that are listed, latest first.
const MAX_COMMITS: usize = 1_000;
const MAX_TAGS: usize = 10_000;

/// A branch here, or what is known here about one of a remote repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Branch {
    /// Its full name.
    pub(super) reference: String,
    pub(super) name: String,
    /// The name that a branch here has if it follows this remote one.
    pub(super) here: Option<String>,
    pub(super) is_checked_out: bool,
    /// Whether a tag has the same name.
    pub(super) is_tag: bool,
    /// The subject of its last commit, and when that was made.
    pub(super) last: Option<(String, i64)>,
}

impl Branch {
    pub(super) fn is_remote(&self) -> bool {
        self.reference.starts_with("refs/remotes/")
    }
}

/// Lists the branches of the repository that has a worktree at this root: first those
/// that were checked out before, the last one of them first, then the others here and the
/// remote ones, each with the latest work first. The one that is checked out comes last.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ListBranches(pub(super) PathBuf);

impl Question for ListBranches {
    const NAME: &'static str = "list branches";
    type Answer = Result<Vec<Branch>, String>;

    fn answer(self, _: &Place) -> Self::Answer {
        branches(&self.0)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

fn branches(root: &Path) -> Result<Vec<Branch>, String> {
    let read = || -> gix::Result<Vec<Branch>> {
        let repo = gix::open(root)?;
        let head = repo.head_name()?;
        let left = (repo.head()?.prior_checked_out_branches()?).unwrap_or_default();
        let left: HashMap<_, _> = (left.into_iter().enumerate())
            .map(|(number, (name, _))| (name, number))
            .collect();
        let remotes = repo.remote_names();
        let refs = repo.references()?;
        let mut branches = Vec::new();
        let all = refs.local_branches()?.chain(refs.remote_branches()?);
        for reference in all.take(MAX_BRANCHES + 1) {
            let Ok(reference) = reference else { continue };
            // Every remote names its main branch twice.
            if matches!(reference.target(), gix::refs::TargetRef::Symbolic(_)) {
                continue;
            }
            let full_name = reference.name();
            let (Ok(whole), Ok(name)) = (
                std::str::from_utf8(full_name.as_bstr()),
                std::str::from_utf8(full_name.shorten()),
            ) else {
                continue;
            };
            let tag = repo.try_find_reference(&format!("refs/tags/{name}"));
            let commit =
                (reference.try_id()).and_then(|id| id.object().ok()?.try_into_commit().ok());
            let last = commit.and_then(|commit| {
                let subject = commit.message().ok()?.summary().to_string();
                Some((subject, commit.time().ok()?.seconds))
            });
            let mut branch = Branch {
                reference: whole.to_owned(),
                name: name.to_owned(),
                here: None,
                is_checked_out: head.as_ref().is_some_and(|head| head.as_ref() == full_name),
                is_tag: matches!(tag, Ok(Some(_))),
                last,
            };
            if branch.is_remote() {
                branch.here = (remotes.iter()).find_map(|remote| {
                    let here = name.strip_prefix(remote.to_str().ok()?)?;
                    here.strip_prefix('/').map(str::to_owned)
                });
            }
            branches.push(branch);
        }
        branches.sort_by_cached_key(|branch| {
            let left = left.get(branch.name.as_bytes().as_bstr());
            let time = branch.last.as_ref().map(|(_, time)| *time);
            (
                branch.is_checked_out,
                Reverse(left.filter(|_| !branch.is_remote()).copied()),
                branch.is_remote(),
                Reverse(time),
            )
        });
        Ok(branches)
    };
    let branches = read().map_err(|error| format!("Cannot read Git branches: {error}"))?;
    if branches.len() > MAX_BRANCHES {
        return Err("Too many Git branches to list".into());
    }
    Ok(branches)
}

/// Finds out whether the repository with a worktree at `root` has a branch here with this
/// name. The answer is no if it cannot be read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FindBranch {
    pub(super) root: PathBuf,
    pub(super) name: String,
}

impl Question for FindBranch {
    const NAME: &'static str = "find a branch";
    type Answer = bool;

    fn answer(self, _: &Place) -> Self::Answer {
        let find = || -> gix::Result<bool> {
            let repo = gix::open(&self.root)?;
            let found = repo.try_find_reference(&format!("refs/heads/{}", self.name))?;
            Ok(found.is_some())
        };
        find().unwrap_or_default()
    }

    fn lost(_: Lost) -> Self::Answer {
        false
    }
}

/// Something to compare the files with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Revision {
    pub(super) since: Since,
    /// The name of a branch or a tag, or the subject of a commit.
    pub(super) name: String,
    pub(super) detail: String,
}

/// Lists the latest commits, the branches and the tags of the repository that has a
/// worktree at this root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ListRevisions(pub(super) PathBuf);

impl Question for ListRevisions {
    const NAME: &'static str = "list commits, branches and tags";
    type Answer = Result<Vec<Revision>, String>;

    fn answer(self, _: &Place) -> Self::Answer {
        let named = commits_and_tags(&self.0);
        let (mut revisions, tags) = named.map_err(|error| error.to_string())?;
        revisions.extend(branches(&self.0)?.into_iter().map(|branch| {
            let place = if branch.is_remote() {
                "Remote"
            } else {
                "Local"
            };
            Revision {
                since: Since::Branch(branch.reference),
                name: branch.name,
                detail: format!("{place} branch"),
            }
        }));
        revisions.extend(tags);
        Ok(revisions)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

fn commits_and_tags(root: &Path) -> gix::Result<(Vec<Revision>, Vec<Revision>)> {
    let repo = gix::open(root)?;
    let latest = Sorting::ByCommitTime(CommitTimeOrder::NewestFirst);
    let history = repo.head_commit()?.ancestors().sorting(latest).all()?;
    let mut commits = Vec::new();
    for commit in history.take(MAX_COMMITS) {
        let commit = commit?.object()?;
        let title = Title::of(&commit)?;
        commits.push(Revision {
            since: Since::Commit(commit.id),
            detail: format!("{} · {}", title.id, title.day),
            name: title.subject,
        });
    }
    let mut tags = Vec::new();
    for tag in repo.references()?.tags()?.take(MAX_TAGS) {
        let Ok(mut tag) = tag else { continue };
        // A tag can name something else than a commit.
        if let Ok(commit) = tag.peel_to_commit() {
            let title = Title::of(&commit)?;
            tags.push(Revision {
                since: Since::Commit(commit.id),
                name: tag.name().shorten().to_string(),
                detail: format!("Tag · {} · {}", title.id, title.day),
            });
        }
    }
    Ok((commits, tags))
}

/// Finds the commit that the user names in any way that Git knows, in the repository that
/// has a worktree at `root`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FindRevision {
    pub(super) root: PathBuf,
    pub(super) name: String,
}

impl Question for FindRevision {
    const NAME: &'static str = "find a commit";
    type Answer = Result<Since, String>;

    fn answer(self, _: &Place) -> Self::Answer {
        let find = || -> gix::Result<Since> {
            let repo = gix::open(&self.root)?;
            let found = repo.rev_parse_single(&*self.name)?.object()?;
            Ok(Since::Commit(found.peel_to_commit()?.id))
        };
        find().map_err(|_| format!("There is no commit {}", self.name))
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::repository::tests::{carry_out, git, init};

    #[test]
    fn branches_are_read_from_packed_refs_in_a_linked_worktree() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        init(&root);
        git(&root, &["commit", "--allow-empty", "-m", "Base"]);
        let (main, head) = ("refs/remotes/origin/main", "refs/remotes/origin/HEAD");
        git(&root, &["update-ref", main, "HEAD"]);
        git(&root, &["symbolic-ref", head, main]);
        git(&root, &["pack-refs", "--all"]);
        let linked = root.join("linked");
        let folder = linked.to_str().unwrap();
        git(&root, &["worktree", "add", folder, "-b", "linked"]);

        let branches = carry_out(ListBranches(linked)).unwrap();
        let names: Vec<_> = branches.iter().map(|branch| &*branch.reference).collect();
        assert_eq!(names, ["refs/heads/main", main, "refs/heads/linked"]);
    }

    #[test]
    fn commits_are_found_by_their_names() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        init(&root);
        git(&root, &["commit", "--allow-empty", "-m", "First"]);
        git(&root, &["tag", "v1"]);
        git(&root, &["commit", "--allow-empty", "-m", "Second"]);

        let revisions = carry_out(ListRevisions(root.clone())).unwrap();
        let names: Vec<_> = revisions.iter().map(|it| &*it.name).collect();
        assert_eq!(names, ["Second", "First", "main", "v1"]);
        let find = |name: &str| {
            carry_out(FindRevision {
                root: root.clone(),
                name: name.into(),
            })
        };
        assert_eq!(find("HEAD~1"), Ok(revisions[1].since.clone()));
        assert_eq!(find("v1"), find("HEAD~1"));
        let refusal = "There is no commit v2".to_owned();
        assert_eq!(find("v2"), Err(refusal));

        let has_branch = |name: &str| {
            carry_out(FindBranch {
                root: root.clone(),
                name: name.into(),
            })
        };
        assert!(has_branch("main"));
        assert!(!has_branch("v1"), "a tag is no branch");
    }
}
