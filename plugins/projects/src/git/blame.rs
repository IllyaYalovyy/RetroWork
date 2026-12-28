//! Tells which commit a line of a file comes from.

use std::{
    path::Path,
    sync::{Mutex, PoisonError, atomic::AtomicBool},
};

use gix::{
    blame::{BlameRanges, Options, Start},
    bstr::{BStr, ByteSlice as _},
    date::Time,
};
use retrowork_host::{
    RawPath,
    files::Files,
    place::Place,
    work::{Link, Lost, Never, Work},
};
use retrowork_platform::EditorText;
use serde::{Deserialize, Serialize};
use std::os::unix::ffi::OsStrExt as _;

use super::{
    index::read as read_index,
    repository::{MAX_TEXT_BYTES, discover, stored_text},
};

/// Finds the commit that last changed a line of a file.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct FindOrigin {
    pub(super) path: RawPath,
    /// The file as it is in the editor, saved or not.
    pub(super) text: EditorText,
    /// Counted from one.
    pub(super) line: usize,
}

/// Lets one line be looked up at a time. Going back through a long history takes a
/// while and cannot be stopped, and the user goes from line to line.
#[derive(Debug, Default)]
pub(crate) struct Turn(Mutex<()>);

impl Work for FindOrigin {
    const NAME: &'static str = "find the commit of a line";
    type Request = Never;
    type Event = Never;
    type Answer = Result<Origin, String>;

    fn run(self, place: &Place, link: &Link<Never, Never>) -> Self::Answer {
        if self.text.len() > MAX_TEXT_BYTES {
            return Err("The file is larger than 1 MiB".into());
        }
        let turns = place.shared::<Turn>();
        let _turns: Vec<_> = turns
            .map(|turn| turn.0.lock().unwrap_or_else(PoisonError::into_inner))
            .collect();
        if link.is_over() {
            return Err("The user went to another line".into());
        }
        let text = self.text.to_string();
        let origin = origin(place.files(), &self.path, &text, self.line);
        origin.map_err(|error| error.to_string())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Where a line comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Origin {
    Commit(Authored),
    /// The line is not in the last commit.
    Uncommitted,
    Untracked,
    OutsideGit,
}

/// The commit that a line comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Authored {
    /// The full id in hexadecimal digits.
    pub(super) id: String,
    /// The author's name, as the repository's mailmap corrects it.
    pub(super) author: String,
    pub(super) time: Time,
    /// The first paragraph of the message.
    pub(super) summary: String,
    pub(super) body: String,
}

impl Authored {
    /// Reads who made a commit and why, with the names from `mailmap`.
    pub(super) fn of(
        commit: &gix::Commit<'_>,
        mailmap: &gix::mailmap::Snapshot,
    ) -> gix::Result<Self> {
        let author = mailmap.resolve(commit.author()?);
        let message = commit.message()?;
        Ok(Self {
            id: commit.id.to_string(),
            author: author.name.to_str_lossy().into_owned(),
            time: author.time,
            summary: message.summary().to_str_lossy().into_owned(),
            body: (message.body)
                .map(|body| body.to_str_lossy().trim().to_owned())
                .unwrap_or_default(),
        })
    }
}

/// Finds the commit that last changed `line`, counted from one, of the file at
/// `path`. `text` is the file as it is in the editor, saved or not. Reads the
/// history back to that commit.
fn origin(files: &Files, path: &Path, text: &str, line: usize) -> gix::Result<Origin> {
    let Some(mut repo) = discover(files, path.parent().unwrap_or(path))? else {
        return Ok(Origin::OutsideGit);
    };
    let relative = repo
        .workdir()
        .and_then(|root| path.strip_prefix(root).ok())
        .map(Path::to_owned);
    let Some(relative) = relative else {
        return Ok(Origin::OutsideGit);
    };
    let index = read_index(files, &repo, &AtomicBool::new(false))?;
    let name = BStr::new(relative.as_os_str().as_bytes());
    if index.entry_by_path(name).is_none() {
        return Ok(Origin::Untracked);
    }
    let Some(head) = repo.head()?.try_into_peeled_id()? else {
        return Ok(Origin::Uncommitted);
    };
    let head = head.detach();
    let committed = (repo.find_commit(head)?.tree()?)
        .lookup_entry_by_path(&relative)?
        .is_some();
    if !committed {
        return Ok(Origin::Uncommitted);
    }
    let text = stored_text(&mut repo, &index, &relative, text)?;
    let line = u32::try_from(line).unwrap_or(u32::MAX);
    let outcome = gix::blame::file(
        &repo.objects,
        Start::Contents {
            first_suspect: head,
            contents: text.into(),
        },
        repo.commit_graph_if_enabled()?,
        &mut repo.diff_resource_cache_for_tree_diff()?,
        name,
        Options {
            diff_algorithm: gix::diff::blob::Algorithm::Histogram,
            ranges: BlameRanges::from_one_based_inclusive_range(line..=line)?,
            since: None,
            rewrites: Some(gix::diff::Rewrites::default()),
            debug_track_path: false,
        },
    )?;
    let commit = (outcome.entries.first())
        .map(|entry| entry.commit_id)
        .filter(|id| !id.is_null());
    let Some(id) = commit else {
        return Ok(Origin::Uncommitted);
    };
    let commit = Authored::of(&repo.find_commit(id)?, &repo.open_mailmap())?;
    Ok(Origin::Commit(commit))
}

#[cfg(test)]
mod tests {
    use std::{fs, process::Command};

    use super::*;
    use crate::git::repository::tests::{carry_out, git, init};

    /// What the pane is told about a line of the file at `path`, which has `text` in the
    /// editor.
    fn origin(path: &Path, text: &str, line: usize) -> Result<Origin, String> {
        let text = ropey::Rope::from_str(text).into();
        let path = path.into();
        carry_out(FindOrigin { path, text, line })
    }

    /// Commits all files as `author`.
    fn commit(root: &Path, author: &str, message: &str) {
        git(root, &["add", "."]);
        let author = format!("--author={author}");
        git(root, &["commit", &author, "-m", message]);
    }

    fn commit_of(path: &Path, text: &str, line: usize) -> (String, String) {
        match origin(path, text, line).unwrap() {
            Origin::Commit(commit) => (commit.author, commit.summary),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn each_line_leads_to_its_commit_through_edits_and_renames() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        init(&root);
        fs::write(
            root.join(".mailmap"),
            "Ada Lovelace <ada@example.invalid>\n",
        )
        .unwrap();
        fs::write(root.join(".gitattributes"), "*.txt eol=crlf\n").unwrap();
        fs::write(root.join("old.txt"), "one\r\ntwo\r\nthree\r\n").unwrap();
        commit(&root, "ada <ada@example.invalid>", "Count to three");
        fs::rename(root.join("old.txt"), root.join("new.txt")).unwrap();
        commit(&root, "Bob <bob@example.invalid>", "Rename the file");
        let path = root.join("new.txt");
        fs::write(&path, "one\r\nTWO\r\nthree\r\n").unwrap();
        commit(
            &root,
            "Bob <bob@example.invalid>",
            "Shout\n\nIt was too quiet.\n",
        );

        // The first line is typed and not saved.
        let text = "zero\r\none\r\nTWO\r\nthree\r\n";
        let ada = ("Ada Lovelace".to_owned(), "Count to three".to_owned());
        assert_eq!(origin(&path, text, 1).unwrap(), Origin::Uncommitted);
        assert_eq!(commit_of(&path, text, 2), ada);
        assert_eq!(commit_of(&path, text, 4), ada);
        assert_eq!(origin(&path, text, 5).unwrap(), Origin::Uncommitted);
        let Origin::Commit(shout) = origin(&path, text, 3).unwrap() else {
            panic!("the line is committed");
        };
        let head = Command::new("git")
            .current_dir(&root)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert_eq!(shout.id, String::from_utf8(head.stdout).unwrap().trim());
        assert_eq!(
            (&*shout.author, &*shout.summary, &*shout.body),
            ("Bob", "Shout", "It was too quiet.")
        );
    }

    #[test]
    fn files_without_a_commit_are_told_apart() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let path = root.join("notes.txt");
        fs::write(&path, "one\n").unwrap();
        let origin = || origin(&path, "one\n", 1).unwrap();
        assert_eq!(origin(), Origin::OutsideGit);
        init(&root);
        assert_eq!(origin(), Origin::Untracked);
        git(&root, &["add", "."]);
        assert_eq!(origin(), Origin::Uncommitted);
        fs::write(root.join("other.txt"), "").unwrap();
        git(&root, &["add", "other.txt"]);
        git(&root, &["commit", "-m", "Other", "other.txt"]);
        assert_eq!(origin(), Origin::Uncommitted);
    }
}
