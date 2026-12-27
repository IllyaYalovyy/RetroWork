//! Native Git writes, and the patches that guard those that lose work.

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
use retrowork_platform::{
    Inbox, Tone,
    task::{self, Cancellation, CapturedBytes, ProcessSpec, TaskEvent, TaskOutcome},
};

use super::{merge::Versions, repository::Kind};

/// Shown when a file is no longer as the user saw it.
pub(super) const STALE: &str = "The file changed in the meantime. Look at it again and retry.";
const MAX_PATCH: usize = 4 * 1024 * 1024;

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
    capture(&spec, MAX_PATCH)
}

fn query_index(spec: ProcessSpec) -> Result<CapturedBytes, String> {
    capture(&spec, super::index::MAX_INDEX_BYTES as usize)
}

fn capture(spec: &ProcessSpec, limit: usize) -> Result<CapturedBytes, String> {
    task::capture_bytes(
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
        let task = task::spawn(&spec, move |event| match event {
            TaskEvent::Output(batch) => {
                if let Some(inbox) = &inbox {
                    let _ = inbox.post_blocking(Box::new(move |cx| {
                        let lines = batch.lines.iter().map(|line| line.shown(Tone::Normal));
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
/// files on disk if `stage` says so, and else as in the last commit. Git gets
/// an exact, NUL-delimited path list, including paths that are not UTF-8.
pub(super) fn files(
    task: &WriteTask,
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
    index_edit::edit(task, root, paths, |base| {
        let args = if stage {
            ["add", "--all"]
        } else {
            ["reset", "--quiet"]
        };
        task.write(base.clone().args(args).args([
            "--pathspec-file-nul",
            &format!("--pathspec-from-file={}", input.path().display()),
        ]))
    })
}

/// The mode and the id of the file's index entry, unless it has none or is in
/// conflict.
fn entry(base: &ProcessSpec, target: &Target) -> Result<Option<(String, String)>, String> {
    let list = base.clone().args(["ls-files", "--stage", "-z", "--"]);
    let output = checked(query(list.args([target.utf8_path()?]))?)?;
    let entry = index_edit::records(&output)
        .find(|(_, path)| *path == target.path)
        .and_then(|(record, _)| {
            let mut fields = std::str::from_utf8(record).ok()?.split(['\t', ' ']);
            let (mode, id, stage) = (fields.next()?, fields.next()?, fields.next()?);
            (stage == "0").then(|| (mode.to_owned(), id.to_owned()))
        });
    Ok(entry)
}

/// The id of the file's index entry, if it has one.
pub(super) fn entry_id(target: &Target) -> Result<Option<String>, String> {
    Ok(entry(&git(&target.root), target)?.map(|(_, id)| id))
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
        let current = entry(base, target)?;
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

/// Writes the staged version of a file that is gone from disk.
pub(super) fn restore(target: &Target) -> Result<(), String> {
    let spec = git(&target.root).args(["checkout-index", "--", target.utf8_path()?]);
    checked(query(spec)?).map(drop)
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
/// `theirs` or the one that is checked out. That may be no file at all.
pub(super) fn settle(task: &WriteTask, target: &Target, theirs: bool) -> Result<(), String> {
    let side = 1 + usize::from(theirs);
    if unmerged(target)?[side].is_some() {
        write_version(target, side)?;
    } else {
        reject_directory(&target.file())?;
        match fs::remove_file(target.file()) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("Cannot delete the file: {error}"));
            }
            _ => {}
        }
    }
    files(task, &target.root, &target.paths(), true)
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

/// Reads the patch of one file. It carries Git's own blob IDs and file header.
/// With `staged` it holds what is in the index already as well. A file of the
/// kind `Untracked` must be new still: not in the index, or with `staged` not
/// in the last commit.
pub(super) fn diff(target: &Target, staged: bool) -> Result<Vec<u8>, String> {
    let mut base = git(&target.root);
    let path = target.utf8_path()?;
    // Literal pathspecs still match descendants. A second pathspec excludes
    // the directory so this patch can only describe the selected file.
    base.args.retain(|arg| arg != "--literal-pathspecs");
    let mut known = base.clone();
    if staged {
        known = known.args(["diff", "--cached", "--name-only"]);
        known = known.args(["--no-renames", "--diff-filter=A"]);
    } else {
        known = known.args(["ls-files"]);
    }
    let known = known.args(["--", &format!(":(top,literal){path}")]);
    let mut spec = base.args([
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--no-relative",
        "--submodule=short",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--binary",
        "--full-index",
        "--diff-algorithm=histogram",
        "--no-indent-heuristic",
        "--output-indicator-new=+",
        "--output-indicator-old=-",
        "--output-indicator-context= ",
    ]);
    let untracked = !target.staged && target.kind == Kind::Untracked;
    if untracked {
        reject_directory(&target.file())?;
        if checked(query(known)?)?.is_empty() == staged {
            return Err(STALE.into());
        }
        // --no-index accepts filesystem paths rather than Git pathspecs.
        spec.args.extend([
            "--no-index".into(),
            "--".into(),
            "/dev/null".into(),
            path.into(),
        ]);
    } else {
        if target.staged {
            spec.args.push("--cached".into());
        } else if staged {
            spec.args.push("HEAD".into());
        }
        spec.args.extend([
            "--".into(),
            format!(":(top,literal){path}"),
            format!(":(top,exclude,literal){path}/"),
        ]);
    }
    let output = query(spec)?;
    let patch = if untracked
        && output.outcome == task::TaskOutcome::Exited(1)
        && output.stderr.is_empty()
    {
        output.stdout
    } else {
        checked(output)?
    };
    let lines = patch.split(|byte| *byte == b'\n');
    let mut headers = lines
        .clone()
        .filter(|line| line.starts_with(b"diff --git "));
    let first = headers.next();
    if let Some(second) = headers.next()
        && (Some(second) != first
            || headers.next().is_some()
            || !lines
                .clone()
                .any(|line| line.starts_with(b"deleted file mode "))
            || !lines
                .clone()
                .any(|line| line.starts_with(b"new file mode ")))
    {
        return Err(STALE.into());
    }
    Ok(patch)
}

/// Undoes `patch` on disk. Git first checks that the file is as the patch left
/// it, and changes nothing otherwise.
pub(super) fn undo(target: &Target, patch: &[u8]) -> Result<(), String> {
    if !patch.starts_with(b"diff --git ") {
        return Err(STALE.into());
    }
    let input = input_file(patch)?;
    let spec = git(&target.root).args([
        "-c",
        "apply.ignoreWhitespace=no",
        "apply",
        "--whitespace=nowarn",
        "--reverse",
        "--",
        &input.path().to_string_lossy(),
    ]);
    checked(query(spec)?).map(drop)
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
        restore(&change).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second\r\n");
        fs::write(&path, "typed\r\n").unwrap();
        assert!(restore(&change).is_err(), "a file is never overwritten");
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
        let count = || versions(root).unwrap().map(|files| files.len());
        let shown = |target: &Target| fs::read_to_string(target.file()).ok();
        assert_eq!(count(), [2, 0]);
        assert!(is_as_merged(&gone).unwrap());
        fs::write(gone.file(), "edited\n").unwrap();
        assert!(!is_as_merged(&gone).unwrap(), "the edit would be lost");

        settle(&task, &text, true).unwrap();
        settle(&task, &gone, true).unwrap();
        assert_eq!(count(), [0, 2]);
        assert_eq!(shown(&text).as_deref(), Some("theirs\n"));
        assert_eq!(shown(&gone), None);
        assert!(settle(&task, &text, true).is_err(), "it is decided");

        let paths = [text.path.clone(), gone.path.clone()];
        unresolve(&task, root, &paths).unwrap();
        assert_eq!(count(), [2, 0]);
        assert_eq!(shown(&text).as_deref(), Some("theirs\n"), "it stays");
        assert_eq!(shown(&gone).as_deref(), Some("ours\n"), "it returns");
        settle(&task, &text, false).unwrap();
        settle(&task, &gone, false).unwrap();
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
        let patch = diff(&row, false).unwrap();
        assert!(!patch.windows(3).any(|part| matches!(part, b"p/a" | b"p/b")));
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
    fn whole_file_discard_restores_a_regular_file_replaced_by_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init(root);
        let path = root.join("source.txt");
        fs::write(&path, "base\n").unwrap();
        fixture_git(root, &["add", "."]);
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("does-not-exist", &path).unwrap();
        let change = target(root, false, Kind::Modified);
        let patch = diff(&change, false).unwrap();
        undo(&change, &patch).unwrap();
        assert!(path.symlink_metadata().unwrap().is_file());
        assert_eq!(fs::read(path).unwrap(), b"base\n");
        assert_eq!(run(root, &["show", ":source.txt"]), b"base\n");
    }

    #[test]
    fn reverses_binary_and_new_files_unless_git_has_them_by_now() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("source.txt");
        init(root);
        fs::write(&path, b"base\0\xff").unwrap();
        let new = target(root, false, Kind::Untracked);
        let creation = diff(&new, false).unwrap();
        undo(&new, &creation).unwrap();
        assert!(!path.exists());

        fs::write(&path, b"base\0\xff").unwrap();
        file(&new).unwrap();
        assert_eq!(diff(&new, false).unwrap_err(), STALE);
        assert_eq!(diff(&new, true).unwrap(), creation);
        fixture_git(root, &["commit", "-m", "Base"]);
        assert_eq!(diff(&new, true).unwrap_err(), STALE);
        fs::write(&path, b"changed\0\x80").unwrap();
        let change = target(root, false, Kind::Modified);
        let patch = diff(&change, false).unwrap();
        undo(&change, &patch).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"base\0\xff");
    }
}
