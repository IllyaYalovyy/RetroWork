//! Native Git writes, and the snapshots that guard those that lose work.

mod index_edit;

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

use gix::ObjectId;
use retrowork_host::{
    task::{self, CapturedBytes, ProcessSpec, TaskEvent, TaskOutcome},
    work::Cancellation,
};
use retrowork_platform::{Inbox, TextLine, Tone, here};

use super::{merge::Versions, repository::Kind, review::Stamp};

/// Shown when a file is no longer as the user saw it.
pub(super) const STALE: &str = "The file changed in the meantime. Look at it again and retry.";
/// Shown when a side is to be taken of a file that has no conflict any more.
pub(super) const RESOLVED: &str = "The file is resolved already. Unstage it to decide it again.";
const MAX_ANSWER: usize = 4 * 1024 * 1024;

/// A changed file and the side of the index that a write acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub(super) root: PathBuf,
    /// Relative to the root.
    pub(super) path: PathBuf,
    /// Whether the change is between the last commit and the index.
    pub(super) staged: bool,
    pub(super) kind: Kind,
    pub(super) renamed_from: Option<PathBuf>,
}

impl Target {
    pub(super) fn file(&self) -> PathBuf {
        self.root.join(&self.path)
    }

    /// The index entries it is about, two for a rename.
    pub(super) fn paths(&self) -> Vec<PathBuf> {
        (std::iter::once(&self.path).chain(&self.renamed_from))
            .cloned()
            .collect()
    }

    fn utf8_path(&self) -> Result<&str, String> {
        (self.path.to_str()).ok_or_else(|| "The path of this file is not UTF-8".into())
    }
}

/// Targets the selected worktree while retaining the user's Git configuration.
pub(super) fn git(root: &Path) -> ProcessSpec {
    let mut spec = ProcessSpec::new("git", root).args([
        "--no-pager",
        "--literal-pathspecs",
        "--git-dir=.git",
        "--work-tree=.",
    ]);
    spec.env_remove = [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_PREFIX",
        "GIT_QUARANTINE_PATH",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_SUPER_PREFIX",
        "GIT_NAMESPACE",
        "GIT_LITERAL_PATHSPECS",
        "GIT_GLOB_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    spec
}

/// Runs a bounded query on a worker. Git diagnostics are returned verbatim.
fn query(spec: ProcessSpec) -> Result<CapturedBytes, String> {
    capture(&spec, MAX_ANSWER)
}

fn query_index(spec: ProcessSpec) -> Result<CapturedBytes, String> {
    capture(&spec, super::index::MAX_INDEX_BYTES as usize)
}

fn capture(spec: &ProcessSpec, limit: usize) -> Result<CapturedBytes, String> {
    task::capture_bytes(
        &here(),
        spec,
        limit,
        Duration::from_secs(10),
        &Cancellation::default(),
    )
}

pub(super) fn checked(output: CapturedBytes) -> Result<Vec<u8>, String> {
    if output.outcome.succeeded() {
        return Ok(output.stdout);
    }
    let message = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout),
    );
    Err(if message.trim().is_empty() {
        format!("Git ended with {:?}", output.outcome)
    } else {
        message.trim_end().to_owned()
    })
}

/// Runs Git writes and notification hooks without imposing a query deadline.
#[derive(Clone, Default)]
pub(super) struct WriteTask {
    inbox: Option<Inbox>,
    cancellation: Cancellation,
}

impl WriteTask {
    pub(super) fn new(inbox: Inbox) -> Self {
        Self {
            inbox: Some(inbox),
            ..Self::default()
        }
    }

    pub(super) fn cancel(&self) {
        self.cancellation.cancel();
    }

    fn check_cancelled(&self) -> Result<(), String> {
        if self.cancellation.is_cancelled() {
            return Err("Git write cancelled".into());
        }
        Ok(())
    }

    fn run(&self, mut spec: ProcessSpec, cancellable: bool) -> Result<TaskOutcome, String> {
        if cancellable {
            self.check_cancelled()?;
        }
        spec.merge_output = true;
        let (send, finished) = mpsc::channel();
        let inbox = self.inbox.clone();
        let task = task::spawn(&here(), &spec, move |event| match event {
            TaskEvent::Output(batch) => {
                if let Some(inbox) = &inbox {
                    let _ = inbox.post_blocking(Box::new(move |cx| {
                        let lines = batch
                            .lines
                            .iter()
                            .map(|line| TextLine::output(line, Tone::Normal));
                        cx.shell.output().extend(lines);
                    }));
                }
            }
            TaskEvent::Finished { outcome, .. } => {
                let _ = send.send(outcome);
            }
        })?;
        loop {
            match finished.recv_timeout(Duration::from_millis(20)) {
                Ok(outcome) => return Ok(outcome),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if cancellable && self.cancellation.is_cancelled() {
                        task.cancel();
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("Git task ended without reporting an outcome".into());
                }
            }
        }
    }

    fn write(&self, spec: ProcessSpec) -> Result<(), String> {
        let outcome = self.run(spec, true)?;
        if outcome.succeeded() {
            Ok(())
        } else {
            Err(format!("Git write failed ({outcome:?}). See Output."))
        }
    }
}

/// Stages the file of `target`, or takes it out of the index if it is staged.
pub(super) fn file(task: &WriteTask, target: &Target) -> Result<(), String> {
    files(task, &target.root, &target.paths(), !target.staged)
}

/// Makes the index entries of `paths`, which are relative to `root`, as the
/// files on disk if `stage` says so, and else as in the last commit.
pub(super) fn files(
    task: &WriteTask,
    root: &Path,
    paths: &[PathBuf],
    stage: bool,
) -> Result<(), String> {
    index_edit::edit(task, root, paths, |base| {
        set_entries(task, base, root, paths, stage)
    })
}

/// Does the same in the index of `base`. Git gets an exact, NUL-delimited path
/// list, including paths that are not UTF-8.
fn set_entries(
    task: &WriteTask,
    base: &ProcessSpec,
    root: &Path,
    paths: &[PathBuf],
    stage: bool,
) -> Result<(), String> {
    let mut list = Vec::new();
    for path in paths {
        if stage {
            reject_directory(&root.join(path))?;
        }
        list.extend_from_slice(path.as_os_str().as_encoded_bytes());
        list.push(0);
    }
    let input = input_file(&list)?;
    let args = if stage {
        ["add", "--all"]
    } else {
        ["reset", "--quiet"]
    };
    task.write(base.clone().args(args).args([
        "--pathspec-file-nul",
        &format!("--pathspec-from-file={}", input.path().display()),
    ]))
}

/// The mode and the id of what Git has of a file.
type Entry = (String, String);

/// A file at one moment: what Git has of it, and which state of it is on disk.
/// A write that loses work goes ahead only while this is as the user saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Found {
    committed: Option<Entry>,
    /// The staged version, and then those of a conflict: what both sides started
    /// from, ours and theirs.
    index: [Option<Entry>; 4],
    disk: Option<Stamp>,
}

impl Found {
    /// Performs repository I/O.
    pub(super) fn read(target: &Target) -> Result<Self, String> {
        let committed = || -> gix::Result<Option<Entry>> {
            let repo = gix::open(&target.root)?;
            let tree = repo.find_tree(repo.head_tree_id_or_empty()?.detach())?;
            let entry = tree.lookup_entry_by_path(&target.path)?;
            Ok(entry.map(|entry| {
                let mode = entry.mode().kind().as_octal_str().to_string();
                (mode, entry.object_id().to_string())
            }))
        };
        Ok(Self {
            committed: committed().map_err(|error| error.to_string())?,
            index: entries(&git(&target.root), target)?,
            disk: Stamp::of(&target.file()),
        })
    }

    /// Whether there is a file on disk.
    pub(super) fn is_on_disk(&self) -> bool {
        self.disk.is_some()
    }

    /// Whether the file has a conflict that is not decided.
    pub(super) fn is_unmerged(&self) -> bool {
        self.index[1..].iter().any(Option::is_some)
    }

    /// What one side of a conflict has: `theirs` or the one that is checked out. That
    /// may be no file. Fails when the conflict is decided, because the index then has
    /// the decision and no sides.
    fn side(&self, theirs: bool) -> Result<Option<&Entry>, String> {
        if !self.is_unmerged() {
            return Err(RESOLVED.into());
        }
        Ok(self.index[2 + usize::from(theirs)].as_ref())
    }

    /// Whether that side has the file.
    pub(super) fn side_has_file(&self, theirs: bool) -> Result<bool, String> {
        self.side(theirs).map(|side| side.is_some())
    }

    /// Whether something is staged that the last commit does not have.
    pub(super) fn has_staged_work(&self) -> bool {
        self.index[0].is_some() && self.index[0] != self.committed
    }

    /// Whether the file goes back to a version that Git has when its changes are
    /// discarded: to the last commit if `staged` says so, or else to the index.
    pub(super) fn has_older(&self, staged: bool) -> bool {
        let older = if staged {
            &self.committed
        } else {
            &self.index[0]
        };
        older.is_some()
    }

    fn check(&self, target: &Target) -> Result<(), String> {
        if Self::read(target)? == *self {
            Ok(())
        } else {
            Err(STALE.into())
        }
    }
}

/// The index entries of the file, by their stage.
fn entries(base: &ProcessSpec, target: &Target) -> Result<[Option<Entry>; 4], String> {
    let list = base.clone().args(["ls-files", "--stage", "-z", "--"]);
    let output = checked(query(list.args([target.utf8_path()?]))?)?;
    let mut entries = <[Option<Entry>; 4]>::default();
    for (record, _) in index_edit::records(&output).filter(|(_, path)| *path == target.path) {
        let mut fields = record.split(|byte| matches!(byte, b' ' | b'\t'));
        let (Some(mode), Some(id), Some([stage @ b'0'..=b'3'])) =
            (fields.next(), fields.next(), fields.next())
        else {
            return Err("Git listed an index entry that cannot be read".into());
        };
        let text = |field| String::from_utf8_lossy(field).into_owned();
        entries[usize::from(stage - b'0')] = Some((text(mode), text(id)));
    }
    Ok(entries)
}

/// The id of the file's index entry, if it has one.
pub(super) fn entry_id(target: &Target) -> Result<Option<String>, String> {
    let [staged, ..] = entries(&git(&target.root), target)?;
    Ok(staged.map(|(_, id)| id))
}

/// Makes `text` the content of the file in the index and returns the id of
/// the new entry. The text passes the filters that `git add` applies. The
/// file keeps its mode. Fails when the entry is not the one with the id
/// `expected`, which the text was made from.
pub(super) fn stage_text(
    task: &WriteTask,
    target: &Target,
    expected: Option<&str>,
    text: &str,
) -> Result<String, String> {
    reject_directory(&target.file())?;
    let path = target.utf8_path()?;
    let input = input_file(text.as_bytes())?;
    let mut id = String::new();
    index_edit::edit(task, &target.root, &target.paths(), |base| {
        let [current, ..] = entries(base, target)?;
        if current.as_ref().map(|(_, id)| id.as_str()) != expected {
            return Err(STALE.into());
        }
        let mode = current.map_or_else(|| new_mode(target).to_owned(), |(mode, _)| mode);
        let hash = base
            .clone()
            .args(["hash-object", "-w", "--path", path, "--"]);
        let output = checked(query(hash.args([&*input.path().to_string_lossy()]))?)?;
        id = String::from_utf8_lossy(&output).trim().to_owned();
        let entry = format!("{mode},{id},{path}");
        task.write(
            base.clone()
                .args(["update-index", "--add", "--cacheinfo", &entry]),
        )
    })?;
    Ok(id)
}

/// The mode that Git gives a file that is new in the index.
fn new_mode(target: &Target) -> &'static str {
    use std::os::unix::fs::PermissionsExt as _;
    let executable = (target.root.join(&target.path).metadata())
        .is_ok_and(|metadata| metadata.permissions().mode() & 0o100 != 0);
    if executable { "100755" } else { "100644" }
}

/// Writes the version of a file that is gone from disk which the index of `base` has.
fn restore(base: &ProcessSpec, target: &Target) -> Result<(), String> {
    let spec = (base.clone()).args(["checkout-index", "--", target.utf8_path()?]);
    checked(query(spec)?).map(drop)
}

/// Brings a file that is gone from disk back as it is staged. One that is not in the
/// index comes back from the last commit if `staged` says that its deletion is to be
/// undone there, too.
pub(super) fn bring_back(
    task: &WriteTask,
    target: &Target,
    staged: bool,
    found: &Found,
) -> Result<(), String> {
    if found.index[0].is_some() {
        return restore(&git(&target.root), target);
    }
    if !staged || found.committed.is_none() {
        return Err(STALE.into());
    }
    index_edit::edit(task, &target.root, &target.paths(), |base| {
        set_entries(task, base, &target.root, &target.paths(), false)?;
        restore(base, target)
    })
}

/// Makes a file on disk what the index has, or with `staged` what the last commit has,
/// in the index as well. A file that is not there is deleted. Fails without a change
/// when the file is no longer as it was `found`.
pub(super) fn discard(
    task: &WriteTask,
    target: &Target,
    staged: bool,
    found: &Found,
) -> Result<(), String> {
    let has_file = found.has_older(staged);
    if staged && found.index[0] != found.committed {
        return index_edit::edit(task, &target.root, &target.paths(), |base| {
            found.check(target)?;
            set_entries(task, base, &target.root, &target.paths(), false)?;
            write_out(base, target, has_file)
        });
    }
    found.check(target)?;
    write_out(&git(&target.root), target, has_file)
}

/// Makes the file on disk what the index of `base` has, or deletes it if that has no
/// such file. The file stays as it is if Git cannot write the other one.
fn write_out(base: &ProcessSpec, target: &Target, has_file: bool) -> Result<(), String> {
    let file = target.file();
    reject_directory(&file)?;
    let is_on_disk = file.symlink_metadata().is_ok();
    if !has_file {
        if is_on_disk {
            fs::remove_file(&file).map_err(|error| format!("Cannot delete the file: {error}"))?;
        }
        // Git has no empty folders.
        let folders = target.path.ancestors().skip(1);
        for folder in folders.take_while(|folder| !folder.as_os_str().is_empty()) {
            if fs::remove_dir(target.root.join(folder)).is_err() {
                break;
            }
        }
        return Ok(());
    }
    if !is_on_disk {
        return restore(base, target);
    }
    let failed = |error: std::io::Error| format!("Cannot replace the file: {error}");
    // Beside the file, because a rename cannot reach another file system.
    let written = tempfile::Builder::new()
        .prefix(".retrowork-")
        .tempdir_in(file.parent().expect("a file is in a folder"))
        .map_err(failed)?;
    let folder = (written.path().to_str()).ok_or("The path of this file is not UTF-8")?;
    let prefix = format!("--prefix={folder}/");
    let write = (base.clone()).args(["checkout-index", &prefix, "--", target.utf8_path()?]);
    checked(query(write)?)?;
    fs::rename(written.path().join(&target.path), &file).map_err(failed)
}

/// The versions that the index has of the files that Git could not merge, and those
/// that it remembers of the ones that the user decided since. One reading gives both,
/// so that a file is among them while it is being decided.
pub(super) fn versions(root: &Path) -> Result<[BTreeMap<PathBuf, Versions>; 2], String> {
    list_versions(git(root).args(["ls-files", "-t", "--unmerged", "--resolve-undo", "-z"]))
}

/// Reads such a listing, in which a letter in front tells the two apart.
fn list_versions(list: ProcessSpec) -> Result<[BTreeMap<PathBuf, Versions>; 2], String> {
    let output = checked(query_index(list)?)?;
    let mut files = <[BTreeMap<PathBuf, Versions>; 2]>::default();
    for (record, path) in index_edit::records(&output) {
        let mut fields = record.split(|byte| matches!(byte, b' ' | b'\t'));
        let (Some(kind), Some(mode), Some(id), Some([stage @ b'1'..=b'3'])) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if let Ok(id) = ObjectId::from_hex(id) {
            let files = &mut files[usize::from(kind == b"U")];
            let versions = files.entry(path.to_owned()).or_default();
            versions[usize::from(stage - b'1')] = Some((id, mode.starts_with(b"100")));
        }
    }
    Ok(files)
}

/// The versions of the file of `target`, which must be one that Git could not merge.
fn unmerged(target: &Target) -> Result<Versions, String> {
    let list = git(&target.root).args(["ls-files", "-t", "--unmerged", "-z", "--"]);
    let [mut files, _] = list_versions(list.args([target.utf8_path()?]))?;
    files.remove(&target.path).ok_or_else(|| STALE.into())
}

/// Whether the file of `target` is still one of the versions that a merge had of
/// it, or gone, so that nobody loses work when it changes.
pub(super) fn is_as_merged(target: &Target) -> Result<bool, String> {
    let file = target.file();
    if file.symlink_metadata().is_err() {
        return Ok(true);
    }
    let versions = unmerged(target)?;
    let hash = git(&target.root).args(["hash-object", "--", target.utf8_path()?]);
    let id = checked(query(hash)?)?;
    let id = ObjectId::from_hex(id.trim_ascii()).map_err(|error| error.to_string())?;
    Ok((versions.iter().flatten()).any(|(version, _)| *version == id))
}

/// Makes a file that Git could not merge what one side has, also in the index:
/// `theirs` or the one that is checked out. That may be no file at all. Fails without
/// a change when the file or a side of it is no longer as it was `found`.
pub(super) fn settle(
    task: &WriteTask,
    target: &Target,
    theirs: bool,
    found: &Found,
) -> Result<(), String> {
    index_edit::edit(task, &target.root, &target.paths(), |base| {
        found.check(target)?;
        let side = found.side(theirs)?;
        let update = base.clone().args(["update-index"]);
        let path = target.utf8_path()?;
        task.write(match side {
            Some((mode, id)) => update.args(["--cacheinfo", &format!("{mode},{id},{path}")]),
            None => update.args(["--force-remove", "--", path]),
        })?;
        write_out(base, target, side.is_some())
    })
}

/// Writes a version that the index has of a file that Git could not merge: the one
/// at this position of its [`Versions`].
fn write_version(target: &Target, position: usize) -> Result<(), String> {
    reject_directory(&target.file())?;
    let stage = format!("--stage={}", position + 1);
    let write = git(&target.root).args(["checkout-index", "--force", &stage, "--"]);
    checked(query(write.args([target.utf8_path()?]))?).map(drop)
}

/// Takes back that the files `paths` are resolved. They stay as they are on disk,
/// and those that were deleted for it return.
pub(super) fn unresolve(task: &WriteTask, root: &Path, paths: &[PathBuf]) -> Result<(), String> {
    let mut targets = Vec::new();
    for path in paths {
        targets.push(Target {
            root: root.to_owned(),
            path: path.clone(),
            staged: true,
            kind: Kind::Conflicted,
            renamed_from: None,
        });
    }
    let names = targets.iter().map(Target::utf8_path);
    let names = names.collect::<Result<Vec<_>, _>>()?;
    index_edit::edit(task, root, paths, |base| {
        let undo = base.clone().args(["update-index", "--unresolve"]);
        task.write(undo.args(names))
    })?;
    for target in &targets {
        if target.file().symlink_metadata().is_ok() {
            continue;
        }
        let versions = unmerged(target)?;
        match [1, 2].map(|side| versions[side].is_some()) {
            [true, true] => {
                let merge = git(root).args(["checkout", "--merge", "--", target.utf8_path()?]);
                checked(query(merge)?)?;
            }
            [true, false] => write_version(target, 1)?,
            [false, true] => write_version(target, 2)?,
            [false, false] => {}
        }
    }
    Ok(())
}

/// A directory pathspec could act on unrelated children if a file was replaced.
pub(super) fn reject_directory(file: &Path) -> Result<(), String> {
    if (file.symlink_metadata()).is_ok_and(|meta| meta.is_dir()) {
        return Err("The selected path is a directory or submodule".into());
    }
    Ok(())
}

/// Keeps input alive until the child exits and removes it when dropped.
pub(super) fn input_file(bytes: &[u8]) -> Result<tempfile::NamedTempFile, String> {
    let mut input = tempfile::NamedTempFile::new().map_err(|err| err.to_string())?;
    input.write_all(bytes).map_err(|err| err.to_string())?;
    Ok(input)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::git::repository::tests::{git as fixture_git, init, stopped_git};

    fn file(target: &Target) -> Result<(), String> {
        super::file(&WriteTask::default(), target)
    }

    fn run(root: &Path, args: &[&str]) -> Vec<u8> {
        let mut spec = git(root).args(args.iter().copied());
        spec.env
            .insert("GIT_CONFIG_GLOBAL".into(), "/dev/null".into());
        spec.env.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
        checked(query(spec).unwrap()).unwrap()
    }

    fn target(root: &Path, staged: bool, kind: Kind) -> Target {
        Target {
            root: root.to_owned(),
            path: "source.txt".into(),
            staged,
            kind,
            renamed_from: None,
        }
    }

    #[test]
    fn a_staged_text_replaces_only_the_entry_it_was_made_from() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("source.txt");
        init(root);
        fs::write(root.join(".gitattributes"), "*.txt text eol=crlf\n").unwrap();
        fs::write(&path, "new\r\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        let task = WriteTask::default();
        let change = target(root, false, Kind::Untracked);
        assert_eq!(entry_id(&change).unwrap(), None);
        let first = stage_text(&task, &change, None, "first\r\n").unwrap();
        assert_eq!(entry_id(&change).unwrap().as_ref(), Some(&first));
        assert_eq!(run(root, &["show", ":source.txt"]), b"first\n");
        let listed = run(root, &["ls-files", "--stage"]);
        assert!(listed.starts_with(b"100755 "), "the file is executable");
        assert_eq!(
            fs::read(&path).unwrap(),
            b"new\r\n",
            "the disk is as it was"
        );

        let stale = stage_text(&task, &change, None, "second\r\n");
        assert_eq!(stale.unwrap_err(), STALE);
        let lock = root.join(".git/index.lock");
        fs::write(&lock, b"held by another writer").unwrap();
        let locked = stage_text(&task, &change, Some(&first), "second\r\n");
        assert!(locked.unwrap_err().contains("index.lock"));
        assert_eq!(run(root, &["show", ":source.txt"]), b"first\n");
        fs::remove_file(&lock).unwrap();
        stage_text(&task, &change, Some(&first), "second\r\n").unwrap();
        assert_eq!(run(root, &["show", ":source.txt"]), b"second\n");
        assert!(!lock.exists());

        fs::remove_file(&path).unwrap();
        restore(&git(root), &change).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second\r\n");
        fs::write(&path, "typed\r\n").unwrap();
        assert!(
            restore(&git(root), &change).is_err(),
            "a file is never overwritten"
        );
        assert_eq!(fs::read(&path).unwrap(), b"typed\r\n");
    }

    #[test]
    fn a_file_that_git_could_not_merge_is_decided_and_undecided_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let commit = |subject: &str, text: &str, gone: Option<&str>| {
            fs::write(root.join("source.txt"), text).unwrap();
            match gone {
                Some(text) => fs::write(root.join("gone.txt"), text).unwrap(),
                None => fs::remove_file(root.join("gone.txt")).unwrap(),
            }
            fixture_git(root, &["add", "--all"]);
            fixture_git(root, &["commit", "-m", subject]);
        };
        init(root);
        commit("Base", "base\n", Some("base\n"));
        fixture_git(root, &["switch", "-c", "topic"]);
        commit("Theirs", "theirs\n", None);
        fixture_git(root, &["switch", "main"]);
        commit("Ours", "ours\n", Some("ours\n"));
        stopped_git(root, &["merge", "topic"]);
        let conflicts = fs::read_to_string(root.join("source.txt")).unwrap();
        assert!(conflicts.starts_with("<<<<<<< HEAD\nours\n"));

        let task = WriteTask::default();
        let text = target(root, false, Kind::Conflicted);
        let gone = Target {
            path: "gone.txt".into(),
            ..text.clone()
        };
        let settle =
            |target: &Target, theirs| settle(&task, target, theirs, &Found::read(target).unwrap());
        let count = || versions(root).unwrap().map(|files| files.len());
        let shown = |target: &Target| fs::read_to_string(target.file()).ok();
        assert_eq!(count(), [2, 0]);
        assert!(is_as_merged(&gone).unwrap());
        fs::write(gone.file(), "edited\n").unwrap();
        assert!(!is_as_merged(&gone).unwrap(), "the edit would be lost");

        settle(&text, true).unwrap();
        settle(&gone, true).unwrap();
        assert_eq!(settle(&text, true).unwrap_err(), RESOLVED);
        assert_eq!(count(), [0, 2]);
        assert_eq!(shown(&text).as_deref(), Some("theirs\n"));
        assert_eq!(shown(&gone), None);

        let paths = [text.path.clone(), gone.path.clone()];
        unresolve(&task, root, &paths).unwrap();
        assert_eq!(count(), [2, 0]);
        assert_eq!(shown(&text).as_deref(), Some("theirs\n"), "it stays");
        assert_eq!(shown(&gone).as_deref(), Some("ours\n"), "it returns");
        settle(&text, false).unwrap();
        settle(&gone, false).unwrap();
        assert_eq!(shown(&text).as_deref(), Some("ours\n"));
        assert_eq!(run(root, &["status", "--porcelain"]), b"");

        fs::remove_file(text.file()).unwrap();
        unresolve(&task, root, &paths).unwrap();
        let again = shown(&text).unwrap();
        assert!(again.contains("ours\n=======\ntheirs\n"), "{again}");
    }

    #[test]
    fn path_collisions_preserve_unselected_index_entries_in_both_directions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let parent = root.join("p");
        init(root);
        fs::write(&parent, "parent\n").unwrap();
        fixture_git(root, &["add", "."]);
        fixture_git(root, &["commit", "-m", "File"]);

        fs::remove_file(&parent).unwrap();
        fs::create_dir(&parent).unwrap();
        fs::write(parent.join("a"), "").unwrap();
        fs::write(parent.join("b"), "").unwrap();
        let mut row = target(root, false, Kind::Untracked);
        row.path = "p/a".into();
        let parent_index = run(root, &["ls-files", "--stage", "-z"]);
        assert!(file(&row).is_err());
        assert_eq!(run(root, &["ls-files", "--stage", "-z"]), parent_index);

        fixture_git(root, &["add", "-A"]);
        let children = run(root, &["ls-files", "--stage", "-z"]);
        row.staged = true;
        row.kind = Kind::Deleted;
        row.path = "p".into();
        assert!(file(&row).is_err());
        assert!(stage_text(&WriteTask::default(), &row, None, "text\n").is_err());
        assert_eq!(run(root, &["ls-files", "--stage", "-z"]), children);

        fixture_git(root, &["commit", "-m", "Directory"]);
        fs::remove_dir_all(&parent).unwrap();
        fs::write(&parent, "parent\n").unwrap();
        fixture_git(root, &["add", "-A"]);
        let parent_index = run(root, &["ls-files", "--stage", "-z"]);
        row.path = "p/a".into();
        assert!(file(&row).is_err());
        assert_eq!(run(root, &["ls-files", "--stage", "-z"]), parent_index);
    }

    #[test]
    fn a_recorder_failure_keeps_the_original_index_and_allows_retry() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init(root);
        let path = root.join("source.txt");
        fs::write(&path, "base\n").unwrap();
        fixture_git(root, &["add", "."]);
        fs::write(&path, "updated\n").unwrap();
        let change = target(root, false, Kind::Modified);
        let task = WriteTask::default();
        let error = index_edit::edit(&task, root, &["source.txt".into()], |base| {
            let mut broken = base.clone().args(["add", "source.txt"]);
            broken.env.insert(
                "RETROWORK_INDEX_HOOK_ARGUMENTS".into(),
                root.to_str().unwrap().into(),
            );
            task.write(broken)
        })
        .unwrap_err();
        assert!(error.contains("without recording"));
        assert_eq!(run(root, &["show", ":source.txt"]), b"base\n");
        assert!(!root.join(".git/index.lock").exists());
        file(&change).unwrap();
        assert_eq!(run(root, &["show", ":source.txt"]), b"updated\n");
    }

    #[test]
    fn cancelling_a_clean_filter_releases_the_index_for_retry() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init(root);
        let path = root.join("source.txt");
        fs::write(&path, "base\n").unwrap();
        fixture_git(root, &["add", "."]);
        fs::write(&path, "updated\n").unwrap();
        fs::write(root.join(".gitattributes"), "source.txt filter=slow\n").unwrap();
        fixture_git(
            root,
            &[
                "config",
                "filter.slow.clean",
                "touch .git/filter-started; sleep 30; cat",
            ],
        );
        fixture_git(root, &["config", "filter.slow.required", "true"]);
        let change = target(root, false, Kind::Modified);
        let task = WriteTask::default();
        std::thread::scope(|scope| {
            let work = scope.spawn(|| super::file(&task, &change));
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !root.join(".git/filter-started").is_file()
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            task.cancel();
            assert!(root.join(".git/filter-started").is_file());
            assert!(
                work.join()
                    .unwrap()
                    .unwrap_err()
                    .to_lowercase()
                    .contains("cancel")
            );
        });
        assert_eq!(run(root, &["show", ":source.txt"]), b"base\n");
        assert!(!root.join(".git/index.lock").exists());
        fixture_git(root, &["config", "filter.slow.clean", "cat"]);
        file(&change).unwrap();
        assert_eq!(run(root, &["show", ":source.txt"]), b"updated\n");
    }

    #[test]
    fn stage_file_waits_for_a_filter_longer_than_the_query_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init(root);
        fs::write(root.join("source.txt"), "base\n").unwrap();
        fixture_git(root, &["add", "."]);
        fs::write(root.join("source.txt"), "filtered\n").unwrap();
        fs::write(root.join(".gitattributes"), "source.txt filter=slow\n").unwrap();
        fixture_git(root, &["config", "filter.slow.clean", "sleep 11; cat"]);
        fixture_git(root, &["config", "filter.slow.required", "true"]);
        file(&target(root, false, Kind::Modified)).unwrap();
        assert_eq!(run(root, &["show", ":source.txt"]), b"filtered\n");
    }

    #[test]
    fn symlinked_index_refuses_mutation_and_keeps_the_native_lock_target() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init(root);
        fs::write(root.join("source.txt"), "base\n").unwrap();
        fixture_git(root, &["add", "."]);
        let index = root.join(".git/index");
        let referent = root.join(".git/real-index");
        fs::rename(&index, &referent).unwrap();
        std::os::unix::fs::symlink("real-index", &index).unwrap();
        fs::write(root.join(".git/real-index.lock"), "another writer").unwrap();
        fs::write(root.join("source.txt"), "changed\n").unwrap();
        let change = target(root, false, Kind::Modified);
        let before = fs::read(&referent).unwrap();
        assert!(file(&change).unwrap_err().contains("symlinked"));
        assert!(index.symlink_metadata().unwrap().is_symlink());
        assert_eq!(fs::read(referent).unwrap(), before);
        assert!(!root.join(".git/index.lock").exists());
    }

    #[test]
    fn post_index_change_hook_reads_the_published_worktree_index() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init(root);
        fixture_git(root, &["config", "core.hooksPath", ".git/hooks"]);
        fs::write(root.join("source.txt"), "base\n").unwrap();
        fixture_git(root, &["add", "."]);
        let hook = root.join(".git/hooks/post-index-change");
        fs::write(&hook, "#!/bin/sh\ntest ! -e .git/index.lock || exit 42\nunset GIT_INDEX_FILE\ngit show :source.txt > .git/hook-observed\nprintf '%s %s' \"$1\" \"$2\" > .git/hook-args\n").unwrap();
        fs::set_permissions(hook, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(root.join("source.txt"), "changed\n").unwrap();
        file(&target(root, false, Kind::Modified)).unwrap();
        assert_eq!(
            fs::read(root.join(".git/hook-observed")).unwrap(),
            b"changed\n"
        );
        assert_eq!(fs::read(root.join(".git/hook-args")).unwrap(), b"0 0");
    }

    #[test]
    fn a_link_in_place_of_a_file_is_discarded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init(root);
        let path = root.join("source.txt");
        fs::write(&path, "base\n").unwrap();
        fixture_git(root, &["add", "."]);
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("does-not-exist", &path).unwrap();
        let change = target(root, false, Kind::Modified);
        let found = Found::read(&change).unwrap();
        discard(&WriteTask::default(), &change, false, &found).unwrap();
        assert!(path.symlink_metadata().unwrap().is_file());
        assert_eq!(fs::read(path).unwrap(), b"base\n");
        assert_eq!(run(root, &["show", ":source.txt"]), b"base\n");
    }

    #[test]
    fn a_new_file_is_deleted_with_its_folder_unless_git_has_it_by_now() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init(root);
        let new = Target {
            path: "a/b/new.bin".into(),
            ..target(root, false, Kind::Untracked)
        };
        let path = new.file();
        let task = WriteTask::default();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"new\0\xff").unwrap();
        let untracked = Found::read(&new).unwrap();
        file(&new).unwrap();
        let stale = discard(&task, &new, true, &untracked);
        assert_eq!(stale.unwrap_err(), STALE);
        assert_eq!(fs::read(&path).unwrap(), b"new\0\xff");
        let staged = Found::read(&new).unwrap();
        discard(&task, &new, true, &staged).unwrap();
        assert!(!root.join("a").exists());
        assert_eq!(run(root, &["ls-files"]), b"");
    }
}
