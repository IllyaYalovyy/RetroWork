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
    changes::{Staged, line_changes},
    review::{FileChange, ReviewFile},
};

use super::{
    index::read as read_index,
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

/// The changed files of a worktree at one moment, compared with each base.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Snapshot {
    /// The files that differ from the last commit, or whose staged text does.
    pub(super) commit: Vec<Arc<ReviewFile>>,
    /// The files that differ from the index.
    pub(super) index: Vec<Arc<ReviewFile>>,
    /// The id of each file's index entry, by the id of the file.
    pub(super) entries: BTreeMap<String, Option<String>>,
    /// Which files are missing from the lists.
    pub(super) note: Option<String>,
}

/// What a file's texts are read from. Texts from equal sources are equal.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Source {
    staged: Option<Kind>,
    unstaged: Option<Kind>,
    renamed_from: Option<PathBuf>,
    commit: Option<(ObjectId, bool)>,
    /// The entry, whether it is a regular file, and whether it has a text.
    index: Option<(ObjectId, bool, bool)>,
    working: Option<Stamp>,
}

/// Tells one state of a file on disk from another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    modified: (i64, i64),
    changed: (i64, i64),
    inode: u64,
    size: u64,
    mode: u32,
}

impl Stamp {
    fn of(path: &Path) -> Option<Self> {
        let metadata = path.symlink_metadata().ok()?;
        Some(Self {
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            inode: metadata.ino(),
            size: metadata.len(),
            mode: metadata.mode(),
        })
    }
}

/// A file as it was read last.
struct Known {
    source: Source,
    commit: Arc<ReviewFile>,
    index: Arc<ReviewFile>,
    bytes: usize,
}

/// Reads the changed files of one worktree again and again. Only the texts of
/// files that changed since the last time are read again.
#[derive(Default)]
pub(super) struct Reader {
    known: BTreeMap<PathBuf, Known>,
}

impl Reader {
    /// Reads the files that `status` lists, and those of `keep` that Git
    /// tracks. A file whose text cannot be shown says why. Performs repository
    /// I/O and belongs on the Git worker.
    pub(super) fn read(
        &mut self,
        root: &Path,
        status: &Status,
        keep: &BTreeSet<PathBuf>,
    ) -> Result<Snapshot, String> {
        self.read_files(root, status, keep)
            .map_err(|error| error.to_string())
    }

    fn read_files(
        &mut self,
        root: &Path,
        status: &Status,
        keep: &BTreeSet<PathBuf>,
    ) -> gix::Result<Snapshot> {
        let repo = gix::open(root)?;
        let index = read_index(&repo, &AtomicBool::new(false))?;
        let tree = repo.find_tree(repo.head_tree_id_or_empty()?.detach())?;
        let mut plain = repo.clone();
        remove_drivers(&mut plain, "filter")?;
        let mut texts = None;

        let clean = FileStatus::default();
        let listed = (status.files.iter()).filter(|(_, file)| {
            file.staged.is_some() || file.unstaged.is_some_and(|kind| kind != Kind::Ignored)
        });
        let mut files: BTreeMap<&Path, &FileStatus> = listed
            .map(|(path, file)| (path.as_path(), file))
            .take(MAX_FILES + 1)
            .collect();
        let mut note = status
            .limited
            .then(|| "The status of this worktree is too large to read".to_owned());
        if files.len() > MAX_FILES {
            files.pop_last();
            note = Some(format!("Only the first {MAX_FILES} files are shown"));
        }

        let mut known = BTreeMap::new();
        let mut snapshot = Snapshot::default();
        let mut bytes = 0;
        let kept = (keep.iter())
            .filter(|path| !files.contains_key(path.as_path()))
            .map(|path| (path.as_path(), &clean))
            .collect::<Vec<_>>();
        files.extend(kept);
        for (path, file) in files {
            let key = BStr::new(path.as_os_str().as_bytes());
            let old = file.renamed_from.as_deref().unwrap_or(path);
            let entry = index.entry_by_path_and_stage(key, Stage::Unconflicted);
            let source = Source {
                staged: file.staged,
                unstaged: file.unstaged,
                renamed_from: file.renamed_from.clone(),
                commit: (tree.lookup_entry_by_path(old)?)
                    .map(|entry| (entry.object_id(), entry.mode().is_blob())),
                index: entry.map(|entry| {
                    (
                        entry.id,
                        matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE),
                        !entry.flags.contains(Flags::INTENT_TO_ADD),
                    )
                }),
                working: Stamp::of(&root.join(path)),
            };
            // An ignored file or one that was never saved is not a change.
            if std::ptr::eq(file, &clean) && source.commit.is_none() && source.index.is_none() {
                continue;
            }
            let read = match self.known.remove(path) {
                Some(read) if read.source == source => read,
                _ if bytes >= MAX_BYTES => {
                    note = Some("The changes are too large to show every file".into());
                    Known::new(root, path, source, Err("The review is too large".into()))
                }
                _ => {
                    let texts = match &mut texts {
                        Some(texts) => texts,
                        None => texts.insert(Texts::new(&repo, &plain, &index)?),
                    };
                    let read = if sparse_parent(&index, path) {
                        Err("The file is below a sparse directory".into())
                    } else {
                        texts.read(root, path, &source)
                    };
                    Known::new(root, path, source, read)
                }
            };
            bytes += read.bytes;
            let entry = read.source.index.map(|(id, ..)| id.to_string());
            snapshot.entries.insert(read.commit.id.clone(), entry);
            snapshot.commit.push(read.commit.clone());
            if file.staged.is_none() || file.unstaged.is_some() {
                snapshot.index.push(read.index.clone());
            }
            known.insert(path.to_owned(), read);
        }
        self.known = known;
        snapshot.note = note;
        Ok(snapshot)
    }
}

/// The three texts of a file. Each is `None` when there is no such file.
struct FileTexts {
    commit: Option<Arc<str>>,
    index: Option<Arc<str>>,
    working: Option<Arc<str>>,
}

impl Known {
    /// Describes a file for each base from the `texts` that were read, or the
    /// reason why there are none.
    fn new(root: &Path, path: &Path, source: Source, texts: Result<FileTexts, String>) -> Self {
        let (texts, problem) = match texts {
            Ok(texts) => (texts, None),
            Err(problem) => {
                let none = FileTexts {
                    commit: None,
                    index: None,
                    working: None,
                };
                (none, Some(problem))
            }
        };
        let change = |had_file: bool| match source.unstaged {
            Some(Kind::Conflicted) => FileChange::Conflicted,
            _ if source.working.is_none() => FileChange::Deleted,
            _ if !had_file => FileChange::Added,
            _ => FileChange::Modified,
        };
        let file = |change, old_path, base: &Option<Arc<str>>, in_index| ReviewFile {
            id: navigation::file_id(path),
            path: path.display().to_string(),
            old_path,
            file: root.join(path),
            change,
            base: base.clone(),
            staged: texts.index.clone(),
            working: texts.working.clone(),
            changes: if problem.is_some() {
                Arc::from([])
            } else {
                let [old, new] = [base, &texts.working].map(|text| text.as_deref().unwrap_or(""));
                line_changes(old, new).into()
            },
            in_index,
            problem: problem.clone(),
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
        let length = |text: &Option<Arc<str>>| text.as_ref().map_or(0, |text| text.len());
        Self {
            bytes: length(&texts.commit) + length(&texts.index) + length(&texts.working),
            commit: Arc::new(commit),
            index: Arc::new(index),
            source,
        }
    }
}

/// Reads texts as Git would check them out, so that they compare with files
/// on disk. No external filter runs.
struct Texts<'a> {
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

    /// Reads the three texts of `path`, or tells why they cannot be shown.
    fn read(&mut self, root: &Path, path: &Path, source: &Source) -> Result<FileTexts, String> {
        let regular = source.commit.is_none_or(|(_, regular)| regular)
            && source.index.is_none_or(|(_, regular, _)| regular);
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
        })
    }

    fn blob(&mut self, id: ObjectId, path: &Path) -> Result<Arc<str>, String> {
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
fn working_text(path: &Path) -> Result<Option<Arc<str>>, String> {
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
        let keep = BTreeSet::from([PathBuf::from("same.txt"), PathBuf::from("gone.txt")]);
        let first = reader.read(&root, &snapshot(&root), &keep).unwrap();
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
        assert!(file(&first, "same.txt").changes.is_empty());
        assert_eq!(first.commit.len(), 6);

        write("lines.crlf", b"one\r\nfour\r\n");
        let second = reader.read(&root, &snapshot(&root), &keep).unwrap();
        let kept = |path| Arc::ptr_eq(&file(&first, path), &file(&second, path));
        assert!(kept("same.txt") && kept("data.raw") && !kept("lines.crlf"));
        let working = file(&second, "lines.crlf").working.clone();
        assert_eq!(working.as_deref(), Some("one\r\nfour\r\n"));
    }
}
