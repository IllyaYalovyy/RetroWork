//! Keeps Git's index lock from validation through publication.

use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs::{self, File, FileTimes, OpenOptions},
    io,
    os::unix::{ffi::OsStrExt as _, fs::MetadataExt as _},
    path::{Path, PathBuf},
};

use retrowork_platform::task::ProcessSpec;

use super::{WriteTask, checked, git, query, query_index};
use crate::git::index::{MAX_INDEX_BYTES, native_path};

const COLLISION: &str = "This Git operation would also change another index path";

/// Runs Git on a private copy while holding the real index lock. Only the
/// entries of `paths` may change. Failure drops the lock and leaves the
/// original index.
pub(super) fn edit(
    task: &WriteTask,
    root: &Path,
    paths: &[PathBuf],
    change: impl FnOnce(&ProcessSpec) -> Result<(), String>,
) -> Result<(), String> {
    task.check_cancelled()?;
    let repo = gix::open(root).map_err(|error| error.to_string())?;
    let index = native_path(&repo);
    reject_symlink(&index)?;
    let mut lock = IndexLock::acquire(&index)?;
    reject_symlink(&index)?;
    let scratch = tempfile::tempdir().map_err(|error| error.to_string())?;
    let alternate = scratch.path().join("index");
    match File::open(&index) {
        Ok(original) => copy_index(original, &mut File::create(&alternate).map_err(io_error)?)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error(error)),
    }
    let mut spec = git(root);
    spec.env.insert(
        "GIT_INDEX_FILE".into(),
        alternate
            .to_str()
            .ok_or("Temporary index path is not UTF-8")?
            .into(),
    );

    let paths: BTreeSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
    let above: BTreeSet<&Path> = (paths.iter())
        .flat_map(|path| path.ancestors().skip(1))
        .collect();
    let before = entries(&spec)?;
    if records(&before).any(|(_, path)| {
        !paths.contains(path)
            && (above.contains(path)
                || (path.ancestors().skip(1)).any(|folder| paths.contains(folder)))
    }) {
        return Err(COLLISION.into());
    }

    let hook = DeferredHook::new(scratch.path(), &spec)?;
    let original = match File::open(&alternate) {
        Ok(file) => Some(file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(io_error(error)),
    };
    change(&hook.recording_spec)?;
    task.check_cancelled()?;
    let after = entries(&spec)?;
    let other = |path: &Path| !paths.contains(path);
    if !records(&before)
        .filter(|(_, path)| other(path))
        .map(|(record, _)| record)
        .eq(records(&after)
            .filter(|(_, path)| other(path))
            .map(|(record, _)| record))
    {
        return Err(COLLISION.into());
    }

    match File::open(alternate) {
        Ok(result) => {
            let Some([worktree, skip_worktree]) = hook.flags(original.as_ref(), &result)? else {
                return Ok(());
            };
            task.check_cancelled()?;
            reject_symlink(&index)?;
            lock.publish(result, &index)?;
            // Native Git ignores the notification hook's exit status.
            task.run(
                git(root).args([
                    "hook",
                    "run",
                    "--ignore-missing",
                    "post-index-change",
                    "--",
                    &worktree,
                    &skip_worktree,
                ]),
                false,
            )
            .map_err(|error| {
                format!("The index was updated, but its notification hook could not run: {error}")
            })?;
            Ok(())
        }
        Err(error)
            if error.kind() == io::ErrorKind::NotFound && before.is_empty() && after.is_empty() =>
        {
            Ok(())
        }
        Err(error) => Err(io_error(error)),
    }
}

/// Runs a configuration-defined recorder in the private write. Its command
/// uses the system shell, so the scratch directory can be mounted noexec.
struct DeferredHook {
    recording_spec: ProcessSpec,
    arguments: PathBuf,
}

impl DeferredHook {
    fn new(directory: &Path, base: &ProcessSpec) -> Result<Self, String> {
        let config =
            query(
                base.clone()
                    .args(["config", "--null", "--get-regexp", r"^hook\..*\.event$"]),
            )?;
        let configured = if config.outcome == retrowork_platform::task::TaskOutcome::Exited(1)
            && config.stderr.is_empty()
        {
            Vec::new()
        } else {
            checked(config)?
        };
        let configured = std::str::from_utf8(&configured).map_err(|error| error.to_string())?;
        let mut spec = base.clone().args(["-c", "core.hooksPath=/dev/null"]);
        let mut recorder = "hook.retrowork-index-recorder".to_owned();
        for event in configured.split_terminator('\0') {
            let (key, value) = event
                .split_once('\n')
                .ok_or("Invalid Git hook configuration")?;
            let hook = key
                .strip_suffix(".event")
                .ok_or("Invalid Git hook configuration")?;
            if value == "post-index-change" {
                spec = spec.args(["-c", &format!("{hook}.enabled=false")]);
            }
        }
        while configured.split_terminator('\0').any(|event| {
            event
                .split_once('\n')
                .is_some_and(|(key, _)| key.strip_suffix(".event") == Some(recorder.as_str()))
        }) {
            recorder.push('-');
        }
        spec = spec.args([
            "-c", "hook.post-index-change.enabled=true",
            "-c", &format!("{recorder}.event=post-index-change"),
            "-c", &format!("{recorder}.enabled=true"),
            "-c", &format!(r#"{recorder}.command=/bin/sh -c 'printf "%s\n" "$@" > "$RETROWORK_INDEX_HOOK_ARGUMENTS"' --"#),
        ]);
        let arguments = directory.join("hook-arguments");
        spec.env.insert(
            "RETROWORK_INDEX_HOOK_ARGUMENTS".into(),
            arguments
                .to_str()
                .ok_or("Temporary hook path is not UTF-8")?
                .into(),
        );
        Ok(Self {
            recording_spec: spec,
            arguments,
        })
    }

    fn flags(&self, original: Option<&File>, result: &File) -> Result<Option<[String; 2]>, String> {
        let arguments = match fs::read_to_string(&self.arguments) {
            Ok(arguments) => arguments,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // Git publishes a rewritten index by rename. The old file
                // stays open so its inode cannot be reused during this check.
                if let Some(original) = original
                    && original.metadata().map_err(io_error)?.ino()
                        == result.metadata().map_err(io_error)?.ino()
                {
                    return Ok(None);
                }
                return Err(
                    "Git rewrote the private index without recording its post-index-change hook"
                        .into(),
                );
            }
            Err(error) => return Err(io_error(error)),
        };
        let mut flags = arguments.lines();
        match (flags.next(), flags.next(), flags.next()) {
            (Some(worktree @ ("0" | "1")), Some(skip_worktree @ ("0" | "1")), None) => {
                Ok(Some([worktree.to_owned(), skip_worktree.to_owned()]))
            }
            _ => Err("Git recorded invalid post-index-change hook arguments".into()),
        }
    }
}

fn reject_symlink(index: &Path) -> Result<(), String> {
    match index.symlink_metadata() {
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(_) => Err("Cannot change a symlinked or non-regular Git index".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(error)),
    }
}

fn entries(spec: &ProcessSpec) -> Result<Vec<u8>, String> {
    checked(query_index(
        spec.clone().args(["ls-files", "--stage", "-z"]),
    )?)
}

/// The records of a listing, each with the path it is about.
pub(super) fn records(bytes: &[u8]) -> impl Iterator<Item = (&[u8], &Path)> {
    bytes.split(|byte| *byte == 0).filter_map(|record| {
        let end = record.iter().position(|byte| *byte == b'\t')?;
        Some((record, Path::new(OsStr::from_bytes(&record[end + 1..]))))
    })
}

fn io_error(error: io::Error) -> String {
    format!("Git index: {error}")
}

/// Copies index bytes and preserves their timestamp for Git's racy-stat check.
fn copy_index(source: File, destination: &mut File) -> Result<(), String> {
    use io::Read as _;

    let metadata = source.metadata().map_err(io_error)?;
    let size = io::copy(&mut source.take(MAX_INDEX_BYTES + 1), destination).map_err(io_error)?;
    if size > MAX_INDEX_BYTES {
        return Err("Git index exceeds the 32 MiB limit".into());
    }
    destination
        .set_permissions(metadata.permissions())
        .map_err(io_error)?;
    destination
        .set_times(FileTimes::new().set_modified(metadata.modified().map_err(io_error)?))
        .map_err(io_error)
}

/// Owns the real index lock until its contents are renamed into place.
struct IndexLock {
    path: Option<PathBuf>,
    file: File,
}

impl IndexLock {
    fn acquire(index: &Path) -> Result<Self, String> {
        let path = index.with_added_extension("lock");
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| format!("Cannot lock Git index {}: {error}", path.display()))?;
        Ok(Self {
            path: Some(path),
            file,
        })
    }

    fn publish(&mut self, source: File, index: &Path) -> Result<(), String> {
        copy_index(source, &mut self.file)?;
        self.file.sync_all().map_err(io_error)?;
        fs::rename(self.path.as_ref().expect("owned index lock"), index).map_err(io_error)?;
        self.path = None;
        Ok(())
    }
}

impl Drop for IndexLock {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = fs::remove_file(path);
        }
    }
}
