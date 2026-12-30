//! Native Git writes, and the snapshots that guard those that lose work.

mod index_edit;

use std::{
    cell::RefCell,
    collections::BTreeMap,
    io::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use gix::ObjectId;
use retrowork_host::{
    AtEnd, RawPath, RunEvent,
    ask::{Answer, Asked, Questions},
    errands::Errands,
    files::{Files, Identity, Metadata, TemporaryFile, TemporaryFolder},
    place::Place,
    run_with,
    task::{self, CapturedBytes, MAX_LINE_BYTES, OutputLine, ProcessSpec, TaskOutcome},
    work::{Cancellation, Link, Lost, Question, Told, Work},
};
use serde::{Deserialize, Serialize};

use super::{
    merge::Versions,
    repository::Kind,
    review::{is_executable, working_text},
};

/// Shown when a file is no longer as the user saw it.
pub(crate) const STALE: &str = "The file changed in the meantime. Look at it again and retry.";
/// Shown when a side is to be taken of a file that has no conflict any more.
pub(crate) const RESOLVED: &str = "The file is resolved already. Unstage it to decide it again.";
const MAX_ANSWER: usize = 4 * 1024 * 1024;

/// A changed file and the side of the index that a write acts on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Target {
    pub(crate) root: PathBuf,
    /// Relative to the root.
    pub(crate) path: RawPath,
    /// Whether the change is between the last commit and the index.
    pub(crate) staged: bool,
    pub(crate) kind: Kind,
    pub(crate) renamed_from: Option<RawPath>,
}

impl Target {
    pub(crate) fn file(&self) -> PathBuf {
        self.root.join(&self.path)
    }

    /// The index entries it is about, two for a rename.
    pub(crate) fn paths(&self) -> Vec<RawPath> {
        (std::iter::once(&self.path).chain(&self.renamed_from))
            .cloned()
            .collect()
    }
}

/// The path of a file for an argument of Git.
fn argument(path: &Path) -> Result<&str, String> {
    (path.to_str()).ok_or_else(|| "The path of this file is not UTF-8".into())
}

/// Targets the selected worktree while retaining the user's Git configuration.
pub(crate) fn git(root: &Path) -> ProcessSpec {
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

/// Runs a query with a bounded answer. Git diagnostics are returned verbatim.
fn query(place: &Place, spec: ProcessSpec) -> Result<CapturedBytes, String> {
    capture(place, &spec, MAX_ANSWER)
}

fn query_index(place: &Place, spec: ProcessSpec) -> Result<CapturedBytes, String> {
    capture(place, &spec, super::index::MAX_INDEX_BYTES as usize)
}

fn capture(place: &Place, spec: &ProcessSpec, limit: usize) -> Result<CapturedBytes, String> {
    task::capture_bytes(
        place,
        spec,
        limit,
        Duration::from_secs(10),
        &Cancellation::default(),
    )
}

pub(crate) fn checked(output: CapturedBytes) -> Result<Vec<u8>, String> {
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

/// What the user says to Git during a write.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Say {
    /// It is to stop.
    Stop,
    /// The answer to a question.
    Answer(Answer),
}

/// What Git tells during a write.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum News {
    /// What it and its hooks print, line by line.
    Printed(Vec<OutputLine>),
    /// A program that it runs needs to know something, such as a password.
    Asks(Asked),
}

/// Runs the programs of a write, for as long as they need. The window gets what they
/// print.
pub(crate) struct Writer<'a> {
    pub(crate) place: &'a Place,
    pub(crate) link: &'a Link<Say, News>,
    questions: RefCell<Option<Questions>>,
}

impl<'a> Writer<'a> {
    pub(crate) fn new(place: &'a Place, link: &'a Link<Say, News>) -> Self {
        Self {
            place,
            link,
            questions: RefCell::default(),
        }
    }

    /// Lets the programs ask the user.
    pub(crate) fn with_questions(self) -> Self {
        if let Some(errands) = self.place.shared::<Errands>().next() {
            let teller = self.link.teller();
            let questions = Questions::listen(self.files(), errands, move |asked| {
                teller.tell(News::Asks(asked));
            });
            // Without them, a program fails when it needs to know something.
            self.questions.replace(questions.ok());
        }
        self
    }

    fn files(&self) -> &Files {
        self.place.files()
    }

    pub(crate) fn run(&self, mut spec: ProcessSpec, at_end: AtEnd) -> Result<TaskOutcome, String> {
        spec.merge_output = true;
        // The output takes no input, so a question there would never end.
        spec.env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
        if let Some(questions) = &*self.questions.borrow() {
            spec.env.extend(questions.environment());
        }
        let told = |event| {
            if let RunEvent::Output(lines) = event {
                self.link.tell(News::Printed(lines));
            }
        };
        let heard = |say| match say {
            Some(Say::Stop) => true,
            Some(Say::Answer(answer)) => {
                if let Some(questions) = &*self.questions.borrow() {
                    questions.answer(answer);
                }
                false
            }
            None => {
                // Nobody answers any more.
                self.questions.take();
                false
            }
        };
        let end = run_with(
            self.place,
            &spec,
            MAX_LINE_BYTES,
            self.link,
            at_end,
            told,
            heard,
        )?;
        Ok(end.outcome)
    }

    /// Runs one program of a write. Once that has begun it is done, also when the window
    /// closes meanwhile.
    fn write(&self, spec: ProcessSpec) -> Result<(), String> {
        let outcome = self.run(spec, AtEnd::Wait)?;
        if outcome.succeeded() {
            Ok(())
        } else {
            Err(format!("Git write failed ({outcome:?}). See Output."))
        }
    }
}

/// How the index gets a new entry for a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Write {
    /// As `git add` does it, with the file on disk.
    Add,
    /// As `git reset` does it, with the last commit.
    Reset,
    /// With the versions of a merge that the user decided before.
    Unresolve,
    /// With this text in place of the entry it was made from.
    Text(Arc<str>),
}

/// Writes entries of the index. Answers with the id of the one that the first of the
/// files has then, if it can be named.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct WriteIndex {
    pub(crate) root: PathBuf,
    /// Relative to the root.
    pub(crate) paths: Vec<RawPath>,
    pub(crate) write: Write,
    /// The id of the entry that a text was made from.
    pub(crate) expected: Option<String>,
}

impl Work for WriteIndex {
    const NAME: &'static str = "write the index of Git";
    type Request = Say;
    type Event = News;
    type Answer = Result<Option<String>, String>;

    fn run(self, place: &Place, link: &Link<Say, News>) -> Self::Answer {
        let writer = &Writer::new(place, link);
        let (root, paths) = (&*self.root, &self.paths[..]);
        let stages = match &self.write {
            Write::Add => true,
            Write::Reset => false,
            Write::Unresolve => return unresolve(writer, root, paths).map(|()| None),
            Write::Text(text) => {
                return stage_text(writer, root, paths, self.expected.as_deref(), text).map(Some);
            }
        };
        index_edit::edit(writer, root, paths, |base| {
            set_entries(writer, base, root, paths, stages)
        })?;
        match paths.first() {
            Some(path) if path.to_str().is_some() => entry_id(place, root, path),
            _ => Ok(None),
        }
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }

    fn unheard(told: Told<&News, &Self::Answer>) -> Option<String> {
        unmade(told)
    }
}

/// What the user has to know of a write that nobody waits for any more.
fn unmade<T>(told: Told<&News, &Result<T, String>>) -> Option<String> {
    match told {
        Told::Ended(Err(reason)) => Some(format!(
            "There is a problem with the last change in Git: {reason}"
        )),
        _ => None,
    }
}

/// Which of the versions that Git has a file on disk gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Version {
    /// What the index has, or with `staged` what the last commit has, in the index as
    /// well.
    Older { staged: bool },
    /// What one side of a conflict has, also in the index: `theirs` or the one that is
    /// checked out.
    Side { theirs: bool },
}

/// Makes a file on disk one of the versions that Git has. That may be no file at all.
/// Fails without a change when the file is no longer as it was `found`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct WriteFile {
    pub(crate) target: Target,
    pub(crate) version: Version,
    pub(crate) found: Found,
}

/// What a write did to a file on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Written {
    /// The text that the file had before.
    pub(crate) lost: Option<Arc<str>>,
    /// Whether the file is there now.
    pub(crate) is_there: bool,
}

impl Work for WriteFile {
    const NAME: &'static str = "write a file with Git";
    type Request = Say;
    type Event = News;
    type Answer = Result<Written, String>;

    fn run(self, place: &Place, link: &Link<Say, News>) -> Self::Answer {
        let writer = &Writer::new(place, link);
        let (files, file) = (place.files(), self.target.file());
        let lost = working_text(files, &file).ok().flatten();
        match self.version {
            Version::Side { theirs } => settle(writer, &self.target, theirs, &self.found)?,
            Version::Older { staged } if self.found.is_on_disk() => {
                discard(writer, &self.target, staged, &self.found)?;
            }
            Version::Older { staged } => {
                bring_back(writer, &self.target, staged, &self.found)?;
            }
        }
        Ok(Written {
            lost,
            is_there: files.symlink_metadata(&file).is_ok(),
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }

    fn unheard(told: Told<&News, &Self::Answer>) -> Option<String> {
        unmade(told)
    }
}

/// Does the same as `git add` or, unless it `stages`, as `git reset` with the entries of
/// `paths` in the index of `base`. Git gets an exact, NUL-delimited path list, including
/// paths that are not UTF-8.
fn set_entries(
    writer: &Writer<'_>,
    base: &ProcessSpec,
    root: &Path,
    paths: &[RawPath],
    stages: bool,
) -> Result<(), String> {
    let mut list = Vec::new();
    for path in paths {
        if stages {
            reject_directory(writer.files(), &root.join(path))?;
        }
        list.extend_from_slice(path.as_os_str().as_encoded_bytes());
        list.push(0);
    }
    let input = input_file(writer.files(), &list)?;
    let args = if stages {
        ["add", "--all"]
    } else {
        ["reset", "--quiet"]
    };
    writer.write(base.clone().args(args).args([
        "--pathspec-file-nul",
        &format!("--pathspec-from-file={}", input.path().display()),
    ]))
}

/// The mode and the id of what Git has of a file.
type Entry = (String, String);

/// A file at one moment: what Git has of it, and which state of it is on disk.
/// A write that loses work goes ahead only while this is as the user saw it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Found {
    committed: Option<Entry>,
    /// The staged version, and then those of a conflict: what both sides started
    /// from, ours and theirs.
    index: [Option<Entry>; 4],
    disk: Option<Metadata>,
}

impl Found {
    pub(crate) fn read(place: &Place, target: &Target) -> Result<Self, String> {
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
            index: entries(place, &git(&target.root), &target.path)?,
            disk: place.files().symlink_metadata(&target.file()).ok(),
        })
    }

    /// Whether there is a file on disk.
    pub(crate) fn is_on_disk(&self) -> bool {
        self.disk.is_some()
    }

    /// Which file is on disk, if it is a regular one.
    pub(crate) fn identity(&self) -> Option<Identity> {
        (self.disk.filter(Metadata::is_file)).map(|disk| disk.identity)
    }

    /// Whether the file has a conflict that is not decided.
    pub(crate) fn is_unmerged(&self) -> bool {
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
    pub(crate) fn side_has_file(&self, theirs: bool) -> Result<bool, String> {
        self.side(theirs).map(|side| side.is_some())
    }

    /// Whether something is staged that the last commit does not have.
    pub(crate) fn has_staged_work(&self) -> bool {
        self.index[0].is_some() && self.index[0] != self.committed
    }

    /// Whether the file goes back to a version that Git has when its changes are
    /// discarded: to the last commit if `staged` says so, or else to the index.
    pub(crate) fn has_older(&self, staged: bool) -> bool {
        let older = if staged {
            &self.committed
        } else {
            &self.index[0]
        };
        older.is_some()
    }

    fn check(&self, place: &Place, target: &Target) -> Result<(), String> {
        if Self::read(place, target)? == *self {
            Ok(())
        } else {
            Err(STALE.into())
        }
    }
}

/// Looks at a file that a write is to change. Fails for a directory.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct FindInGit(pub(crate) Target);

/// A file with a part that Git could not merge.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Seen {
    pub(crate) found: Found,
    /// Whether nobody loses work when the file changes, because it is gone or still one
    /// of the versions that a merge had of it. Always so without a conflict.
    pub(crate) is_as_merged: bool,
}

impl Question for FindInGit {
    const NAME: &'static str = "look at a file in Git";
    type Answer = Result<Seen, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let Self(target) = &self;
        reject_directory(place.files(), &target.file())?;
        let found = Found::read(place, target)?;
        let is_as_merged = !found.is_unmerged() || is_as_merged(place, target)?;
        Ok(Seen {
            found,
            is_as_merged,
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// The index entries of the file at `path`, by their stage.
fn entries(place: &Place, base: &ProcessSpec, path: &Path) -> Result<[Option<Entry>; 4], String> {
    let list = base.clone().args(["ls-files", "--stage", "-z", "--"]);
    let output = checked(query(place, list.args([argument(path)?]))?)?;
    let mut entries = <[Option<Entry>; 4]>::default();
    for (record, _) in index_edit::records(&output).filter(|(_, listed)| *listed == path) {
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

/// The id of the index entry of the file at `path`, if it has one.
fn entry_id(place: &Place, root: &Path, path: &Path) -> Result<Option<String>, String> {
    let [staged, ..] = entries(place, &git(root), path)?;
    Ok(staged.map(|(_, id)| id))
}

/// Makes `text` the content of the first of `paths` in the index and returns the id of
/// the new entry. The text passes the filters that `git add` applies. The
/// file keeps its mode. Fails when the entry is not the one with the id
/// `expected`, which the text was made from.
fn stage_text(
    writer: &Writer<'_>,
    root: &Path,
    paths: &[RawPath],
    expected: Option<&str>,
    text: &str,
) -> Result<String, String> {
    let (place, files) = (writer.place, writer.files());
    let path = paths.first().ok_or("There is no file to stage")?;
    let file = root.join(path);
    reject_directory(files, &file)?;
    let name = argument(path)?;
    let input = input_file(files, text.as_bytes())?;
    let mut id = String::new();
    index_edit::edit(writer, root, paths, |base| {
        let [current, ..] = entries(place, base, path)?;
        if current.as_ref().map(|(_, id)| id.as_str()) != expected {
            return Err(STALE.into());
        }
        let mode = current.map_or_else(|| new_mode(files, &file).to_owned(), |(mode, _)| mode);
        let hash = base
            .clone()
            .args(["hash-object", "-w", "--path", name, "--"]);
        let hash = hash.args([&*input.path().to_string_lossy()]);
        let output = checked(query(place, hash)?)?;
        id = String::from_utf8_lossy(&output).trim().to_owned();
        let entry = format!("{mode},{id},{name}");
        writer.write(
            base.clone()
                .args(["update-index", "--add", "--cacheinfo", &entry]),
        )
    })?;
    Ok(id)
}

/// The mode that Git gives a file that is new in the index.
fn new_mode(files: &Files, file: &Path) -> &'static str {
    let runs = files
        .metadata(file)
        .is_ok_and(|found| is_executable(&found));
    if runs { "100755" } else { "100644" }
}

/// Writes the version of a file that is gone from disk which the index of `base` has.
fn restore(place: &Place, base: &ProcessSpec, target: &Target) -> Result<(), String> {
    let spec = (base.clone()).args(["checkout-index", "--", argument(&target.path)?]);
    checked(query(place, spec)?).map(drop)
}

/// Brings a file that is gone from disk back as it is staged. One that is not in the
/// index comes back from the last commit if `staged` says that its deletion is to be
/// undone there, too.
fn bring_back(
    writer: &Writer<'_>,
    target: &Target,
    staged: bool,
    found: &Found,
) -> Result<(), String> {
    let place = writer.place;
    if found.index[0].is_some() {
        found.check(place, target)?;
        return restore(place, &git(&target.root), target);
    }
    if !staged || found.committed.is_none() {
        return Err(STALE.into());
    }
    index_edit::edit(writer, &target.root, &target.paths(), |base| {
        found.check(place, target)?;
        set_entries(writer, base, &target.root, &target.paths(), false)?;
        restore(place, base, target)
    })
}

/// Makes a file on disk what the index has, or with `staged` what the last commit has,
/// in the index as well. A file that is not there is deleted.
fn discard(
    writer: &Writer<'_>,
    target: &Target,
    staged: bool,
    found: &Found,
) -> Result<(), String> {
    let has_file = found.has_older(staged);
    if staged && found.index[0] != found.committed {
        return index_edit::edit(writer, &target.root, &target.paths(), |base| {
            found.check(writer.place, target)?;
            set_entries(writer, base, &target.root, &target.paths(), false)?;
            write_out(writer.place, base, target, has_file)
        });
    }
    found.check(writer.place, target)?;
    write_out(writer.place, &git(&target.root), target, has_file)
}

/// Makes the file on disk what the index of `base` has, or deletes it if that has no
/// such file. The file stays as it is if Git cannot write the other one.
fn write_out(
    place: &Place,
    base: &ProcessSpec,
    target: &Target,
    has_file: bool,
) -> Result<(), String> {
    let (files, file) = (place.files(), target.file());
    reject_directory(files, &file)?;
    let is_on_disk = files.symlink_metadata(&file).is_ok();
    if !has_file {
        if is_on_disk {
            (files.remove_file(&file))
                .map_err(|error| format!("Cannot delete the file: {error}"))?;
        }
        // Git has no empty folders.
        let folders = target.path.ancestors().skip(1);
        for folder in folders.take_while(|folder| !folder.as_os_str().is_empty()) {
            if files.remove_dir(&target.root.join(folder)).is_err() {
                break;
            }
        }
        return Ok(());
    }
    if !is_on_disk {
        return restore(place, base, target);
    }
    let failed = |error: std::io::Error| format!("Cannot replace the file: {error}");
    // Beside the file, because a rename cannot reach another file system.
    let beside = file.parent().expect("a file is in a folder");
    let written = TemporaryFolder::new(files, beside, ".retrowork-").map_err(failed)?;
    let prefix = format!("--prefix={}/", argument(written.path())?);
    let write = (base.clone()).args(["checkout-index", &prefix, "--", argument(&target.path)?]);
    checked(query(place, write)?)?;
    (files.rename(&written.path().join(&target.path), &file)).map_err(failed)
}

/// The versions that the index has of the files that Git could not merge, and those
/// that it remembers of the ones that the user decided since. One reading gives both,
/// so that a file is among them while it is being decided.
pub(crate) fn versions(
    place: &Place,
    root: &Path,
) -> Result<[BTreeMap<RawPath, Versions>; 2], String> {
    let list = ["ls-files", "-t", "--unmerged", "--resolve-undo", "-z"];
    list_versions(place, git(root).args(list))
}

/// Reads such a listing, in which a letter in front tells the two apart.
fn list_versions(
    place: &Place,
    list: ProcessSpec,
) -> Result<[BTreeMap<RawPath, Versions>; 2], String> {
    let output = checked(query_index(place, list)?)?;
    let mut files = <[BTreeMap<RawPath, Versions>; 2]>::default();
    for (record, path) in index_edit::records(&output) {
        let mut fields = record.split(|byte| matches!(byte, b' ' | b'\t'));
        let (Some(kind), Some(mode), Some(id), Some([stage @ b'1'..=b'3'])) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if let Ok(id) = ObjectId::from_hex(id) {
            let files = &mut files[usize::from(kind == b"U")];
            let versions = files.entry(path.into()).or_default();
            versions[usize::from(stage - b'1')] = Some((id, mode.starts_with(b"100")));
        }
    }
    Ok(files)
}

/// The versions of the file at `path`, which must be one that Git could not merge.
fn unmerged(place: &Place, root: &Path, path: &Path) -> Result<Versions, String> {
    let list = git(root).args(["ls-files", "-t", "--unmerged", "-z", "--"]);
    let [mut files, _] = list_versions(place, list.args([argument(path)?]))?;
    files.remove(path).ok_or_else(|| STALE.into())
}

/// Whether the file of `target` is still one of the versions that a merge had of
/// it, or gone, so that nobody loses work when it changes.
fn is_as_merged(place: &Place, target: &Target) -> Result<bool, String> {
    if place.files().symlink_metadata(&target.file()).is_err() {
        return Ok(true);
    }
    let versions = unmerged(place, &target.root, &target.path)?;
    let hash = git(&target.root).args(["hash-object", "--", argument(&target.path)?]);
    let id = checked(query(place, hash)?)?;
    let id = ObjectId::from_hex(id.trim_ascii()).map_err(|error| error.to_string())?;
    Ok((versions.iter().flatten()).any(|(version, _)| *version == id))
}

/// Makes a file that Git could not merge what one side has, also in the index:
/// `theirs` or the one that is checked out. That may be no file at all.
fn settle(writer: &Writer<'_>, target: &Target, theirs: bool, found: &Found) -> Result<(), String> {
    index_edit::edit(writer, &target.root, &target.paths(), |base| {
        found.check(writer.place, target)?;
        let side = found.side(theirs)?;
        let update = base.clone().args(["update-index"]);
        let path = argument(&target.path)?;
        writer.write(match side {
            Some((mode, id)) => update.args(["--cacheinfo", &format!("{mode},{id},{path}")]),
            None => update.args(["--force-remove", "--", path]),
        })?;
        write_out(writer.place, base, target, side.is_some())
    })
}

/// Takes back that the files `paths` are resolved. They stay as they are on disk,
/// and those that were deleted for it return.
fn unresolve(writer: &Writer<'_>, root: &Path, paths: &[RawPath]) -> Result<(), String> {
    let place = writer.place;
    let names = paths.iter().map(|path| argument(path));
    let names = names.collect::<Result<Vec<_>, _>>()?;
    index_edit::edit(writer, root, paths, |base| {
        let undo = base.clone().args(["update-index", "--unresolve"]);
        writer.write(undo.args(names.iter().copied()))
    })?;
    for (path, name) in paths.iter().zip(names) {
        if (place.files().symlink_metadata(&root.join(path))).is_ok() {
            continue;
        }
        let versions = unmerged(place, root, path)?;
        let write = match [1, 2].map(|side| versions[side].is_some()) {
            [true, true] => ["checkout", "--merge", "--"].as_slice(),
            [true, false] => &["checkout-index", "--force", "--stage=2", "--"],
            [false, true] => &["checkout-index", "--force", "--stage=3", "--"],
            [false, false] => continue,
        };
        checked(query(
            place,
            git(root).args(write.iter().copied()).args([name]),
        )?)?;
    }
    Ok(())
}

/// A directory pathspec could act on unrelated children if a file was replaced.
fn reject_directory(files: &Files, file: &Path) -> Result<(), String> {
    if files
        .symlink_metadata(file)
        .is_ok_and(|found| found.is_dir())
    {
        return Err("The selected path is a directory or submodule".into());
    }
    Ok(())
}

/// Keeps input for a program until it is dropped.
pub(crate) fn input_file(files: &Files, bytes: &[u8]) -> Result<TemporaryFile, String> {
    let made = TemporaryFile::new(files, &std::env::temp_dir(), "retrowork-");
    let mut input = made.map_err(|error| error.to_string())?;
    (input.file_mut().write_all(bytes)).map_err(|error| error.to_string())?;
    Ok(input)
}

#[cfg(test)]
mod tests {
    use std::{fs, time::Instant};

    use retrowork_host::work::Told;

    use super::*;
    use crate::git::repository::tests::{
        begin, carry_out, git as fixture_git, init, place, stopped_git,
    };

    fn run(root: &Path, args: &[&str]) -> Vec<u8> {
        let mut spec = git(root).args(args.iter().copied());
        spec.env
            .insert("GIT_CONFIG_GLOBAL".into(), "/dev/null".into());
        spec.env.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
        checked(query(&place(), spec).unwrap()).unwrap()
    }

    fn target(root: &Path, staged: bool, kind: Kind) -> Target {
        Target {
            root: root.to_owned(),
            path: Path::new("source.txt").into(),
            staged,
            kind,
            renamed_from: None,
        }
    }

    fn write_index(target: &Target, write: Write, expected: Option<&str>) -> WriteIndex {
        WriteIndex {
            root: target.root.clone(),
            paths: target.paths(),
            write,
            expected: expected.map(str::to_owned),
        }
    }

    /// Stages a file, or takes that back.
    fn file(target: &Target) -> Result<Option<String>, String> {
        let write = if target.staged {
            Write::Reset
        } else {
            Write::Add
        };
        carry_out(write_index(target, write, None))
    }

    fn stage_text(
        target: &Target,
        expected: Option<&str>,
        text: &str,
    ) -> Result<Option<String>, String> {
        carry_out(write_index(target, Write::Text(text.into()), expected))
    }

    fn found(target: &Target) -> Found {
        Found::read(&place(), target).unwrap()
    }

    fn write_file(target: &Target, version: Version, found: Found) -> Result<Written, String> {
        carry_out(WriteFile {
            target: target.clone(),
            version,
            found,
        })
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
        let change = target(root, false, Kind::Untracked);
        let entry = || entry_id(&place(), root, &change.path).unwrap();
        assert_eq!(entry(), None);
        let first = stage_text(&change, None, "first\r\n").unwrap().unwrap();
        assert_eq!(entry().as_ref(), Some(&first));
        assert_eq!(run(root, &["show", ":source.txt"]), b"first\n");
        let listed = run(root, &["ls-files", "--stage"]);
        assert!(listed.starts_with(b"100755 "), "the file is executable");
        assert_eq!(
            fs::read(&path).unwrap(),
            b"new\r\n",
            "the disk is as it was"
        );

        let stale = stage_text(&change, None, "second\r\n");
        assert_eq!(stale.unwrap_err(), STALE);
        let lock = root.join(".git/index.lock");
        fs::write(&lock, b"held by another writer").unwrap();
        let locked = stage_text(&change, Some(&first), "second\r\n");
        assert!(locked.unwrap_err().contains("index.lock"));
        assert_eq!(run(root, &["show", ":source.txt"]), b"first\n");
        fs::remove_file(&lock).unwrap();
        stage_text(&change, Some(&first), "second\r\n").unwrap();
        assert_eq!(run(root, &["show", ":source.txt"]), b"second\n");
        assert!(!lock.exists());

        // The file comes back as it is staged, but never in place of another one.
        fs::remove_file(&path).unwrap();
        let (older, gone) = (Version::Older { staged: false }, found(&change));
        let written = write_file(&change, older, gone.clone()).unwrap();
        assert_eq!((written.lost, written.is_there), (None, true));
        assert_eq!(fs::read(&path).unwrap(), b"second\r\n");
        fs::write(&path, "typed\r\n").unwrap();
        assert_eq!(write_file(&change, older, gone).unwrap_err(), STALE);
        assert!(restore(&place(), &git(root), &change).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"typed\r\n");
        let typed = write_file(&change, older, found(&change)).unwrap();
        assert_eq!(typed.lost.as_deref(), Some("typed\r\n"));
        assert_eq!(fs::read(&path).unwrap(), b"second\r\n");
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

        let text = target(root, false, Kind::Conflicted);
        let gone = Target {
            path: Path::new("gone.txt").into(),
            ..text.clone()
        };
        let settle = |target: &Target, theirs| {
            write_file(target, Version::Side { theirs }, found(target)).map(drop)
        };
        let count = || versions(&place(), root).unwrap().map(|files| files.len());
        let shown = |target: &Target| fs::read_to_string(target.file()).ok();
        let is_as_merged = |target: &Target| {
            let seen = carry_out(FindInGit(target.clone())).unwrap();
            seen.is_as_merged
        };
        assert_eq!(count(), [2, 0]);
        assert!(is_as_merged(&gone));
        fs::write(gone.file(), "edited\n").unwrap();
        assert!(!is_as_merged(&gone), "the edit would be lost");

        settle(&text, true).unwrap();
        settle(&gone, true).unwrap();
        assert_eq!(settle(&text, true).unwrap_err(), RESOLVED);
        assert_eq!(count(), [0, 2]);
        assert_eq!(shown(&text).as_deref(), Some("theirs\n"));
        assert_eq!(shown(&gone), None);

        let unresolve = || {
            carry_out(WriteIndex {
                paths: vec![text.path.clone(), gone.path.clone()],
                ..write_index(&text, Write::Unresolve, None)
            })
        };
        assert_eq!(unresolve(), Ok(None));
        assert_eq!(count(), [2, 0]);
        assert_eq!(shown(&text).as_deref(), Some("theirs\n"), "it stays");
        assert_eq!(shown(&gone).as_deref(), Some("ours\n"), "it returns");
        settle(&text, false).unwrap();
        settle(&gone, false).unwrap();
        assert_eq!(shown(&text).as_deref(), Some("ours\n"));
        assert_eq!(run(root, &["status", "--porcelain"]), b"");

        fs::remove_file(text.file()).unwrap();
        unresolve().unwrap();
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
        row.path = Path::new("p/a").into();
        let parent_index = run(root, &["ls-files", "--stage", "-z"]);
        assert!(file(&row).is_err());
        assert_eq!(run(root, &["ls-files", "--stage", "-z"]), parent_index);

        fixture_git(root, &["add", "-A"]);
        let children = run(root, &["ls-files", "--stage", "-z"]);
        row.staged = true;
        row.kind = Kind::Deleted;
        row.path = Path::new("p").into();
        assert!(file(&row).is_err());
        assert!(stage_text(&row, None, "text\n").is_err());
        assert_eq!(run(root, &["ls-files", "--stage", "-z"]), children);

        fixture_git(root, &["commit", "-m", "Directory"]);
        fs::remove_dir_all(&parent).unwrap();
        fs::write(&parent, "parent\n").unwrap();
        fixture_git(root, &["add", "-A"]);
        let parent_index = run(root, &["ls-files", "--stage", "-z"]);
        row.path = Path::new("p/a").into();
        assert!(file(&row).is_err());
        assert_eq!(run(root, &["ls-files", "--stage", "-z"]), parent_index);
    }

    /// Gives `source.txt` a clean filter with this command.
    fn filter(root: &Path, command: &str) {
        fs::write(root.join(".gitattributes"), "source.txt filter=own\n").unwrap();
        fixture_git(root, &["config", "filter.own.clean", command]);
        fixture_git(root, &["config", "filter.own.required", "true"]);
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
        filter(
            root,
            "ln -s /no/such/file \"$RETROWORK_INDEX_HOOK_ARGUMENTS\"; cat",
        );
        let error = file(&change).unwrap_err();
        assert!(error.contains("without recording"), "{error}");
        assert_eq!(run(root, &["show", ":source.txt"]), b"base\n");
        assert!(!root.join(".git/index.lock").exists());
        filter(root, "cat");
        file(&change).unwrap();
        assert_eq!(run(root, &["show", ":source.txt"]), b"updated\n");
    }

    #[test]
    fn a_write_outlives_the_window_and_releases_the_index_when_it_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init(root);
        let path = root.join("source.txt");
        fs::write(&path, "base\n").unwrap();
        fixture_git(root, &["add", "."]);
        let change = target(root, false, Kind::Modified);
        let [started, goes_on] =
            ["filter-started", "filter-goes-on"].map(|name| root.join(".git").join(name));
        filter(
            root,
            "touch .git/filter-started; until test -e .git/filter-goes-on; do sleep .02; done; cat",
        );
        for is_killed in [true, false] {
            fs::write(&path, "updated\n").unwrap();
            let place = place();
            let (writing, told) = begin(&place, write_index(&change, Write::Add, None));
            let end = Instant::now() + Duration::from_secs(20);
            while !started.is_file() {
                assert!(Instant::now() < end, "the filter does not start");
                std::thread::sleep(Duration::from_millis(10));
            }
            // As when the window closes.
            drop(writing);
            assert!(!place.close(Duration::from_millis(100)));
            assert!(root.join(".git/index.lock").exists());
            if is_killed {
                place.kill_programs();
            } else {
                fs::write(&goes_on, "").unwrap();
            }
            let answer = told.iter().find_map(|news| match news {
                Told::Event(_) => None,
                Told::Ended(answer) => Some(answer),
            });
            assert_eq!(answer.unwrap().is_ok(), !is_killed);
            assert!(!root.join(".git/index.lock").exists());
            let staged = if is_killed { "base\n" } else { "updated\n" };
            assert_eq!(run(root, &["show", ":source.txt"]), staged.as_bytes());
            fs::remove_file(&started).unwrap();
        }
    }

    #[test]
    fn stage_file_waits_for_a_filter_longer_than_the_query_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init(root);
        fs::write(root.join("source.txt"), "base\n").unwrap();
        fixture_git(root, &["add", "."]);
        fs::write(root.join("source.txt"), "filtered\n").unwrap();
        filter(root, "sleep 11; cat");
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
        write_file(&change, Version::Older { staged: false }, found(&change)).unwrap();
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
            path: Path::new("a/b/new.bin").into(),
            ..target(root, false, Kind::Untracked)
        };
        let path = new.file();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"new\0\xff").unwrap();
        let untracked = found(&new);
        file(&new).unwrap();
        let older = Version::Older { staged: true };
        assert_eq!(write_file(&new, older, untracked).unwrap_err(), STALE);
        assert_eq!(fs::read(&path).unwrap(), b"new\0\xff");
        let written = write_file(&new, older, found(&new)).unwrap();
        assert!(!written.is_there);
        assert!(!root.join("a").exists());
        assert_eq!(run(root, &["ls-files"]), b"");
    }

    #[test]
    fn a_file_whose_name_is_no_text_is_staged_and_unstaged() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init(root);
        let mut raw = target(root, false, Kind::Untracked);
        raw.path = Path::new(OsStr::from_bytes(b"caf\xe9")).into();
        fs::write(raw.file(), "text\n").unwrap();
        assert_eq!(file(&raw), Ok(None), "its entry cannot be named");
        assert_eq!(run(root, &["ls-files", "-z"]), b"caf\xe9\0");
        raw.staged = true;
        file(&raw).unwrap();
        assert_eq!(run(root, &["ls-files", "-z"]), b"");
    }
}
