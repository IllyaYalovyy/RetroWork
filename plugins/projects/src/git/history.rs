//! Reads which commits changed a repository, a part of it or some rows of a
//! file, and what one of them changed.

use std::{
    collections::{BTreeMap, BTreeSet, BinaryHeap},
    ops::Range,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use gix::{
    ObjectId,
    bstr::ByteSlice as _,
    diff::blob::{
        Algorithm, Diff, InternedInput, UnifiedDiff,
        unified_diff::{ConsumeBinaryHunk, ConsumeBinaryHunkDelegate, ContextSize, HunkHeader},
    },
    object::tree::diff::ChangeDetached,
    objs::tree::EntryMode,
    revision::walk::Sorting,
    traverse::commit::simple::CommitTimeOrder,
};
use retrowork_platform::changes::MovedRows;
use ropey::Rope;

use super::{
    blame::Authored,
    comparison::tip,
    index::read as read_index,
    repository::{Kind, path_from_git, stored_text},
};

/// The files of a commit that are listed.
const MAX_FILES: usize = 200;
/// The lines of a larger file are not counted.
const MAX_BYTES: usize = 1024 * 1024;
/// The changed lines that are shown.
const MAX_LINES: usize = 500;
/// The branches and tags that are looked up.
const MAX_NAMES: usize = 10_000;
/// The commits of a file have most of their folders in common.
const CACHED_BYTES: usize = 16 * 1024 * 1024;

/// What a history is about.
#[derive(Clone, Debug)]
pub(super) struct Subject {
    /// The root of the worktree.
    pub(super) root: PathBuf,
    /// The only file or folder to tell about, from the root on.
    pub(super) path: Option<PathBuf>,
    /// The only rows of the file to tell about, and the text that has them.
    pub(super) rows: Option<(Range<usize>, Rope)>,
}

impl Subject {
    /// Everything in the worktree at `root`.
    pub(super) fn whole(root: PathBuf) -> Self {
        Self {
            root,
            path: None,
            rows: None,
        }
    }
}

/// A file or a folder in a commit, or only some rows of a file.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Part {
    pub(super) path: PathBuf,
    /// The first of the rows and the one after the last.
    pub(super) rows: Option<(usize, usize)>,
}

/// A commit of a history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) commit: Authored,
    /// Where it has what the history is about.
    pub(super) part: Option<Part>,
    /// Whether it joins several commits.
    pub(super) is_merge: bool,
}

impl Entry {
    fn new(
        commit: &gix::Commit<'_>,
        mailmap: &gix::mailmap::Snapshot,
        part: Option<Part>,
    ) -> gix::Result<Self> {
        Ok(Self {
            commit: Authored::of(commit, mailmap)?,
            part,
            is_merge: commit.parent_ids().count() > 1,
        })
    }
}

/// The branches and tags of a repository, and what is checked out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Names {
    /// The commit that is checked out.
    pub(super) head: Option<ObjectId>,
    /// The full name of the branch that is checked out, if there is one.
    pub(super) branch: Option<String>,
    /// The full names of all branches, first the local ones.
    pub(super) branches: Vec<String>,
    /// The short names of branches and tags by the id of their commit.
    names: BTreeMap<String, Vec<String>>,
}

impl Names {
    pub(super) fn read(repo: &gix::Repository) -> gix::Result<Self> {
        let mut names: BTreeMap<_, Vec<_>> = BTreeMap::new();
        let mut branches = Vec::new();
        for reference in repo.references()?.all()?.take(MAX_NAMES) {
            let Ok(mut reference) = reference else {
                continue;
            };
            let Some((folder, name)) = reference.name().category_and_short_name() else {
                continue;
            };
            use gix::refs::Category::{LocalBranch, RemoteBranch, Tag};
            // Every remote names its main branch twice.
            if !matches!(folder, LocalBranch | RemoteBranch | Tag) || name.ends_with(b"/HEAD") {
                continue;
            }
            let name = name.to_string();
            if folder != Tag {
                branches.push(reference.name().as_bstr().to_string());
            }
            if let Ok(commit) = reference.peel_to_id() {
                names.entry(commit.to_string()).or_default().push(name);
            }
        }
        let head = repo.head()?.try_into_peeled_id()?;
        let branch = repo.head_name()?;
        Ok(Self {
            head: head.map(gix::Id::detach),
            branch: branch.map(|name| name.as_bstr().to_string()),
            branches,
            names,
        })
    }

    /// The full names of the branches that are not checked out.
    pub(super) fn others(&self) -> impl Iterator<Item = &String> + Clone {
        (self.branches.iter()).filter(|name| self.branch.as_ref() != Some(*name))
    }

    /// `branch`, unless it is gone or checked out.
    pub(super) fn other<'a>(&self, branch: Option<&'a str>) -> Option<&'a str> {
        branch.filter(|name| self.others().any(|other| other == name))
    }

    /// The names of the commit `id`.
    pub(super) fn of(&self, id: &str) -> &[String] {
        self.names.get(id).map_or(&[], Vec::as_slice)
    }
}

/// Opens the worktree at `root` to read many commits.
pub(super) fn open(root: &Path) -> gix::Result<gix::Repository> {
    let mut repo = gix::open(root)?;
    repo.object_cache_size_if_unset(CACHED_BYTES);
    Ok(repo)
}

/// Reads the commits that `subject` is about, latest first, and gives them to
/// `found`. They are those of the `branch` with this full name, or of what is checked
/// out. Gives `None` for each commit that is not about the subject, and stops once
/// the answer is `false`.
pub(super) fn read(
    repo: &mut gix::Repository,
    subject: &Subject,
    branch: Option<&str>,
    mut found: impl FnMut(Option<Entry>) -> bool,
) -> gix::Result<()> {
    let last = match branch {
        Some(branch) => tip(repo, branch),
        None => repo.head()?.try_into_peeled_id()?.map(gix::Id::detach),
    };
    let Some(head) = last else {
        return Ok(());
    };
    let mailmap = repo.open_mailmap();
    let Some(path) = &subject.path else {
        let latest = Sorting::ByCommitTime(CommitTimeOrder::NewestFirst);
        for commit in repo.rev_walk([head]).sorting(latest).all()? {
            let entry = Entry::new(&commit?.object()?, &mailmap, None)?;
            if !found(Some(entry)) {
                break;
            }
        }
        return Ok(());
    };
    let mut rows = None;
    if let Some((shown, text)) = &subject.rows {
        rows = committed_rows(repo, head, path, shown, text)?;
        if rows.is_none() {
            return Ok(());
        }
    }
    let head = repo.find_commit(head)?;
    if entry_at(&head.tree()?, path)?.is_none() {
        return Ok(());
    }
    let mut walk = Walk::default();
    let path = path.clone();
    walk.push(&head, Part { path, rows })?;
    while let Some((_, id, part)) = walk.next.pop() {
        let commit = repo.find_commit(id)?;
        let entry = if walk.changes(repo, &commit, &part)? {
            Some(Entry::new(&commit, &mailmap, Some(part))?)
        } else {
            None
        };
        if !found(entry) {
            break;
        }
    }
    Ok(())
}

/// Where the rows `shown` of the `text` in the editor are in the last commit, if
/// it has any of them.
fn committed_rows(
    repo: &mut gix::Repository,
    head: ObjectId,
    path: &Path,
    shown: &Range<usize>,
    text: &Rope,
) -> gix::Result<Option<(usize, usize)>> {
    let index = read_index(repo, &AtomicBool::new(false))?;
    let stored = stored_text(repo, &index, path, &text.to_string())?;
    let Some((_, id)) = entry_at(&repo.find_commit(head)?.tree()?, path)? else {
        return Ok(None);
    };
    let stored = Rope::from_str(&stored.to_str_lossy());
    let (rows, _) = rows_before(shown, &stored, &text_of(repo, id)?);
    Ok(rows.map(|rows| (rows.start, rows.end)))
}

/// Goes back through the commits that a part of a repository went through. Of a
/// merge, only the side is followed that the part came from.
#[derive(Default)]
struct Walk {
    /// Each with its time in seconds, so that the latest is the greatest.
    next: BinaryHeap<(i64, ObjectId, Part)>,
    known: BTreeSet<(ObjectId, PathBuf)>,
}

impl Walk {
    fn push(&mut self, commit: &gix::Commit<'_>, part: Part) -> gix::Result<()> {
        if self.known.insert((commit.id, part.path.clone())) {
            (self.next).push((commit.time()?.seconds, commit.id, part));
        }
        Ok(())
    }

    /// Whether `commit` changed `part`. Goes on with the commits before it.
    fn changes(
        &mut self,
        repo: &gix::Repository,
        commit: &gix::Commit<'_>,
        part: &Part,
    ) -> gix::Result<bool> {
        let tree = commit.tree()?;
        let here = entry_at(&tree, &part.path)?;
        let mut parents = Vec::new();
        for id in commit.parent_ids() {
            // A shallow clone does not have the oldest ones.
            let Some(parent) = repo.try_find_object(id)? else {
                continue;
            };
            let parent = parent.peel_to_commit()?;
            let before = entry_at(&parent.tree()?, &part.path)?;
            if before == here {
                self.push(&parent, part.clone())?;
                return Ok(false);
            }
            parents.push((parent, before));
        }
        let mut has_changed = parents.is_empty();
        for (parent, before) in parents {
            let is_folder = here.is_some_and(|(mode, _)| mode.is_tree());
            let (path, before) = match before {
                Some((_, id)) => (part.path.clone(), id),
                None if is_folder => {
                    has_changed = true;
                    continue;
                }
                None => match renamed_from(repo, &parent.tree()?, &tree, &part.path)? {
                    Some(old) => old,
                    None => {
                        has_changed = true;
                        continue;
                    }
                },
            };
            let rows = match (part.rows, here) {
                (Some((start, end)), Some((_, here))) => {
                    let (here, before) = (text_of(repo, here)?, text_of(repo, before)?);
                    let (before, touched) = rows_before(&(start..end), &here, &before);
                    has_changed |= touched;
                    // Without any, this commit wrote all of them.
                    let Some(before) = before else { continue };
                    Some((before.start, before.end))
                }
                _ => {
                    has_changed = true;
                    None
                }
            };
            self.push(&parent, Part { path, rows })?;
        }
        Ok(has_changed)
    }
}

/// Where `rows` of `text` are in the text `before`, if it has any of them, and
/// whether something in them is different there.
fn rows_before(rows: &Range<usize>, text: &Rope, before: &Rope) -> (Option<Range<usize>>, bool) {
    let Some(moved) = MovedRows::between(text, before) else {
        return (Some(rows.clone()), false);
    };
    let older = moved.moved(rows).unwrap_or_else(|part| part);
    let is_touched = older.len() != rows.len() || rows.clone().any(|row| moved.row(row).is_err());
    ((!older.is_empty()).then_some(older), is_touched)
}

/// What a tree has at `path`: a file or a folder, by the id of its content.
fn entry_at(tree: &gix::Tree<'_>, path: &Path) -> gix::Result<Option<(EntryMode, ObjectId)>> {
    let entry = tree.lookup_entry_by_path(path)?;
    Ok(entry.map(|entry| (entry.mode(), entry.object_id())))
}

fn text_of(repo: &gix::Repository, id: ObjectId) -> gix::Result<Rope> {
    Ok(Rope::from_str(&repo.find_blob(id)?.data.to_str_lossy()))
}

/// The path and the id that the file at `path` in the tree `new` has in `old`, if
/// it was moved.
fn renamed_from(
    repo: &gix::Repository,
    old: &gix::Tree<'_>,
    new: &gix::Tree<'_>,
    path: &Path,
) -> gix::Result<Option<(PathBuf, ObjectId)>> {
    let changes = repo.diff_tree_to_tree(old, new, None)?;
    Ok(changes.into_iter().find_map(|change| match change {
        ChangeDetached::Rewrite {
            source_location,
            source_id,
            location,
            copy: false,
            ..
        } if path_from_git(location.as_bstr()) == path => {
            Some((path_from_git(source_location.as_bstr()), source_id))
        }
        _ => None,
    }))
}

/// What a commit changed.
#[derive(Debug, Default)]
pub(super) struct Changes {
    pub(super) files: Vec<Changed>,
    /// How many more files it changed than are listed.
    pub(super) others: usize,
    /// The changed lines of the file that the history is about, with some lines
    /// around them.
    pub(super) lines: String,
}

/// A file that a commit changed.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Changed {
    pub(super) kind: Kind,
    pub(super) path: PathBuf,
    /// The path that it had before, if that was another one.
    pub(super) from: Option<PathBuf>,
    /// The numbers of added and removed lines, unless it is no text or too large.
    pub(super) counts: Option<(u32, u32)>,
}

/// Reads what the commit `id` changed. Of a merge, that is what it brought into
/// the branch. The changed lines are those of `part`, if that is a file.
pub(super) fn changes(
    repo: &gix::Repository,
    id: &str,
    part: Option<&Part>,
) -> gix::Result<Changes> {
    let commit = repo.find_commit(ObjectId::from_hex(id.as_bytes())?)?;
    let old = match commit.parent_ids().next() {
        Some(parent) => match repo.try_find_object(parent)? {
            Some(parent) => parent.peel_to_commit()?.tree()?,
            None => repo.empty_tree(),
        },
        None => repo.empty_tree(),
    };
    let mut result = Changes::default();
    for change in repo.diff_tree_to_tree(&old, &commit.tree()?, None)? {
        if change.entry_mode().is_tree() {
            continue;
        }
        let path = path_from_git(change.location());
        let is_asked = part.is_some_and(|part| part.path == path);
        if result.files.len() >= MAX_FILES && !is_asked {
            result.others += 1;
            continue;
        }
        let (kind, from, old, new) = match &change {
            ChangeDetached::Addition { id, .. } => (Kind::Added, None, None, Some(*id)),
            ChangeDetached::Deletion { id, .. } => (Kind::Deleted, None, Some(*id), None),
            ChangeDetached::Modification {
                previous_id, id, ..
            } => (Kind::Modified, None, Some(*previous_id), Some(*id)),
            ChangeDetached::Rewrite {
                source_location,
                source_id,
                id,
                copy,
                ..
            } => {
                let from = path_from_git(source_location.as_bstr());
                let kind = if *copy { Kind::Added } else { Kind::Renamed };
                (kind, Some(from), Some(*source_id), Some(*id))
            }
        };
        let texts = if change.entry_mode().is_blob() {
            [text(repo, old)?, text(repo, new)?]
        } else {
            [None, None]
        };
        let mut counts = None;
        if let [Some(old), Some(new)] = texts {
            let input = InternedInput::new(old.as_slice(), new.as_slice());
            let mut diff = Diff::compute(Algorithm::Histogram, &input);
            counts = Some((diff.count_additions(), diff.count_removals()));
            if let Some(part) = part.filter(|_| is_asked) {
                diff.postprocess_lines(&input);
                let lines = Lines::new(part.rows);
                let lines = ConsumeBinaryHunk::new(lines, "\n");
                let lines = UnifiedDiff::new(&diff, &input, lines, ContextSize::default());
                let lines = lines.consume().map_err(gix::Error::from_error)?;
                result.lines = lines.text;
            }
        }
        result.files.push(Changed {
            kind,
            path,
            from,
            counts,
        });
    }
    Ok(result)
}

/// The content of the file `id`, which is empty without one. `None` if it is no
/// text or too large.
fn text(repo: &gix::Repository, id: Option<ObjectId>) -> gix::Result<Option<Vec<u8>>> {
    let Some(id) = id else {
        return Ok(Some(Vec::new()));
    };
    if repo.find_header(id)?.size() > MAX_BYTES as u64 {
        return Ok(None);
    }
    let data = repo.find_blob(id)?.detach().data;
    Ok((!data.contains(&0)).then_some(data))
}

/// Collects the changed lines of a file, or of some of its rows.
struct Lines {
    /// The numbers of the lines that are asked for, counted from one.
    wanted: Range<u32>,
    count: usize,
    text: String,
}

impl Lines {
    fn new(rows: Option<(usize, usize)>) -> Self {
        let number = |row: usize| u32::try_from(row + 1).unwrap_or(u32::MAX);
        Self {
            wanted: rows.map_or(0..u32::MAX, |(start, end)| number(start)..number(end)),
            count: 0,
            text: String::new(),
        }
    }
}

impl ConsumeBinaryHunkDelegate for Lines {
    fn consume_binary_hunk(
        &mut self,
        header: HunkHeader,
        text: &str,
        lines: &[u8],
    ) -> std::io::Result<()> {
        let (start, count) = (header.after_hunk_start, header.after_hunk_len);
        if start >= self.wanted.end || start + count < self.wanted.start || self.count >= MAX_LINES
        {
            return Ok(());
        }
        self.text.push_str(text);
        for line in lines.lines_with_terminator().take(MAX_LINES - self.count) {
            self.text
                .push_str(line.to_str_lossy().trim_end_matches(['\r', '\n']));
            self.text.push('\n');
            self.count += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::git::repository::tests::{git, init};

    struct Fixture {
        root: PathBuf,
        _directory: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            init(&root);
            Self {
                root,
                _directory: directory,
            }
        }

        fn write(&self, name: &str, text: &str) {
            let path = self.root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn commit(&self, message: &str) {
            git(&self.root, &["add", "--all"]);
            git(&self.root, &["commit", "-m", message]);
        }

        /// The subjects of the commits about `path` or only about rows of `text`.
        fn subjects(&self, path: Option<&str>, rows: Option<(Range<usize>, &str)>) -> Vec<String> {
            self.entries(path, rows)
                .into_iter()
                .map(|entry| entry.commit.summary)
                .collect()
        }

        fn entries(&self, path: Option<&str>, rows: Option<(Range<usize>, &str)>) -> Vec<Entry> {
            let subject = Subject {
                root: self.root.clone(),
                path: path.map(PathBuf::from),
                rows: rows.map(|(rows, text)| (rows, Rope::from_str(text))),
            };
            let mut entries = Vec::new();
            read(&mut open(&self.root).unwrap(), &subject, None, |entry| {
                entries.extend(entry);
                true
            })
            .unwrap();
            entries
        }
    }

    #[test]
    fn a_part_has_the_commits_that_changed_it() {
        let fixture = Fixture::new();
        fixture.write("src/old.txt", "one\ntwo\nthree\nfour\nfive\n");
        fixture.commit("Add");
        fixture.write("src/other.txt", "other\n");
        fixture.commit("Other");
        fixture.write("src/old.txt", "one\nTWO\nthree\nfour\nfive\n");
        fixture.commit("Second");
        git(&fixture.root, &["mv", "src/old.txt", "new.txt"]);
        fixture.commit("Move");
        fixture.write("new.txt", "zero\none\nTWO\nthree\nfour\nFIVE\n");
        fixture.commit("Around");
        git(&fixture.root, &["tag", "v1"]);

        let all = ["Around", "Move", "Second", "Other", "Add"];
        assert_eq!(fixture.subjects(None, None), all);
        for (path, subjects) in [
            ("new.txt", &["Around", "Move", "Second", "Add"][..]),
            ("src", &["Move", "Second", "Other", "Add"]),
            ("src/other.txt", &["Other"]),
            ("gone.txt", &[]),
        ] {
            assert_eq!(fixture.subjects(Some(path), None), subjects, "{path}");
        }

        // The editor has an unsaved line above.
        let shown = "new\nzero\none\nTWO\nthree\nfour\nFIVE\n";
        for (rows, subjects) in [
            (3..4, &["Second", "Add"][..]),
            (4..6, &["Add"]),
            (6..7, &["Around", "Add"]),
            (1..2, &["Around"]),
            (0..1, &[]),
        ] {
            let found = fixture.subjects(Some("new.txt"), Some((rows.clone(), shown)));
            assert_eq!(found, subjects, "{rows:?}");
        }
        let entries = fixture.entries(Some("new.txt"), Some((3..4, shown)));
        let part = entries[1].part.as_ref().unwrap();
        assert_eq!(
            (&*part.path, part.rows),
            (Path::new("src/old.txt"), Some((1, 2)))
        );

        let names = Names::read(&open(&fixture.root).unwrap()).unwrap();
        let entries = fixture.entries(None, None);
        assert_eq!(names.of(&entries[0].commit.id), ["main", "v1"]);
        assert_eq!(names.of(&entries[1].commit.id), [""; 0]);
    }

    #[test]
    fn of_a_merge_the_side_is_followed_that_a_file_came_from() {
        let fixture = Fixture::new();
        fixture.write("a.txt", "a\n");
        fixture.commit("Base");
        git(&fixture.root, &["checkout", "-b", "side"]);
        fixture.write("a.txt", "side\n");
        fixture.commit("Side");
        git(&fixture.root, &["checkout", "main"]);
        fixture.write("b.txt", "b\n");
        fixture.commit("Main");
        git(&fixture.root, &["merge", "--no-ff", "-m", "Merge", "side"]);

        assert_eq!(fixture.subjects(None, None)[0], "Merge");
        assert_eq!(fixture.subjects(Some("a.txt"), None), ["Side", "Base"]);
        assert_eq!(fixture.subjects(Some("b.txt"), None), ["Main"]);
        let row = Some((0..1, "side\n"));
        assert_eq!(fixture.subjects(Some("a.txt"), row), ["Side", "Base"]);
    }

    #[test]
    fn a_commit_tells_which_files_and_lines_it_changed() {
        let fixture = Fixture::new();
        let text = |changed: &str| format!("1\n2\n3\n{changed}\n5\n6\n7\n8\n9\n10\n11\n12\n13\n");
        fixture.write("a.txt", &text("4"));
        fixture.write("gone.txt", "gone\n");
        fixture.write("moved.txt", "moved\naway\nfrom\nhere\n");
        fixture.commit("Add");
        fixture.write("a.txt", &(text("four") + "14\n"));
        fixture.write("data", "\0");
        git(&fixture.root, &["rm", "gone.txt"]);
        git(&fixture.root, &["mv", "moved.txt", "there.txt"]);
        fixture.commit("Change");

        let repo = open(&fixture.root).unwrap();
        let entries = fixture.entries(Some("a.txt"), None);
        let [changed, added] = &entries[..] else {
            panic!("{entries:?}")
        };
        let changed = &changed.commit.id;
        let part = |rows| Part {
            path: "a.txt".into(),
            rows,
        };
        let read = changes(&repo, changed, Some(&part(None))).unwrap();
        let mut files: Vec<_> = (read.files.iter())
            .map(|file| (&*file.path, file.kind, file.from.as_deref(), file.counts))
            .collect();
        files.sort_by_key(|file| file.0);
        let path = Path::new;
        assert_eq!(
            files,
            [
                (path("a.txt"), Kind::Modified, None, Some((2, 1))),
                (path("data"), Kind::Added, None, None),
                (path("gone.txt"), Kind::Deleted, None, Some((0, 1))),
                (
                    path("there.txt"),
                    Kind::Renamed,
                    Some(path("moved.txt")),
                    Some((0, 0))
                ),
            ]
        );
        assert_eq!(read.others, 0);
        let first = "@@ -1,7 +1,7 @@\n 1\n 2\n 3\n-4\n+four\n 5\n 6\n 7\n";
        let second = "@@ -11,3 +11,4 @@\n 11\n 12\n 13\n+14\n";
        assert_eq!(read.lines, format!("{first}{second}"));

        // Only the change in the asked rows is told about.
        let row = part(Some((3, 4)));
        assert_eq!(changes(&repo, changed, Some(&row)).unwrap().lines, first);
        let added = changes(&repo, &added.commit.id, None).unwrap();
        assert_eq!((added.files.len(), added.lines), (3, String::new()));
    }
}
