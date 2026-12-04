//! Native Git writes and the patches used to guard them.

mod index_edit;

use std::{io::Write, path::Path, sync::mpsc, time::Duration};

use retrowork_platform::{
    Inbox, TextLine, Tone,
    task::{self, Cancellation, CapturedBytes, ProcessSpec, TaskEvent, TaskOutcome},
};

use super::{repository::Kind, review::Target};

const MAX_PATCH: usize = 4 * 1024 * 1024;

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
                        cx.shell
                            .output()
                            .extend(batch.lines.into_iter().map(|line| TextLine {
                                text: line.text,
                                tone: Tone::Normal,
                            }));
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

/// Runs Git with an exact, NUL-delimited path list, including non-UTF-8 paths.
pub(super) fn file(task: &WriteTask, target: &Target) -> Result<(), String> {
    if !target.staged {
        reject_directory(target)?;
    }
    let mut paths = Vec::new();
    for path in std::iter::once(&target.path).chain(&target.renamed_from) {
        paths.extend_from_slice(path.as_os_str().as_encoded_bytes());
        paths.push(0);
    }
    let input = input_file(&paths)?;
    index_edit::edit(task, target, |base| {
        let args = if target.staged {
            ["reset", "--quiet"]
        } else {
            ["add", "--all"]
        };
        task.write(base.clone().args(args).args([
            "--pathspec-file-nul",
            &format!("--pathspec-from-file={}", input.path().display()),
        ]))
    })
}

/// A directory pathspec could act on unrelated children if a file was replaced.
pub(super) fn reject_directory(target: &Target) -> Result<(), String> {
    if target
        .root
        .join(&target.path)
        .symlink_metadata()
        .is_ok_and(|meta| meta.is_dir())
    {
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

/// Reads one literal-path patch. It carries Git's own blob IDs and file header.
pub(super) fn diff(target: &Target, single_hunk: bool) -> Result<Vec<u8>, String> {
    diff_with(git(&target.root), target, single_hunk)
}

fn diff_with(mut base: ProcessSpec, target: &Target, single_hunk: bool) -> Result<Vec<u8>, String> {
    let path = target.path.to_str().ok_or("This patch path is not UTF-8")?;
    // Literal pathspecs still match descendants. A second pathspec excludes
    // the directory so this patch can only describe the selected file.
    base.args.retain(|arg| arg != "--literal-pathspecs");
    let tracked_spec = base
        .clone()
        .args(["ls-files", "--", &format!(":(top,literal){path}")]);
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
        if single_hunk {
            "--unified=0"
        } else {
            "--unified=3"
        },
    ]);
    let untracked = !target.staged && target.kind == Kind::Untracked;
    if untracked {
        reject_directory(target)?;
        let tracked = query(tracked_spec)?;
        if !checked(tracked)?.is_empty() {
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
        && (single_hunk
            || Some(second) != first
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

/// Returns the byte offsets of the unified hunk headers.
pub(super) fn hunks(patch: &[u8]) -> Vec<usize> {
    patch
        .split_inclusive(|&b| b == b'\n')
        .scan(0, |offset, line| {
            let start = *offset;
            *offset += line.len();
            Some((start, line))
        })
        .filter_map(|(offset, line)| line.starts_with(b"@@ ").then_some(offset))
        .collect()
}

fn split_line(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let end = bytes.iter().position(|&byte| byte == b'\n')?;
    Some((&bytes[..end], &bytes[end + 1..]))
}

/// The range and payload of a hunk, ignoring Git's optional function label.
fn same_hunk(native: &[u8], displayed: &[u8]) -> bool {
    let Some((head, body)) = split_line(native) else {
        return false;
    };
    let Some(end) = head.windows(3).position(|bytes| bytes == b" @@") else {
        return false;
    };
    split_line(displayed).is_some_and(|(header, text)| header == &head[..end + 3] && text == body)
}

pub(super) const STALE: &str =
    "The Git change no longer matches. Reopen the comparison and try again.";

/// Extracts only the selected text hunk and its file header. Mode changes are
/// left in place for the whole-file action.
fn select(patch: &[u8], selection: HunkSelection<'_>, reverse: bool) -> Result<Vec<u8>, String> {
    let offsets = hunks(patch);
    let first = *offsets.first().ok_or(STALE)?;
    let mut candidates = offsets.iter().enumerate().map(|(index, &start)| {
        (
            index,
            &patch[start..offsets.get(index + 1).copied().unwrap_or(patch.len())],
        )
    });
    let (_, body) = candidates
        .find(|(index, body)| match selection {
            HunkSelection::Working(expected) => same_hunk(body, expected),
            HunkSelection::Staged { snapshot, hunk } => *index == hunk && patch == snapshot,
        })
        .ok_or(STALE)?;
    let header = &patch[..first];
    let mut result = Vec::with_capacity(first + body.len());
    for line in header.split_inclusive(|&b| b == b'\n') {
        if !line.starts_with(b"old mode ") && !line.starts_with(b"new mode ") {
            result.extend_from_slice(line);
        }
    }
    let (header, body) = split_line(body).ok_or(STALE)?;
    result.extend_from_slice(rebase_header(header, reverse)?.as_bytes());
    result.extend_from_slice(body);
    Ok(result)
}

/// A standalone hunk keeps its input-side position and drops offsets from
/// preceding changes on the output side. Zero-count ranges are gap positions.
fn rebase_header(header: &[u8], reverse: bool) -> Result<String, String> {
    fn range(field: &str, sign: char) -> Option<(usize, usize)> {
        let field = field.strip_prefix(sign)?;
        match field.split_once(',') {
            Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
            None => Some((field.parse().ok()?, 1)),
        }
    }
    let header = std::str::from_utf8(header).map_err(|_| STALE)?;
    let mut fields = header.split_ascii_whitespace();
    if fields.next() != Some("@@") {
        return Err(STALE.into());
    }
    let (mut old_start, old_count) = range(fields.next().ok_or(STALE)?, '-').ok_or(STALE)?;
    let (mut new_start, new_count) = range(fields.next().ok_or(STALE)?, '+').ok_or(STALE)?;
    if reverse {
        old_start = new_start
            .checked_sub(usize::from(new_count != 0))
            .ok_or(STALE)?
            + usize::from(old_count != 0);
    } else {
        new_start = old_start
            .checked_sub(usize::from(old_count != 0))
            .ok_or(STALE)?
            + usize::from(new_count != 0);
    }
    Ok(format!(
        "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
    ))
}

/// Revalidates the selected hunk while holding the real index lock.
pub(super) fn index_hunk(
    task: &WriteTask,
    target: &Target,
    selection: HunkSelection<'_>,
) -> Result<(), String> {
    index_edit::edit(task, target, |base| {
        let snapshot = diff_with(base.clone(), target, true)?;
        let patch = select(&snapshot, selection, target.staged)?;
        apply_with(base.clone(), &patch, true, target.staged, true)
    })
}

/// Selects a working hunk for discard. Its displayed range is retained for the question.
pub(super) fn discard_hunk(snapshot: &[u8], shown: &[u8]) -> Result<Vec<u8>, String> {
    select(snapshot, HunkSelection::Working(shown), true)
}

pub(super) enum HunkSelection<'a> {
    Working(&'a [u8]),
    Staged { snapshot: &'a [u8], hunk: usize },
}

/// Asks Git to verify and atomically apply the patch to the index, or to check
/// the preimage on disk before reversing it. Whitespace bytes are kept as shown.
pub(super) fn apply(target: &Target, patch: &[u8], single_hunk: bool) -> Result<(), String> {
    apply_with(git(&target.root), patch, false, true, single_hunk)
}

fn apply_with(
    base: ProcessSpec,
    patch: &[u8],
    index: bool,
    reverse: bool,
    single_hunk: bool,
) -> Result<(), String> {
    if patch.is_empty() || !patch.starts_with(b"diff --git ") {
        return Err(STALE.into());
    }
    let input = input_file(patch)?;
    let mut spec = base.args([
        "-c",
        "apply.ignoreWhitespace=no",
        "apply",
        "--whitespace=nowarn",
    ]);
    for (enabled, flag) in [
        (index, "--cached"),
        (reverse, "--reverse"),
        (single_hunk, "--unidiff-zero"),
    ] {
        if enabled {
            spec.args.push(flag.into());
        }
    }
    spec.args
        .extend(["--".into(), input.path().to_string_lossy().into_owned()]);
    checked(query(spec)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::git::{
        repository::tests::{git as fixture_git, init},
        review::Base,
    };

    fn file(target: &Target) -> Result<(), String> {
        super::file(&WriteTask::default(), target)
    }

    fn index_hunk(target: &Target, selection: HunkSelection<'_>) -> Result<(), String> {
        super::index_hunk(&WriteTask::default(), target, selection)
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
    fn selects_exact_working_bytes_and_retries_after_an_index_lock() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("source.txt");
        let original = "old\nkeep\nother\n";
        let working = "first\nkeep\nsecond\n";
        init(root);
        fs::write(&path, original).unwrap();
        let change = target(root, false, Kind::Untracked);
        file(&change).unwrap();
        fs::write(&path, working).unwrap();
        let change = target(root, false, Kind::Modified);
        let review =
            Base::load(&change).compare(&change, crate::git::review::Working::ReadOnly(working));
        let shown = review.hunks[0].patch();

        let lock = root.join(".git/index.lock");
        fs::write(&lock, b"held by another writer").unwrap();
        assert!(
            index_hunk(&change, HunkSelection::Working(shown.as_bytes()))
                .unwrap_err()
                .contains("index.lock")
        );
        assert_eq!(run(root, &["show", ":source.txt"]), original.as_bytes());
        fs::remove_file(&lock).unwrap();

        fs::write(&path, "changed elsewhere\nkeep\nsecond\n").unwrap();
        assert_eq!(
            index_hunk(&change, HunkSelection::Working(shown.as_bytes())).unwrap_err(),
            STALE,
        );
        fs::write(&path, working).unwrap();
        index_hunk(&change, HunkSelection::Working(shown.as_bytes())).unwrap();
        assert_eq!(run(root, &["show", ":source.txt"]), b"first\nkeep\nother\n");
        assert_eq!(fs::read(&path).unwrap(), working.as_bytes());

        let staged = target(root, true, Kind::Added);
        file(&staged).unwrap();
        assert!(run(root, &["ls-files", "--", "source.txt"]).is_empty());
        assert_eq!(fs::read(&path).unwrap(), working.as_bytes());
    }

    #[test]
    fn later_insertions_and_reverse_deletions_use_the_application_side() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("source.txt");
        let original = "a\nb\nc\nd\ne\nf\ng\nh\n";
        init(root);
        fs::write(&path, original).unwrap();
        fixture_git(root, &["add", "."]);
        fixture_git(root, &["commit", "-m", "Base"]);

        let change = target(root, false, Kind::Modified);
        let inserted = "a\nfirst\nb\nc\nd\ne\nsecond\nf\ng\nh\n";
        fs::write(&path, inserted).unwrap();
        let patch = diff(&change, true).unwrap();
        let offsets = hunks(&patch);
        assert_eq!(offsets.len(), 2);
        let shown =
            Base::load(&change).compare(&change, crate::git::review::Working::ReadOnly(inserted));
        let second = shown.hunks[1].patch();
        index_hunk(&change, HunkSelection::Working(second.as_bytes())).unwrap();
        assert_eq!(
            run(root, &["show", ":source.txt"]),
            b"a\nb\nc\nd\ne\nsecond\nf\ng\nh\n"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), inserted);

        let deleted = "a\nc\nd\ne\ng\nh\n";
        fs::write(&path, deleted).unwrap();
        file(&change).unwrap();
        let staged = target(root, true, Kind::Modified);
        let patch = diff(&staged, true).unwrap();
        assert_eq!(hunks(&patch).len(), 2);
        index_hunk(
            &staged,
            HunkSelection::Staged {
                snapshot: &patch,
                hunk: 1,
            },
        )
        .unwrap();
        assert_eq!(
            run(root, &["show", ":source.txt"]),
            b"a\nc\nd\ne\nf\ng\nh\n"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), deleted);

        fs::write(&path, original).unwrap();
        file(&change).unwrap();
        fs::write(&path, deleted).unwrap();
        let patch = diff(&change, true).unwrap();
        assert_eq!(hunks(&patch).len(), 2);
        let shown =
            Base::load(&change).compare(&change, crate::git::review::Working::ReadOnly(deleted));
        let second = shown.hunks[1].patch();
        let reversal = discard_hunk(&patch, second.as_bytes()).unwrap();
        apply(&change, &reversal, true).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "a\nc\nd\ne\nf\ng\nh\n");
        assert_eq!(run(root, &["show", ":source.txt"]), original.as_bytes());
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
        let patch = diff(&row, true).unwrap();
        assert_eq!(hunks(&patch).len(), 1);
        assert!(!patch.windows(3).any(|part| matches!(part, b"p/a" | b"p/b")));
        assert!(
            index_hunk(
                &row,
                HunkSelection::Staged {
                    snapshot: &patch,
                    hunk: 0
                }
            )
            .is_err()
        );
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
    fn index_transaction_blocks_an_intervening_git_write_and_releases_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("source.txt");
        init(root);
        fs::write(&path, "a\nb\n").unwrap();
        fixture_git(root, &["add", "."]);
        fs::write(&path, "a\ninsert\nb\n").unwrap();
        let change = target(root, false, Kind::Modified);
        let shown = Base::load(&change).compare(
            &change,
            crate::git::review::Working::ReadOnly("a\ninsert\nb\n"),
        );
        let shown = shown.hunks[0].patch();
        let shown = shown.as_bytes();
        assert_eq!(
            index_edit::edit(&WriteTask::default(), &change, |base| {
                let fresh = diff_with(base.clone(), &change, true)?;
                let patch = select(&fresh, HunkSelection::Working(shown), false)?;
                let competing = query(git(root).args(["add", "source.txt"]))?;
                assert!(checked(competing).unwrap_err().contains("index.lock"));
                apply_with(base.clone(), &patch, true, false, true)?;
                Err("interrupted before publication".into())
            })
            .unwrap_err(),
            "interrupted before publication"
        );
        assert_eq!(run(root, &["show", ":source.txt"]), b"a\nb\n");
        assert!(!root.join(".git/index.lock").exists());

        fixture_git(root, &["add", "source.txt"]);
        assert_eq!(
            index_hunk(&change, HunkSelection::Working(shown)).unwrap_err(),
            STALE
        );
        assert_eq!(run(root, &["show", ":source.txt"]), b"a\ninsert\nb\n");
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
        let error = index_edit::edit(&task, &change, |base| {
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
        assert_eq!(diff(&change, true).unwrap_err(), STALE);
        let patch = diff(&change, false).unwrap();
        apply(&change, &patch, false).unwrap();
        assert!(path.symlink_metadata().unwrap().is_file());
        assert_eq!(fs::read(path).unwrap(), b"base\n");
        assert_eq!(run(root, &["show", ":source.txt"]), b"base\n");
    }

    #[test]
    fn reverses_binary_and_untracked_changes_and_rejects_a_newly_staged_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("source.txt");
        init(root);
        fs::write(&path, b"base\0\xff").unwrap();
        let new = target(root, false, Kind::Untracked);
        let creation = diff(&new, false).unwrap();
        apply(&new, &creation, false).unwrap();
        assert!(!path.exists());

        fs::write(&path, b"base\0\xff").unwrap();
        file(&new).unwrap();
        assert_eq!(diff(&new, false).unwrap_err(), STALE);
        fs::write(&path, b"changed\0\x80").unwrap();
        let change = target(root, false, Kind::Modified);
        let patch = diff(&change, false).unwrap();
        apply(&change, &patch, false).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"base\0\xff");
    }
}
