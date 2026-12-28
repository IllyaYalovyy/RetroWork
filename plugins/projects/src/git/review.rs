//! The changed files of a worktree, with the texts that a review compares.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read as _,
    os::unix::{ffi::OsStrExt as _, fs::MetadataExt as _},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

use gix::{
    ObjectId,
    bstr::{BStr, BString},
    index::entry::{Flags, Mode, Stage},
    worktree::stack::state::{attributes, ignore},
};
use retrowork_platform::{
    changes::{LineChange, Staged, Whitespace},
    review::{FileChange, MergedFile, ReviewFile},
};

use super::{
    comparison::{Choice, Comparer, Comparison, Since, Title},
    index::read as read_index,
    marks::{Branch, Marks},
    merge::{Merge, Unmerged, Version},
    repository::{
        FileStatus, Kind, MAX_TEXT_BYTES, Status, binary_attribute, external_clean_drivers,
        external_filter, remove_drivers, sparse_parent,
    },
};
use crate::navigation;

const MAX_LINES: usize = 20_000;
/// The files that one review lists.
pub(super) const MAX_FILES: usize = 500;
/// The texts that one review holds.
const MAX_BYTES: usize = 64 * 1024 * 1024;
/// Why a file has no text once a review holds that much.
const TOO_LARGE: &str = "The review is too large";

/// What an open review shows of a worktree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Wanted {
    /// The files that stay listed although Git may call them unchanged.
    pub(super) keep: BTreeSet<PathBuf>,
    /// An older commit to offer beside the usual ones.
    pub(super) chosen: Option<Since>,
    /// The older commit that the files are compared with, if they are.
    pub(super) since: Option<Since>,
    /// Which changes count.
    pub(super) whitespace: Whitespace,
}

/// The changed files of a worktree at one moment, compared with each base.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Snapshot {
    /// The branch that the worktree is on.
    pub(super) branch: Branch,
    /// The files that differ from the last commit, or whose staged text does.
    pub(super) commit: Vec<Arc<ReviewFile>>,
    /// The files that differ from the index.
    pub(super) index: Vec<Arc<ReviewFile>>,
    /// The id of each file's index entry, by the id of the file.
    pub(super) entries: BTreeMap<String, Option<String>>,
    /// Which files are missing from the lists.
    pub(super) note: Option<String>,
    /// The files that were to stay listed.
    pub(super) kept: BTreeSet<PathBuf>,
    /// Which commit is the last one, unless there is none yet.
    pub(super) head: Option<String>,
    /// The older commits that the files can be compared with.
    pub(super) choices: Vec<Choice>,
    /// The commits that only the present branch has, the first one first.
    pub(super) commits: Vec<ObjectId>,
    /// The comparison with the older commit that was asked for.
    pub(super) since: Option<(Since, Result<Comparison, String>)>,
    /// What Git left to the user there.
    pub(super) merge: Option<Arc<Merge>>,
}

impl Snapshot {
    /// Whether it tells what changed since the commit `since`.
    pub(super) fn has_read(&self, since: &Since) -> bool {
        self.since.as_ref().is_some_and(|(read, _)| read == since)
    }
}

/// What a file's texts are read from, and how they are compared. Files from equal
/// sources are equal.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Source {
    whitespace: Whitespace,
    staged: Option<Kind>,
    unstaged: Option<Kind>,
    renamed_from: Option<PathBuf>,
    commit: Option<(ObjectId, bool)>,
    /// The entry, whether it is a regular file, and whether it has a text.
    index: Option<(ObjectId, bool, bool)>,
    working: Option<Stamp>,
    /// What Git could not merge of the file.
    unmerged: Option<Unmerged>,
}

/// Tells one state of a file on disk from another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    modified: (i64, i64),
    changed: (i64, i64),
    inode: u64,
    size: u64,
    mode: u32,
}

impl Stamp {
    pub(super) fn of(path: &Path) -> Option<Self> {
        let metadata = path.symlink_metadata().ok()?;
        Some(Self {
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            inode: metadata.ino(),
            size: metadata.len(),
            mode: metadata.mode(),
        })
    }

    /// Whether the user may execute the file.
    pub(super) fn is_executable(&self) -> bool {
        self.mode & 0o100 != 0
    }
}

/// A worktree at one moment.
pub(super) struct Worktree<'a> {
    pub(super) root: &'a Path,
    pub(super) branch: &'a Branch,
    pub(super) repo: &'a gix::Repository,
    pub(super) index: &'a gix::index::State,
    pub(super) status: &'a Status,
    pub(super) merge: Option<&'a Arc<Merge>>,
    /// The files that stay listed although Git may call them unchanged.
    pub(super) keep: &'a BTreeSet<PathBuf>,
    /// Which changes count.
    pub(super) whitespace: Whitespace,
}

impl Worktree<'_> {
    /// The files that a commit could contain. There is one more than a review
    /// lists when there are too many.
    pub(super) fn changed_files(&self) -> impl Iterator<Item = (&Path, &FileStatus)> {
        (self.status.files.iter())
            .filter(|(_, file)| file.staged.is_some() || file.change().is_some())
            .map(|(path, file)| (path.as_path(), file))
            .take(MAX_FILES + 1)
    }

    pub(super) fn entry(&self, path: &Path) -> Option<&gix::index::Entry> {
        let path = BStr::new(path.as_os_str().as_bytes());
        (self.index).entry_by_path_and_stage(path, Stage::Unconflicted)
    }

    /// Which files are missing from `files`, which should be `count`.
    pub(super) fn note<'f>(
        &self,
        count: usize,
        mut files: impl Iterator<Item = &'f Arc<ReviewFile>>,
    ) -> Option<String> {
        if files.any(|file| file.problem.as_deref() == Some(TOO_LARGE)) {
            Some("The changes are too large to show every file".into())
        } else if count > MAX_FILES {
            Some(format!("Only the first {MAX_FILES} files are shown"))
        } else {
            (self.status.limited)
                .then(|| "The status of this worktree is too large to read".to_owned())
        }
    }
}

/// Counts the bytes of the texts that a review holds.
#[derive(Default)]
pub(super) struct Budget(usize);

impl Budget {
    /// Fails when there are too many to read another text.
    pub(super) fn check(&self) -> Result<(), String> {
        if self.0 < MAX_BYTES {
            Ok(())
        } else {
            Err(TOO_LARGE.into())
        }
    }

    pub(super) fn spend(&mut self, texts: &[&Text]) {
        let length = |text: &&Text| text.as_ref().map_or(0, |text| text.len());
        self.0 += texts.iter().map(length).sum::<usize>();
    }
}

/// A text of a file, or `None` when there is no file.
pub(super) type Text = Option<Arc<str>>;

/// The changes between two texts. A missing one counts as empty.
pub(super) fn changes(whitespace: Whitespace, old: &Text, new: &Text) -> Arc<[LineChange]> {
    let [old, new] = [old, new].map(|text| text.as_deref().unwrap_or_default());
    whitespace.line_changes(old, new).into()
}

/// A file as it was read last.
struct Known {
    source: Source,
    commit: Arc<ReviewFile>,
    index: Arc<ReviewFile>,
}

/// Reads the changed files of one worktree again and again. Only the texts of
/// files that changed since the last time are read again.
#[derive(Default)]
pub(super) struct Reader {
    known: BTreeMap<PathBuf, Known>,
    comparer: Comparer,
}

impl Reader {
    /// Reads the files that `status` lists, those that Git could not `merge`, and
    /// those to keep that it tracks. A file whose text cannot be shown says why.
    /// Performs repository I/O and belongs on the Git worker.
    pub(super) fn read(
        &mut self,
        root: &Path,
        status: &Status,
        merge: Option<&Arc<Merge>>,
        wanted: &Wanted,
        marks: &Marks,
    ) -> Result<Snapshot, String> {
        let mut read = || -> gix::Result<Snapshot> {
            let repo = gix::open(root)?;
            let index = read_index(&repo, &AtomicBool::new(false))?;
            let branch = Branch::of(&repo)?;
            marks.load(&repo, &branch);
            let mut plain = repo.clone();
            remove_drivers(&mut plain, "filter")?;
            let worktree = Worktree {
                root,
                branch: &branch,
                repo: &repo,
                index: &index,
                status,
                merge,
                keep: &wanted.keep,
                whitespace: wanted.whitespace,
            };
            let mut texts = LazyTexts {
                repo: &repo,
                plain: &plain,
                index: &index,
                texts: None,
            };
            let mut snapshot = self.read_uncommitted(&worktree, &mut texts)?;
            snapshot.kept.clone_from(&wanted.keep);
            snapshot.merge = merge.cloned();
            snapshot.branch.clone_from(&branch);
            snapshot.head = (repo.head_commit().and_then(|head| Title::of(&head)).ok())
                .map(|title| title.since());
            (snapshot.choices, snapshot.commits) =
                self.comparer.choices(&repo, wanted.chosen.as_ref());
            let since = wanted.since.clone();
            snapshot.since = since.map(|since| {
                let files = self.comparer.read(&worktree, &mut texts, &since, marks);
                (since, files)
            });
            Ok(snapshot)
        };
        read().map_err(|error| error.to_string())
    }

    /// Reads what differs from the last commit and from the index.
    fn read_uncommitted(
        &mut self,
        worktree: &Worktree<'_>,
        texts: &mut LazyTexts<'_>,
    ) -> gix::Result<Snapshot> {
        let (root, repo) = (worktree.root, worktree.repo);
        let tree = repo.find_tree(repo.head_tree_id_or_empty()?.detach())?;
        let clean = FileStatus::default();
        let unmerged = |path: &Path| worktree.merge.and_then(|merge| merge.files.get(path));
        // Those that wait for the user come first, also when there are too many.
        let key = |path| (unmerged(path).is_none(), path);
        let mut files: BTreeMap<(bool, &Path), &FileStatus> = (worktree.changed_files())
            .map(|(path, file)| (key(path), file))
            .collect();
        for path in worktree.merge.iter().flat_map(|merge| merge.files.keys()) {
            let file = worktree.status.files.get(path).unwrap_or(&clean);
            files.insert(key(path), file);
        }
        let count = files.len();
        while files.len() > MAX_FILES {
            files.pop_last();
        }
        for path in worktree.keep {
            files.entry(key(path)).or_insert(&clean);
        }

        let mut known = BTreeMap::new();
        let mut snapshot = Snapshot::default();
        let mut budget = Budget::default();
        for ((_, path), file) in files {
            let old = file.renamed_from.as_deref().unwrap_or(path);
            let source = Source {
                whitespace: worktree.whitespace,
                staged: file.staged,
                unstaged: file.unstaged,
                renamed_from: file.renamed_from.clone(),
                commit: (tree.lookup_entry_by_path(old)?)
                    .map(|entry| (entry.object_id(), entry.mode().is_blob())),
                index: worktree.entry(path).map(|entry| {
                    (
                        entry.id,
                        matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE),
                        !entry.flags.contains(Flags::INTENT_TO_ADD),
                    )
                }),
                working: Stamp::of(&root.join(path)),
                unmerged: unmerged(path).cloned(),
            };
            // An ignored file or one that was never saved is not a change.
            if std::ptr::eq(file, &clean)
                && source.commit.is_none()
                && source.index.is_none()
                && source.unmerged.is_none()
            {
                continue;
            }
            let read = match self.known.remove(path) {
                Some(read) if read.source == source => read,
                _ => {
                    let texts = texts.get()?;
                    let read = if sparse_parent(worktree.index, path) {
                        Err("The file is below a sparse directory".into())
                    } else {
                        (budget.check()).and_then(|()| texts.read(root, path, &source))
                    };
                    Known::new(root, path, source, read)
                }
            };
            budget.spend(&[
                &read.commit.base,
                &read.commit.checked,
                &read.commit.working,
            ]);
            let entry = read.source.index.map(|(id, ..)| id.to_string());
            snapshot.entries.insert(read.commit.id.clone(), entry);
            snapshot.commit.push(read.commit.clone());
            if file.staged.is_none() || file.unstaged.is_some() || read.source.unmerged.is_some() {
                snapshot.index.push(read.index.clone());
            }
            known.insert(path.to_owned(), read);
        }
        self.known = known;
        snapshot.note = worktree.note(count, snapshot.commit.iter());
        Ok(snapshot)
    }
}

/// The texts of a file. Each is `None` when there is no such file.
#[derive(Default)]
struct FileTexts {
    commit: Text,
    index: Text,
    working: Text,
    /// What both sides of a merge started from.
    before: Text,
}

impl Known {
    /// Describes a file for each base from the `texts` that were read, or the
    /// reason why there are none.
    fn new(root: &Path, path: &Path, source: Source, texts: Result<FileTexts, String>) -> Self {
        let (texts, problem) = match texts {
            Ok(texts) => (texts, None),
            Err(problem) => (FileTexts::default(), Some(problem)),
        };
        if let Some(unmerged) = &source.unmerged {
            let file = Arc::new(merged_file(root, path, &source, unmerged, (texts, problem)));
            return Self {
                commit: Arc::clone(&file),
                index: file,
                source,
            };
        }
        let clean = source.staged.is_none() && source.unstaged.is_none();
        let change = |had_file: bool| match source.unstaged {
            Some(Kind::Conflicted) => FileChange::Conflicted,
            _ if source.working.is_none() => FileChange::Deleted,
            _ if !had_file => FileChange::Added,
            _ if clean => FileChange::Unchanged,
            _ => FileChange::Modified,
        };
        let file = |change, old_path, base: &Text, state| ReviewFile {
            id: navigation::file_id(path),
            path: path.display().to_string(),
            old_path,
            file: root.join(path),
            change,
            base: base.clone(),
            checked: texts.index.clone(),
            working: texts.working.clone(),
            changes: changes(source.whitespace, base, &texts.working),
            whitespace: source.whitespace,
            state,
            discards: true,
            problem: problem.clone(),
            uses: None,
            measured: None,
            tried: None,
            merged: None,
        };
        let in_index = match (source.staged, source.unstaged) {
            (None, _) => Staged::No,
            (Some(_), None) => Staged::Yes,
            (Some(_), Some(_)) => Staged::Partly,
        };
        let renamed = source.renamed_from.as_ref();
        let since_commit = match change(source.commit.is_some()) {
            FileChange::Modified if renamed.is_some() => FileChange::Renamed,
            change => change,
        };
        let commit = file(
            since_commit,
            renamed.map(|path| path.display().to_string()),
            &texts.commit,
            in_index,
        );
        let in_index = source.index.is_some_and(|(_, _, text)| text);
        let index = file(change(in_index), None, &texts.index, Staged::No);
        Self {
            commit: Arc::new(commit),
            index: Arc::new(index),
            source,
        }
    }
}

/// Describes a file that Git could not merge. The file is checked, all of it, once
/// the user has decided it.
fn merged_file(
    root: &Path,
    path: &Path,
    source: &Source,
    unmerged: &Unmerged,
    (texts, problem): (FileTexts, Option<String>),
) -> ReviewFile {
    let FileTexts {
        commit: base,
        working,
        before,
        ..
    } = texts;
    let change = match (&source.working, &base) {
        _ if unmerged.resolved == Staged::No => FileChange::Conflicted,
        (None, _) => FileChange::Deleted,
        (Some(_), None) if problem.is_none() => FileChange::Added,
        _ if problem.is_none() && base == working => FileChange::Unchanged,
        _ => FileChange::Modified,
    };
    ReviewFile {
        id: navigation::file_id(path),
        path: path.display().to_string(),
        old_path: None,
        file: root.join(path),
        change,
        checked: (working.clone()).filter(|_| unmerged.resolved == Staged::Yes),
        // The review itself compares a text that may have conflicts.
        changes: match unmerged.resolved {
            Staged::No => Arc::default(),
            _ => changes(Whitespace::Compared, &base, &working),
        },
        whitespace: Whitespace::Compared,
        state: unmerged.resolved,
        // One that was resolved and is gone from disk comes back as it is staged.
        discards: source.working.is_none() && unmerged.resolved == Staged::Partly,
        problem,
        uses: None,
        measured: None,
        tried: None,
        merged: Some(Arc::new(MergedFile {
            before,
            has_file: unmerged.has_file(),
        })),
        base,
        working,
    }
}

/// The reader of texts, which is made once there is something to read.
pub(super) struct LazyTexts<'a> {
    repo: &'a gix::Repository,
    plain: &'a gix::Repository,
    index: &'a gix::index::State,
    texts: Option<Texts<'a>>,
}

impl<'a> LazyTexts<'a> {
    pub(super) fn get(&mut self) -> gix::Result<&mut Texts<'a>> {
        match self.texts {
            Some(ref mut texts) => Ok(texts),
            None => {
                let texts = Texts::new(self.repo, self.plain, self.index)?;
                Ok(self.texts.insert(texts))
            }
        }
    }
}

/// Reads texts as Git would check them out, so that they compare with files
/// on disk. No external filter runs.
pub(super) struct Texts<'a> {
    repo: &'a gix::Repository,
    attributes: gix::AttributeStack<'a>,
    matches: gix::attrs::search::Outcome,
    drivers: BTreeSet<BString>,
    pipeline: gix::filter::Pipeline<'a>,
}

impl<'a> Texts<'a> {
    /// `plain` is `repo` without its external filters.
    fn new(
        repo: &'a gix::Repository,
        plain: &'a gix::Repository,
        index: &gix::index::State,
    ) -> gix::Result<Self> {
        let stack = |repo: &'a gix::Repository| {
            repo.attributes(
                index,
                attributes::Source::WorktreeThenIdMapping,
                ignore::Source::WorktreeThenIdMappingIfNotSkipped,
                None,
            )
        };
        let attributes = stack(repo)?;
        Ok(Self {
            matches: attributes.selected_attribute_matches(["diff", "filter"]),
            drivers: external_clean_drivers(repo)?,
            pipeline: gix::filter::Pipeline::new(plain, stack(plain)?.detach())?,
            attributes,
            repo,
        })
    }

    /// Reads the texts of `path`, or tells why they cannot be shown.
    fn read(&mut self, root: &Path, path: &Path, source: &Source) -> Result<FileTexts, String> {
        if let Some(unmerged) = &source.unmerged {
            return self.read_unmerged(root, path, unmerged);
        }
        let regular = source.commit.is_none_or(|(_, regular)| regular)
            && source.index.is_none_or(|(_, regular, _)| regular);
        self.check(root, path, regular)?;
        let old = source.renamed_from.as_deref().unwrap_or(path);
        let commit = (source.commit).map(|(id, _)| self.blob(id, old));
        let index = source
            .index
            .filter(|(_, _, text)| *text)
            .map(|(id, ..)| self.blob(id, path));
        Ok(FileTexts {
            commit: commit.transpose()?,
            index: index.transpose()?,
            working: working_text(&root.join(path))?,
            before: None,
        })
    }

    /// The same for a file that Git could not merge. What stands for the last
    /// commit is what the present file is compared with: the version of the side
    /// that is checked out. While one side has no such file, it is what both
    /// sides started from, because that shows what is lost without the file.
    fn read_unmerged(
        &mut self,
        root: &Path,
        path: &Path,
        unmerged: &Unmerged,
    ) -> Result<FileTexts, String> {
        let regular = unmerged
            .versions
            .iter()
            .flatten()
            .all(|(_, regular)| *regular);
        self.check(root, path, regular)?;
        let mut text = |version: &Option<Version>| {
            let blob = version.map(|(id, _)| self.blob(id, path));
            blob.transpose()
        };
        // Nobody can choose between sides of which one cannot be shown.
        let [before, ours, theirs] = [
            text(&unmerged.versions[0])?,
            text(&unmerged.versions[1])?,
            text(&unmerged.versions[2])?,
        ];
        let is_decided = unmerged.resolved != Staged::No;
        let base = ours.filter(|_| is_decided || theirs.is_some());
        Ok(FileTexts {
            commit: base.or_else(|| before.clone()),
            index: None,
            working: working_text(&root.join(path))?,
            before,
        })
    }

    /// Checks that the file at `path` can be shown as text. `regular` tells
    /// whether Git stores it as a regular file.
    pub(super) fn check(&mut self, root: &Path, path: &Path, regular: bool) -> Result<(), String> {
        let on_disk = root.join(path).symlink_metadata().ok();
        if !regular || on_disk.is_some_and(|metadata| !metadata.is_file()) {
            return Err("Not a regular file, such as a link or a submodule".into());
        }
        self.attributes
            .at_path(path, None)
            .map_err(|error| error.to_string())?
            .matching_attributes(&mut self.matches);
        if binary_attribute(self.repo, &self.matches) {
            return Err("Git attributes mark this file as binary".into());
        }
        if let Some(filter) = external_filter(&self.matches, &self.drivers) {
            return Err(format!("The file needs the external Git filter '{filter}'"));
        }
        Ok(())
    }

    pub(super) fn blob(&mut self, id: ObjectId, path: &Path) -> Result<Arc<str>, String> {
        let bytes = self.blob_bytes(id, path);
        text(bytes.map_err(|error| error.to_string())?)
    }

    /// One byte more than the limit when the blob is larger.
    fn blob_bytes(&mut self, id: ObjectId, path: &Path) -> gix::Result<Vec<u8>> {
        if self.repo.find_header(id)?.size() > MAX_TEXT_BYTES as u64 {
            return Ok(vec![0; MAX_TEXT_BYTES + 1]);
        }
        let blob = self.repo.find_blob(id)?.take_data();
        let mut bytes = Vec::new();
        self.pipeline
            .convert_to_worktree(
                &blob,
                BStr::new(path.as_os_str().as_bytes()),
                Default::default(),
            )?
            .take(MAX_TEXT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(gix::Error::from_error)?;
        Ok(bytes)
    }
}

/// The text of the file at `path`, or `None` when it is gone.
pub(super) fn working_text(path: &Path) -> Result<Text, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("The file cannot be read: {error}")),
    };
    let mut bytes = Vec::new();
    file.take(MAX_TEXT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("The file cannot be read: {error}"))?;
    text(bytes).map(Some)
}

/// Checks that `bytes` are a text within the limits of a review.
fn text(bytes: Vec<u8>) -> Result<Arc<str>, String> {
    if bytes.len() > MAX_TEXT_BYTES {
        return Err("The file is larger than 1 MiB".into());
    }
    if bytes.contains(&0) {
        return Err("Binary file".into());
    }
    let text = String::from_utf8(bytes).map_err(|_| "The file is not UTF-8 text")?;
    if text.bytes().filter(|byte| *byte == b'\n').count() > MAX_LINES {
        return Err("The file has more than 20,000 lines".into());
    }
    Ok(text.into())
}

/// Whether a review of `root` can be opened, which must be a worktree.
pub(super) fn is_worktree(root: &Path) -> bool {
    root.is_absolute() && fs::exists(root.join(".git")).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::repository::tests::{git, init, snapshot};

    #[test]
    fn texts_are_read_as_git_checks_them_out_and_only_when_they_changed() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        init(&root);
        let write = |name: &str, bytes: &[u8]| fs::write(root.join(name), bytes).unwrap();
        write(
            ".gitattributes",
            b"*.crlf eol=crlf\n*.secret filter=lock\n*.raw -diff\n",
        );
        write("lines.crlf", b"one\r\ntwo\r\n");
        write("key.secret", b"old\n");
        write("data.raw", b"old\n");
        write("long.txt", b"old\n");
        write("wide.txt", b"old\n");
        write("same.txt", b"old\n");
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "Base"]);
        write("key.secret", b"new\n");
        git(&root, &["add", "key.secret"]);
        git(&root, &["config", "filter.lock.clean", "false"]);
        write("lines.crlf", b"one\r\nthree\r\n");
        write("data.raw", b"new\n");
        write("long.txt", "\n".repeat(MAX_LINES + 1).as_bytes());
        write("wide.txt", &vec![b' '; MAX_TEXT_BYTES + 1]);

        let mut reader = Reader::default();
        let wanted = Wanted {
            keep: BTreeSet::from([PathBuf::from("same.txt"), PathBuf::from("gone.txt")]),
            ..Wanted::default()
        };
        let mut read = || {
            let status = snapshot(&root);
            (reader.read(&root, &status, None, &wanted, &Marks::default())).unwrap()
        };
        let first = read();
        let file = |snapshot: &Snapshot, path: &str| {
            let file = snapshot.commit.iter().find(|file| file.path == path);
            Arc::clone(file.unwrap_or_else(|| panic!("{path} is not listed")))
        };
        let lines = file(&first, "lines.crlf");
        assert_eq!(lines.base.as_deref(), Some("one\r\ntwo\r\n"));
        assert_eq!(lines.changes.len(), 1, "only the changed line differs");
        let problem = |path| file(&first, path).problem.clone().unwrap_or_default();
        assert_eq!(
            problem("key.secret"),
            "The file needs the external Git filter 'lock'"
        );
        assert_eq!(
            problem("data.raw"),
            "Git attributes mark this file as binary"
        );
        assert_eq!(problem("long.txt"), "The file has more than 20,000 lines");
        assert_eq!(problem("wide.txt"), "The file is larger than 1 MiB");
        // A file that the user is in stays without a change, and one that Git
        // never saw is left out.
        assert_eq!(file(&first, "same.txt").change, FileChange::Unchanged);
        assert_eq!(first.commit.len(), 6);

        write("lines.crlf", b"one\r\nfour\r\n");
        let second = read();
        let kept = |path| Arc::ptr_eq(&file(&first, path), &file(&second, path));
        assert!(kept("same.txt") && kept("data.raw") && !kept("lines.crlf"));
        let working = file(&second, "lines.crlf").working.clone();
        assert_eq!(working.as_deref(), Some("one\r\nfour\r\n"));
    }
}
