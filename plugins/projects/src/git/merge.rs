//! What Git left to the user in the middle of a merge, a rebase or the like: the
//! files that it could not merge, and what the two sides of them are.

use std::{collections::BTreeMap, io::Read as _, ops::Range, path::Path};

use gix::{ObjectId, state};
use retrowork_host::{RawPath, files::Files, place::Place};
use retrowork_platform::changes::{Staged, conflicts};
use serde::{Deserialize, Serialize};

use super::{
    comparison::{Title, name_of, short},
    mutation,
    repository::{Kind, Status},
    review::{MAX_FILES, working_text},
};

/// The most that is read of a file in which Git keeps notes about its work.
const MAX_NOTE: u64 = 64 * 1024;

/// An operation of Git that waits for the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum InProgress {
    Merge,
    Rebase,
    CherryPick,
    Revert,
}

impl InProgress {
    fn of(repo: &gix::Repository) -> Option<Self> {
        match repo.state()? {
            state::InProgress::Merge => Some(Self::Merge),
            state::InProgress::Rebase | state::InProgress::RebaseInteractive => Some(Self::Rebase),
            state::InProgress::CherryPick | state::InProgress::CherryPickSequence => {
                Some(Self::CherryPick)
            }
            state::InProgress::Revert | state::InProgress::RevertSequence => Some(Self::Revert),
            state::InProgress::ApplyMailbox
            | state::InProgress::ApplyMailboxRebase
            | state::InProgress::Bisect => None,
        }
    }

    /// Its name, which is also the command of Git that goes on with it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Rebase => "rebase",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
        }
    }

    /// Whether Git has a message for the commit that ends it.
    pub(crate) fn has_message(self) -> bool {
        self != Self::Rebase
    }
}

/// The content of a file as Git stores it, and whether it is a regular file.
pub(crate) type Version = (ObjectId, bool);

/// What both sides of a merge started from, what the side has that is checked out,
/// and what the other one has. Each is `None` if there was no such file.
pub(crate) type Versions = [Option<Version>; 3];

/// A file that Git could not merge.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Unmerged {
    pub(crate) versions: Versions,
    /// Whether the user told Git what the file should be. Not all of it is told
    /// if the file on disk changed since.
    pub(crate) resolved: Staged,
    /// Whether one side is to be taken as a whole, because the other one has no
    /// such file or because the file cannot be read as text.
    pub(crate) is_whole: bool,
    /// The lines of each conflict that is left in the file on disk.
    pub(crate) conflicts: Vec<Range<usize>>,
}

impl Unmerged {
    /// Which of the two sides have the file.
    pub(crate) fn has_file(&self) -> [bool; 2] {
        [1, 2].map(|side| self.versions[side].is_some())
    }
}

/// What Git left to the user in a worktree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Merge {
    /// The operation that waits for them. There is none after a stash that did not
    /// fit, for example.
    pub(crate) operation: Option<InProgress>,
    /// What goes on, such as `Merging topic into main`.
    pub(crate) title: String,
    /// What the user knows the two sides by. The first one is checked out.
    pub(crate) sides: [String; 2],
    /// The branch that a rebase works on. It is not checked out until that ends.
    pub(crate) branch: Option<String>,
    /// The first line of the message that Git has for the commit.
    pub(crate) message: Option<String>,
    /// The files that Git could not merge, also those that are resolved by now.
    pub(crate) files: BTreeMap<RawPath, Unmerged>,
}

impl Merge {
    /// The files that are not resolved yet.
    pub(crate) fn unresolved(&self) -> impl Iterator<Item = (&RawPath, &Unmerged)> {
        (self.files.iter()).filter(|(_, file)| file.resolved != Staged::Yes)
    }

    /// Says in a word or two what goes on.
    pub(crate) fn label(&self) -> &'static str {
        match self.operation {
            Some(InProgress::Merge) => "Merging",
            Some(InProgress::Rebase) => "Rebasing",
            Some(InProgress::CherryPick) => "Picking a commit",
            Some(InProgress::Revert) => "Reverting",
            None => "Conflicts",
        }
    }

    /// Whether only going on makes the commit that waits for the files. A commit by
    /// hand would lose who wrote it, and amending would change the one before.
    pub(crate) fn makes_commit(&self) -> bool {
        self.operation == Some(InProgress::Rebase) && !self.files.is_empty()
    }
}

/// What the user knows the branch by that is checked out in a worktree.
pub(crate) fn branch_name<'a>(status: &'a Status, merge: Option<&'a Merge>) -> &'a str {
    let rebased = merge.and_then(|merge| merge.branch.as_deref());
    rebased.unwrap_or(&status.branch)
}

/// Reads what waits for the user in the worktree of `repo`, which has the `status`
/// that was read before.
pub(crate) fn read(
    place: &Place,
    repo: &gix::Repository,
    status: Option<&Status>,
) -> Result<Option<Merge>, String> {
    let operation = InProgress::of(repo);
    let unstaged = |path: &Path| status?.files.get(path)?.unstaged;
    let has_conflicts = (status.iter().flat_map(|status| status.files.values()))
        .any(|file| file.unstaged == Some(Kind::Conflicted));
    let Some(root) = repo
        .workdir()
        .filter(|_| operation.is_some() || has_conflicts)
    else {
        return Ok(None);
    };
    let mut files = BTreeMap::new();
    let [left, decided] = mutation::versions(place, root)?;
    for (path, versions) in decided {
        let resolved = match unstaged(&path) {
            None => Staged::Yes,
            Some(_) => Staged::Partly,
        };
        let file = Unmerged {
            versions,
            resolved,
            ..Unmerged::default()
        };
        files.insert(path, file);
    }
    for (index, (path, versions)) in left.into_iter().enumerate() {
        let mut file = Unmerged {
            versions,
            is_whole: true,
            ..Unmerged::default()
        };
        // Those that nobody looks into are not decided together with others.
        if index < MAX_FILES
            && let Ok(text) = working_text(place.files(), &root.join(&path))
        {
            file.is_whole = file.has_file() != [true; 2];
            let found = conflicts(&text.unwrap_or_default()).into_iter();
            file.conflicts = found.map(|conflict| conflict.lines).collect();
        }
        files.insert(path, file);
    }
    let notes = Notes {
        files: place.files(),
        repo,
    };
    let message = || {
        let text = notes.text("MERGE_MSG")?;
        text.lines().next().map(str::to_owned)
    };
    let message = (operation.filter(|operation| operation.has_message())).and_then(|_| message());
    let (title, sides) = notes.describe(operation, message.as_deref());
    let is_rebase = operation == Some(InProgress::Rebase);
    Ok(Some(Merge {
        operation,
        title,
        sides,
        branch: is_rebase.then(|| notes.rebased_branch()).flatten(),
        message,
        files,
    }))
}

/// What Git has noted in its folder for a worktree.
struct Notes<'a> {
    files: &'a Files,
    repo: &'a gix::Repository,
}

impl Notes<'_> {
    /// Says what goes on, and what the user knows the two sides by.
    fn describe(
        &self,
        operation: Option<InProgress>,
        message: Option<&str>,
    ) -> (String, [String; 2]) {
        let branch = self.repo.head_name().ok().flatten();
        let ours = branch.map_or_else(
            || "HEAD".to_owned(),
            |name| short(&name.as_bstr().to_string()).to_owned(),
        );
        match operation {
            Some(InProgress::Merge) => {
                let id = self.commit("MERGE_HEAD");
                let id = || id.map(|id| id.to_hex_with_len(7).to_string());
                let theirs = (message.and_then(merged_name).map(str::to_owned))
                    .or_else(id)
                    .unwrap_or_else(|| "the other side".into());
                (format!("Merging {theirs} into {ours}"), [ours, theirs])
            }
            Some(InProgress::Rebase) => self.describe_rebase(),
            Some(InProgress::CherryPick) => {
                let (id, subject) = self.title("CHERRY_PICK_HEAD");
                (format!("Picking {id} into {ours}: {subject}"), [ours, id])
            }
            Some(InProgress::Revert) => {
                let (id, subject) = self.title("REVERT_HEAD");
                let title = format!("Reverting {id} on {ours}: {subject}");
                (title, [ours, "the revert".into()])
            }
            None => {
                let stash = self.repo.try_find_reference("refs/stash");
                let theirs = match stash {
                    Ok(Some(_)) => "the stash",
                    _ => "the other side",
                };
                (format!("Conflicts with {theirs}"), [ours, theirs.into()])
            }
        }
    }

    /// The same for a rebase, which has the commit checked out that the others are put
    /// onto, and merges each of these into it.
    fn describe_rebase(&self) -> (String, [String; 2]) {
        let merges = self.repo.path().join("rebase-merge");
        let [folder, step, count] = if self.files.is_dir(&merges) {
            ["rebase-merge", "msgnum", "end"]
        } else {
            ["rebase-apply", "next", "last"]
        };
        let told = |name: &str| self.text(&format!("{folder}/{name}")).unwrap_or_default();
        let branch = (self.rebased_branch()).unwrap_or_else(|| "your commits".to_owned());
        let onto = self.commit(&format!("{folder}/onto"));
        let onto = onto.map_or_else(
            || "HEAD".to_owned(),
            |id| name_of(self.repo, id, &told("head-name")),
        );
        let mut title = format!("Rebasing {branch} onto {onto}");
        let (step, count) = (told(step), told(count));
        if !step.is_empty() && !count.is_empty() {
            title.push_str(&format!(", commit {step} of {count}"));
        }
        if self.commit("REBASE_HEAD").is_some() {
            title.push_str(&format!(": {}", self.title("REBASE_HEAD").1));
        }
        (title, [onto, branch])
    }

    fn rebased_branch(&self) -> Option<String> {
        let mut names = ["rebase-merge/head-name", "rebase-apply/head-name"].into_iter();
        let head = names.find_map(|name| self.text(name))?;
        head.strip_prefix("refs/heads/").map(str::to_owned)
    }

    /// The text of a file.
    fn text(&self, name: &str) -> Option<String> {
        let mut bytes = Vec::new();
        let file = self.files.open(&self.repo.path().join(name)).ok()?;
        file.take(MAX_NOTE).read_to_end(&mut bytes).ok()?;
        Some(String::from_utf8_lossy(&bytes).trim_end().to_owned())
    }

    /// The commit that a file names first.
    fn commit(&self, name: &str) -> Option<ObjectId> {
        ObjectId::from_hex(self.text(name)?.lines().next()?.as_bytes()).ok()
    }

    /// The start of the id of that commit, and what its message says first.
    fn title(&self, name: &str) -> (String, String) {
        let title = self.commit(name).and_then(|id| {
            let commit = self.repo.find_object(id).ok()?.peel_to_commit().ok()?;
            Title::of(&commit).ok()
        });
        title.map_or_else(
            || ("a commit".to_owned(), String::new()),
            |title| (title.id, title.subject),
        )
    }
}

/// The name in a message such as `Merge branch 'topic' into main`.
fn merged_name(message: &str) -> Option<&str> {
    message.strip_prefix("Merge ")?.split('\'').nth(1)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::git::repository::tests::{discover, git, init, place, status, stopped_git};

    fn merge(root: &Path) -> Option<Merge> {
        let repo = discover(root).unwrap().unwrap();
        read(&place(), &repo, Some(&status(&repo).unwrap())).unwrap()
    }

    /// Commits these files, or that they are gone.
    fn commit(root: &Path, subject: &str, files: &[(&str, Option<&str>)]) {
        for (path, text) in files {
            match text {
                Some(text) => fs::write(root.join(path), text).unwrap(),
                None => fs::remove_file(root.join(path)).unwrap(),
            }
        }
        git(root, &["add", "--all"]);
        git(root, &["commit", "--allow-empty", "-m", subject]);
    }

    /// The branches `main`, which is checked out, and `topic` changed the same lines.
    fn two_branches(root: &Path) {
        init(root);
        let text = |first, last| format!("{first}\na\nb\nc\nd\ne\nf\n{last}\n");
        let image = |byte| format!("{byte}\0\n");
        commit(
            root,
            "Base",
            &[
                ("text.txt", Some(&text("one", "nine"))),
                ("image.png", Some(&image("base"))),
                ("gone.txt", Some("base\n")),
            ],
        );
        git(root, &["switch", "-c", "topic"]);
        commit(
            root,
            "Change the text",
            &[("text.txt", Some(&text("eins", "neun")))],
        );
        commit(
            root,
            "Change the rest",
            &[("image.png", Some(&image("theirs"))), ("gone.txt", None)],
        );
        git(root, &["switch", "main"]);
        commit(
            root,
            "Go on",
            &[
                ("text.txt", Some(&text("uno", "nueve"))),
                ("image.png", Some(&image("ours"))),
                ("gone.txt", Some("ours\n")),
            ],
        );
    }

    #[test]
    fn a_merge_tells_what_the_user_has_to_decide_and_what_is_decided() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        two_branches(root);
        assert_eq!(merge(root), None);
        stopped_git(root, &["merge", "topic"]);
        let found = merge(root).unwrap();
        assert_eq!(found.operation, Some(InProgress::Merge));
        assert_eq!(found.title, "Merging topic into main");
        assert_eq!(found.sides, ["main", "topic"]);
        assert_eq!(found.message.as_deref(), Some("Merge branch 'topic'"));
        let state = |path: &str| {
            let merge = merge(root).unwrap();
            let file = &merge.files[Path::new(path)];
            (file.resolved, file.is_whole, file.has_file())
        };
        let text = &found.files[Path::new("text.txt")];
        assert_eq!(text.conflicts, [0..5, 11..16]);
        assert_eq!(state("text.txt"), (Staged::No, false, [true, true]));
        assert_eq!(state("image.png"), (Staged::No, true, [true, true]));
        assert_eq!(state("gone.txt"), (Staged::No, true, [true, false]));

        fs::write(root.join("text.txt"), "decided\n").unwrap();
        git(root, &["add", "text.txt"]);
        git(root, &["checkout", "--ours", "image.png"]);
        git(root, &["add", "image.png"]);
        assert_eq!(state("text.txt").0, Staged::Yes);
        assert_eq!(
            state("image.png").0,
            Staged::Yes,
            "it is as in the last commit"
        );
        assert_eq!(merge(root).unwrap().unresolved().count(), 1);
        fs::write(root.join("text.txt"), "decided otherwise\n").unwrap();
        assert_eq!(state("text.txt").0, Staged::Partly);

        git(root, &["add", "--all"]);
        git(root, &["commit", "--no-edit"]);
        assert_eq!(merge(root), None, "Git still knows the versions");
    }

    #[test]
    fn a_rebase_tells_which_commit_it_puts_onto_which_branch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        two_branches(root);
        git(root, &["switch", "topic"]);
        stopped_git(root, &["rebase", "main"]);
        let found = merge(root).unwrap();
        assert_eq!(found.operation, Some(InProgress::Rebase));
        assert_eq!(
            found.title,
            "Rebasing topic onto main, commit 1 of 2: Change the text"
        );
        assert_eq!(found.sides, ["main", "topic"]);
        assert_eq!(found.message, None);
        assert_eq!(found.files.len(), 1);
    }

    #[test]
    fn a_picked_a_reverted_and_a_stashed_change_say_where_they_come_from() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        two_branches(root);
        let titles = |found: Merge| {
            let [_, theirs] = found.sides;
            let title = found.title.replace(&theirs, "<theirs>");
            (found.operation, title, found.message)
        };
        stopped_git(root, &["cherry-pick", "topic~"]);
        assert_eq!(
            titles(merge(root).unwrap()),
            (
                Some(InProgress::CherryPick),
                "Picking <theirs> into main: Change the text".to_owned(),
                Some("Change the text".to_owned())
            )
        );
        git(root, &["cherry-pick", "--abort"]);
        commit(root, "Later", &[("text.txt", Some("later\n"))]);
        stopped_git(root, &["revert", "HEAD~"]);
        let (operation, title, message) = titles(merge(root).unwrap());
        assert_eq!(operation, Some(InProgress::Revert));
        assert!(title.starts_with("Reverting ") && title.ends_with(" on main: Go on"));
        assert_eq!(message.as_deref(), Some("Revert \"Go on\""));
        git(root, &["revert", "--abort"]);
        fs::write(root.join("text.txt"), "put away\n").unwrap();
        git(root, &["stash"]);
        commit(root, "Last", &[("text.txt", Some("last\n"))]);
        stopped_git(root, &["stash", "pop"]);
        assert_eq!(
            titles(merge(root).unwrap()),
            (None, "Conflicts with <theirs>".to_owned(), None)
        );
    }

    #[test]
    fn an_operation_belongs_to_one_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let linked = root.join("linked");
        init(root);
        git(root, &["commit", "--allow-empty", "-m", "Base"]);
        git(root, &["worktree", "add", linked.to_str().unwrap()]);
        let operation = |root: &Path| InProgress::of(&discover(root).unwrap().unwrap());
        assert_eq!(operation(&linked), None);
        let folder = root.join(".git/worktrees/linked");
        fs::write(folder.join("MERGE_HEAD"), "").unwrap();
        assert_eq!(operation(&linked), Some(InProgress::Merge));
        assert_eq!(operation(root), None);
        fs::remove_file(folder.join("MERGE_HEAD")).unwrap();
        // Git applies patches from mails with the files of a rebase.
        let applied = folder.join("rebase-apply");
        fs::create_dir(&applied).unwrap();
        fs::write(applied.join("applying"), "").unwrap();
        assert_eq!(operation(&linked), None);
        fs::remove_file(applied.join("applying")).unwrap();
        fs::write(applied.join("rebasing"), "").unwrap();
        assert_eq!(operation(&linked), Some(InProgress::Rebase));
    }
}
