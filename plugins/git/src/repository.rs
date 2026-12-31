//! What Git tells about a worktree and the lines of its files, read beside them.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    io::Read,
    ops::ControlFlow,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use gix::{
    bstr::{BStr, BString},
    diff::{
        blob::{Algorithm, Diff, InternedInput},
        index::ChangeRef,
    },
    dir::walk::EmissionMode,
    filter::plumbing::ident,
    index::Entry,
    status::{
        index_worktree::Options,
        plumbing::{
            index_as_worktree::{
                Change, EntryStatus,
                traits::{CompareBlobs, HashEq, ReadData, SubmoduleStatus},
            },
            index_as_worktree_with_renames::{Entry as WorktreeEntry, VisitEntry},
        },
        tree_index::TrackRenames,
    },
};

use retrowork_host::{
    RawPath,
    files::{Files, Identity},
    work::Cancellation,
};
use retrowork_platform::changes::Staged;
use serde::{Deserialize, Serialize};

use super::index::{MAX_INDEX_BYTES, invalid_index, read as read_index};

/// How long the status of one worktree may take.
const SCAN_TIME: Duration = Duration::from_secs(3);
/// How often a scan looks whether it is wanted any more.
const LOOK: Duration = Duration::from_millis(50);
const MAX_COMPARE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_HEAD_DEPTH: usize = 128;
const MAX_HEAD_PATH_BYTES: usize = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 10_000;
const RENAME_LIMIT: usize = 16;
pub(crate) const MAX_TEXT_BYTES: usize = 1024 * 1024;

/// Status on either side of the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Kind {
    Added,
    Modified,
    Deleted,
    Untracked,
    Renamed,
    Conflicted,
    Ignored,
}

impl Kind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Added => "Added",
            Self::Modified => "Modified",
            Self::Deleted => "Deleted",
            Self::Untracked => "Untracked",
            Self::Renamed => "Renamed",
            Self::Conflicted => "Conflicted",
            Self::Ignored => "Ignored",
        }
    }

    /// The state as the row of a file shows it.
    #[cfg(feature = "window")]
    pub(crate) fn mark(self) -> retrowork_platform::RowMark {
        use retrowork_platform::{RowMark, Tone};

        let (sign, tone) = match self {
            Self::Added => ("A", Tone::Success),
            Self::Untracked => ("U", Tone::Success),
            Self::Modified => ("M", Tone::Info),
            Self::Renamed => ("R", Tone::Info),
            Self::Deleted => ("D", Tone::Error),
            Self::Conflicted => ("!", Tone::Error),
            Self::Ignored => ("", Tone::Muted),
        };
        RowMark {
            meaning: self.label(),
            sign,
            tone,
        }
    }
}

/// One path can have both staged and unstaged changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileStatus {
    pub(crate) staged: Option<Kind>,
    pub(crate) unstaged: Option<Kind>,
    pub(crate) renamed_from: Option<RawPath>,
}

impl FileStatus {
    /// What the user sees happened to the file since the last commit.
    pub(crate) fn kind(&self) -> Option<Kind> {
        match (self.staged, self.unstaged) {
            (_, Some(Kind::Conflicted)) => Some(Kind::Conflicted),
            (Some(kind @ (Kind::Added | Kind::Renamed)), Some(Kind::Modified)) => Some(kind),
            // The index gave the file up, but it is still on disk.
            (Some(Kind::Deleted), Some(Kind::Untracked)) => Some(Kind::Modified),
            (staged, unstaged) => unstaged.or(staged),
        }
    }

    /// The kind of a file that a commit could contain.
    pub(crate) fn change(&self) -> Option<Kind> {
        self.kind().filter(|kind| *kind != Kind::Ignored)
    }

    /// How much of the change is in the index.
    pub(crate) fn in_index(&self) -> Staged {
        match (self.staged, self.unstaged) {
            (None, _) => Staged::No,
            (Some(_), Some(_)) => Staged::Partly,
            (Some(_), None) => Staged::Yes,
        }
    }
}

/// Read-only snapshot of one worktree, keyed by repository-relative paths.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Status {
    pub(crate) branch: String,
    /// The commit that is checked out, once there is one.
    pub(crate) commit: Option<gix::ObjectId>,
    pub(crate) files: BTreeMap<RawPath, FileStatus>,
    pub(crate) limited: bool,
    pub(crate) skipped_filters: usize,
    /// The files that have another name as well.
    pub(crate) linked_files: Arc<[Identity]>,
}

/// Finds the nearest worktree, including a linked worktree's per-worktree index.
pub(crate) fn discover(files: &Files, directory: &Path) -> gix::Result<Option<gix::Repository>> {
    let options = gix::discover::upwards::Options {
        match_ceiling_dir_or_error: false,
        ..Default::default()
    }
    .apply_environment();
    let ceilings = options.ceiling_dirs.clone();
    let repo = match gix::discover_opts(directory, options, Default::default()) {
        Ok(repo) => repo,
        Err(error)
            if error.is_not_found()
                && !directory
                    .ancestors()
                    .take_while(|path| !ceilings.iter().any(|ceiling| ceiling == path))
                    .any(|path| {
                        let git = path.join(".git");
                        files.is_file(&git)
                            || ["HEAD", "config", "objects"]
                                .iter()
                                .any(|name| files.exists(&git.join(name)))
                    }) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if repo.workdir().is_none() {
        return Ok(None);
    }
    Ok(Some(repo))
}

/// Takes every configured driver of `section` out of this handle.
pub(crate) fn remove_drivers(repo: &mut gix::Repository, section: &str) -> gix::Result<()> {
    let mut config = repo.config_snapshot_mut();
    let filters = config
        .sections_and_ids_by_name(section)
        .into_iter()
        .flatten()
        .map(|(_, id)| id)
        .collect::<Vec<_>>();
    for id in filters {
        let _ = config.remove_section_by_id(id);
    }
    config.commit()?;
    Ok(())
}

/// Reads the repository without refreshing or writing the index.
/// A fresh handle is used on each poll so checkout and index replacement are visible.
/// Once it is `over`, the files are left out.
pub(crate) fn status(
    files: &Files,
    repo: &gix::Repository,
    over: &Cancellation,
) -> gix::Result<Status> {
    let head = repo.head()?;
    let branch = head.referent_name().map_or_else(
        || {
            format!(
                "Detached {}",
                head.id()
                    .expect("detached HEAD has an id")
                    .to_hex_with_len(12)
            )
        },
        |name| name.shorten().to_string(),
    );
    let mut result = Status {
        branch,
        commit: head.id().map(gix::Id::detach),
        files: BTreeMap::new(),
        limited: false,
        skipped_filters: 0,
        linked_files: Default::default(),
    };
    let (stop, done) = (AtomicBool::new(false), AtomicBool::new(false));
    let scan = thread::scope(|scope| {
        let (stop, done) = (&stop, &done);
        let limit = thread::Builder::new()
            .name("limit a scan of Git".into())
            .spawn_scoped(scope, move || {
                let end = Instant::now() + SCAN_TIME;
                while !done.load(Ordering::Relaxed) {
                    if over.is_cancelled() || Instant::now() >= end {
                        return stop.store(true, Ordering::Relaxed);
                    }
                    thread::park_timeout(LOOK);
                }
            })
            .map_err(gix::Error::from_error)?;
        let scan = scan_status(files, repo, &mut result, stop);
        done.store(true, Ordering::Relaxed);
        limit.thread().unpark();
        scan
    });
    if stop.load(Ordering::Relaxed) || over.is_cancelled() {
        result.limited = true;
        result.files.clear();
        result.skipped_filters = 0;
        result.linked_files = Default::default();
    } else {
        scan?;
    }
    Ok(result)
}

fn scan_status(
    files: &Files,
    repo: &gix::Repository,
    result: &mut Status,
    stop: &AtomicBool,
) -> gix::Result<()> {
    let index = match read_index(files, repo, stop) {
        Ok(index) => index,
        Err(error) if error.is_resource_exhausted() => {
            result.limited = true;
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let head = repo.head_tree_id_or_empty()?;
    if !HeadBudget::default().fits(repo, head.detach(), stop, 0, 0)? {
        stop.store(true, Ordering::Relaxed);
        return Ok(());
    }
    let changed = &mut result.files;
    let mut staged_repo = repo.clone();
    // A named diff driver can force text and bypass gix's large-blob cutoff.
    remove_drivers(&mut staged_repo, "diff")?;
    let mut config = staged_repo.config_snapshot_mut();
    config.set_value(
        &gix::config::tree::Core::BIG_FILE_THRESHOLD,
        MAX_TEXT_BYTES.to_string().as_str(),
    )?;
    config.commit()?;
    staged_repo.tree_index_status(
        &head,
        &index,
        None,
        TrackRenames::Given(gix::diff::Rewrites {
            percentage: Some(0.5),
            limit: RENAME_LIMIT,
            ..Default::default()
        }),
        |change, _, _| {
            if stop.load(Ordering::Relaxed) || changed.len() == MAX_ENTRIES {
                stop.store(true, Ordering::Relaxed);
                return Ok(ControlFlow::Break(()));
            }
            let kind = match &change {
                ChangeRef::Addition {
                    index: position, ..
                } if index.entries()[*position]
                    .flags
                    .contains(gix::index::entry::Flags::INTENT_TO_ADD) =>
                {
                    return Ok(ControlFlow::Continue(()));
                }
                ChangeRef::Addition { .. } => Kind::Added,
                ChangeRef::Deletion { .. } => Kind::Deleted,
                ChangeRef::Rewrite { .. } => Kind::Renamed,
                _ => Kind::Modified,
            };
            let path = path_from_git(change.location());
            let file = changed.entry(path.into()).or_default();
            file.staged = Some(kind);
            if let ChangeRef::Rewrite {
                source_location, ..
            } = change
            {
                file.renamed_from = Some(path_from_git(&source_location).into());
            }
            Ok(ControlFlow::Continue(()))
        },
    )?;
    if !stop.load(Ordering::Relaxed) {
        let drivers = external_clean_drivers(repo)?;
        let skipped = filtered_index_paths(repo, &index, &drivers, stop)?;
        result.skipped_filters = skipped.len();
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut repo = repo.clone();
        remove_drivers(&mut repo, "filter")?;
        let options = Options {
            dirwalk_options: Some(
                repo.dirwalk_options()?
                    .empty_patterns_match_prefix(false)
                    .emit_ignored(Some(EmissionMode::CollapseDirectory))
                    .emit_untracked(EmissionMode::Matching),
            ),
            thread_limit: Some(1),
            ..Options::default()
        };
        let submodule = SubmoduleHeads {
            files,
            root: repo.workdir().expect("discovered worktree"),
        };
        repo.index_worktree_status(
            &index,
            std::iter::empty::<&BStr>(),
            &mut WorktreeChanges {
                files: changed,
                stop,
            },
            BoundedHash {
                stop,
                index: &index,
                skipped: &skipped,
            },
            submodule,
            &mut gix::progress::Discard,
            stop,
            options,
        )?;
    }
    let root = repo.workdir().expect("discovered worktree");
    let tracked = index
        .entries()
        .iter()
        .map(|entry| path_from_git(entry.path(&index)));
    let untracked = changed
        .iter()
        .filter(|(_, status)| status.unstaged == Some(Kind::Untracked))
        .map(|(path, _)| path.to_path_buf());
    let linked_file = |path: PathBuf| {
        let found = files.symlink_metadata(&root.join(path)).ok()?;
        (found.is_file() && found.links > 1).then_some(found.identity)
    };
    result.linked_files = tracked
        .chain(untracked)
        .take_while(|_| !stop.load(Ordering::Relaxed))
        .filter_map(linked_file)
        .collect();
    Ok(())
}

/// Checks the cost of expanding HEAD before gix builds its in-memory index.
#[derive(Default)]
struct HeadBudget {
    entries: usize,
    tree_bytes: u64,
    path_bytes: usize,
}

impl HeadBudget {
    fn fits(
        &mut self,
        repo: &gix::Repository,
        id: gix::ObjectId,
        stop: &AtomicBool,
        depth: usize,
        prefix_bytes: usize,
    ) -> gix::Result<bool> {
        if stop.load(Ordering::Relaxed) || depth >= MAX_HEAD_DEPTH {
            return Ok(false);
        }
        self.tree_bytes = self.tree_bytes.saturating_add(repo.find_header(id)?.size());
        if self.tree_bytes > MAX_INDEX_BYTES {
            return Ok(false);
        }
        let tree = repo.find_tree(id)?;
        for entry in tree.iter() {
            let entry = entry?;
            self.entries += 1;
            let path_bytes = prefix_bytes + entry.filename().len();
            self.path_bytes += path_bytes;
            if stop.load(Ordering::Relaxed)
                || self.entries > MAX_ENTRIES
                || self.path_bytes > MAX_HEAD_PATH_BYTES
            {
                return Ok(false);
            }
            if entry.mode().is_tree()
                && !self.fits(repo, entry.object_id(), stop, depth + 1, path_bytes + 1)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// The filters that run a program when a file is added.
pub(crate) fn external_clean_drivers(repo: &gix::Repository) -> gix::Result<BTreeSet<BString>> {
    Ok(gix::filter::Pipeline::options(repo)?
        .drivers
        .into_iter()
        .filter(|driver| driver.clean.is_some() || driver.process.is_some())
        .map(|driver| driver.name)
        .collect())
}

/// The one of `drivers` that the attributes choose, if any.
pub(crate) fn external_filter<'a>(
    attrs: &gix::attrs::search::Outcome,
    drivers: &'a BTreeSet<BString>,
) -> Option<&'a BStr> {
    attrs
        .iter_selected()
        .filter(|item| item.assignment.name.as_str() == "filter")
        .find_map(|item| {
            let name = item.assignment.state.as_bstr()?;
            drivers.get(name).map(|driver| driver.as_ref())
        })
}

fn filtered_index_paths(
    repo: &gix::Repository,
    index: &gix::index::State,
    drivers: &BTreeSet<BString>,
    stop: &AtomicBool,
) -> gix::Result<BTreeSet<BString>> {
    let mut paths = BTreeSet::new();
    if drivers.is_empty() {
        return Ok(paths);
    }
    let mut attrs = repo.attributes_only(
        index,
        gix::worktree::stack::state::attributes::Source::WorktreeThenIdMapping,
    )?;
    let mut matches = attrs.selected_attribute_matches(["filter"]);
    for entry in index.entries() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if matches!(
            entry.mode,
            gix::index::entry::Mode::FILE | gix::index::entry::Mode::FILE_EXECUTABLE
        ) {
            let path = entry.path(index);
            attrs
                .at_entry(path, Some(entry.mode))?
                .matching_attributes(&mut matches);
            if external_filter(&matches, drivers).is_some() {
                paths.insert(path.to_owned());
            }
        }
    }
    Ok(paths)
}

/// Reuses Git's filtered hash comparison, including across raw size changes.
/// Large dirty candidates end the scan before allocating a normalization buffer.
#[derive(Clone)]
struct BoundedHash<'a> {
    stop: &'a AtomicBool,
    index: &'a gix::index::State,
    skipped: &'a BTreeSet<BString>,
}

impl CompareBlobs for BoundedHash<'_> {
    type Output = gix::ObjectId;

    fn compare_blobs<'a, 'b>(
        &mut self,
        entry: &Entry,
        size: u64,
        data: impl ReadData<'a>,
        buffer: &mut Vec<u8>,
    ) -> gix::Result<Option<Self::Output>> {
        if self.skipped.contains(entry.path(self.index)) {
            return Ok(None);
        }
        if self.stop.load(Ordering::Relaxed) || size > MAX_COMPARE_BYTES {
            self.stop.store(true, Ordering::Relaxed);
            return Ok(None);
        }
        HashEq.compare_blobs(entry, size, data, buffer)
    }
}

struct WorktreeChanges<'a> {
    files: &'a mut BTreeMap<RawPath, FileStatus>,
    stop: &'a AtomicBool,
}

impl<'index> VisitEntry<'index> for WorktreeChanges<'_> {
    type ContentChange = gix::ObjectId;
    type SubmoduleStatus = ();

    fn visit_entry(
        &mut self,
        entry: WorktreeEntry<'index, Self::ContentChange, Self::SubmoduleStatus>,
    ) {
        if self.stop.load(Ordering::Relaxed) || self.files.len() == MAX_ENTRIES {
            self.stop.store(true, Ordering::Relaxed);
            return;
        }
        let path = path_from_git(entry.destination_rela_path());
        let kind = match entry {
            WorktreeEntry::Modification { status, .. } => match status {
                EntryStatus::Change(Change::Removed) => Kind::Deleted,
                EntryStatus::Change(_) => Kind::Modified,
                EntryStatus::IntentToAdd => Kind::Added,
                EntryStatus::Conflict { .. } => Kind::Conflicted,
                EntryStatus::NeedsUpdate(_) => return,
            },
            WorktreeEntry::DirectoryContents { entry, .. } => match entry.status {
                gix::dir::entry::Status::Ignored(_) => Kind::Ignored,
                gix::dir::entry::Status::Untracked => Kind::Untracked,
                _ => return,
            },
            WorktreeEntry::Rewrite { .. } => return,
        };
        let file = self.files.entry(path.into()).or_default();
        if kind == Kind::Conflicted {
            file.staged = None;
        }
        file.unstaged = Some(kind);
    }
}

/// Compares an initialized submodule's HEAD with the entry already read from
/// the parent index. Looking up that entry through gix's submodule status
/// helper would independently reopen the parent index.
#[derive(Clone)]
struct SubmoduleHeads<'a> {
    files: &'a Files,
    root: &'a Path,
}

impl SubmoduleStatus for SubmoduleHeads<'_> {
    type Output = ();

    fn status(&mut self, entry: &Entry, relative: &BStr) -> gix::Result<Option<()>> {
        let path = self.root.join(path_from_git(relative));
        if !self.files.exists(&path.join(".git")) {
            return Ok(None);
        }
        let repo = gix::open(path)?;
        Ok(repo
            .head_id()
            .ok()
            .filter(|head| head.detach() != entry.id)
            .map(|_| ()))
    }
}

pub(crate) fn path_from_git(path: &BStr) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(path.as_ref()))
}

/// Reports whether Git attributes classify the path as binary.
pub(crate) fn binary_attribute(
    repo: &gix::Repository,
    matches: &gix::attrs::search::Outcome,
) -> bool {
    matches
        .iter_selected()
        .filter(|item| item.assignment.name.as_str() == "diff")
        .any(|item| {
            let state = item.assignment.state;
            state.is_unset()
                || state.as_bstr().is_some_and(|name| {
                    repo.config_snapshot()
                        .boolean(format!("diff.{name}.binary").as_str())
                        == Some(true)
                })
        })
}

/// An omitted index entry cannot be distinguished from an untracked path below
/// a sparse directory without expanding that directory.
pub(crate) fn sparse_parent(index: &gix::index::State, relative: &Path) -> bool {
    index.is_sparse()
        && relative.ancestors().skip(1).any(|directory| {
            let mut key = directory.as_os_str().as_bytes().to_vec();
            let is_sparse = |key: &[u8]| {
                index
                    .entry_by_path(BStr::new(key))
                    .is_some_and(|entry| entry.mode.is_sparse())
            };
            if is_sparse(&key) {
                return true;
            }
            key.push(b'/');
            is_sparse(&key)
        })
}

/// The staged text of a file, and what Git takes out of the file before it stores it.
/// With both the lines that differ can be found where the text is edited.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Baseline {
    pub(crate) text: Arc<str>,
    /// Whether the lines lose the carriage return at their end.
    drops_returns: bool,
    /// Whether `$Id$` loses what Git wrote into it.
    drops_ids: bool,
}

impl Baseline {
    /// Has every part that Git can take out of a text.
    const PROBE: &str = "$Id: 0$ é\r\n";

    /// `stored` is what Git makes of the probe. There is no baseline if it does more
    /// than this can repeat, such as storing the text in another encoding.
    fn new(text: Arc<str>, stored: &[u8]) -> Option<Self> {
        let (id, end) = std::str::from_utf8(stored).ok()?.split_once(" é")?;
        Some(Self {
            text,
            drops_ids: match id {
                "$Id: 0$" => false,
                "$Id$" => true,
                _ => return None,
            },
            drops_returns: match end {
                "\r\n" => false,
                "\n" => true,
                _ => return None,
            },
        })
    }

    /// `text` as Git would store it, with the same lines.
    pub(crate) fn stored<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let mut stored = Cow::Borrowed(text);
        if self.drops_returns && text.contains('\r') {
            stored = text.replace("\r\n", "\n").into();
        }
        let mut without = Vec::new();
        if self.drops_ids
            && let Ok(true) = ident::undo(stored.as_bytes(), &mut without)
            && let Ok(without) = String::from_utf8(without)
        {
            stored = without.into();
        }
        stored
    }

    /// The lines of `text` that are not in the index as they are, `limit` at most.
    /// A text that is not worth comparing has none.
    pub(crate) fn marks(&self, text: &str, limit: usize) -> Vec<(usize, Kind)> {
        if text.contains('\0') || text.len() > MAX_TEXT_BYTES {
            return Vec::new();
        }
        let lines = text.bytes().filter(|byte| *byte == b'\n').count() + 1;
        line_changes(&self.text, &self.stored(text), lines, limit)
    }
}

/// The baseline of the file at `path`, by the built-in attributes. There is none for
/// conflict stages, binary blobs and files that are too large or that Git ignores.
/// Fails when an external filter decides what Git stores.
pub(crate) fn baseline(files: &Files, path: &Path) -> gix::Result<Option<Baseline>> {
    let Some(mut repo) = discover(files, path.parent().unwrap_or(path))? else {
        return Ok(None);
    };
    let Some(relative) = repo.workdir().and_then(|root| path.strip_prefix(root).ok()) else {
        return Ok(None);
    };
    let index = read_index(files, &repo, &AtomicBool::new(false))?;
    let mut attrs = repo.attributes(
        &index,
        gix::worktree::stack::state::attributes::Source::WorktreeThenIdMapping,
        gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped,
        None,
    )?;
    let mut matches = attrs.selected_attribute_matches(["diff", "filter"]);
    let matched = attrs.at_path(relative, None)?;
    matched.matching_attributes(&mut matches);
    if binary_attribute(&repo, &matches) {
        return Ok(None);
    }
    let key = BStr::new(relative.as_os_str().as_bytes());
    let baseline = if let Some(entry) =
        index.entry_by_path_and_stage(key, gix::index::entry::Stage::Unconflicted)
    {
        if !matches!(
            entry.mode,
            gix::index::entry::Mode::FILE | gix::index::entry::Mode::FILE_EXECUTABLE
        ) || repo.find_header(entry.id)?.size() > MAX_TEXT_BYTES as u64
        {
            return Ok(None);
        }
        repo.find_blob(entry.id)?.take_data()
    } else {
        if sparse_parent(&index, relative) {
            return Err(invalid_index(
                "Content comparison is unavailable beneath a sparse index directory",
            ));
        }
        if index.entry_by_path(key).is_some() || matched.is_excluded() {
            return Ok(None);
        }
        Vec::new()
    };
    drop(attrs);
    let relative = relative.to_owned();
    let stored = stored_text(&mut repo, &index, &relative, Baseline::PROBE)?;
    let text = String::from_utf8(baseline).ok();
    let text = text.filter(|text| !text.contains('\0'));
    Ok(text.and_then(|text| Baseline::new(text.into(), &stored)))
}

/// `text`, that of the file at `relative`, as Git would store it. It has one
/// byte more than the limit when it is larger. Fails when that takes an
/// external filter.
pub(crate) fn stored_text(
    repo: &mut gix::Repository,
    index: &gix::index::State,
    relative: &Path,
    text: &str,
) -> gix::Result<Vec<u8>> {
    let mut attributes = repo.attributes(
        index,
        gix::worktree::stack::state::attributes::Source::WorktreeThenIdMapping,
        gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped,
        None,
    )?;
    let mut matches = attributes.selected_attribute_matches(["filter"]);
    (attributes.at_path(relative, None)?).matching_attributes(&mut matches);
    if let Some(filter) = external_filter(&matches, &external_clean_drivers(repo)?) {
        return Err(gix::Error::from_error(std::io::Error::other(format!(
            "Content comparison requires external Git filter '{filter}'"
        ))));
    }
    let cache = attributes.detach();
    remove_drivers(repo, "filter")?;
    let mut stored = Vec::new();
    gix::filter::Pipeline::new(repo, cache)?
        .convert_to_git(text.as_bytes(), relative, index)?
        .take(MAX_TEXT_BYTES as u64 + 1)
        .read_to_end(&mut stored)
        .map_err(gix::Error::from_error)?;
    Ok(stored)
}

/// Pairs replacement lines, then anchors any excess deletions on the next
/// surviving line or the last line of the buffer.
fn line_changes(before: &str, after: &str, lines: usize, limit: usize) -> Vec<(usize, Kind)> {
    let input = InternedInput::new(before, after);
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    let mut marks = Vec::new();
    for hunk in diff.hunks() {
        let removed = hunk.before.len();
        for (offset, line) in hunk.after.clone().enumerate() {
            if marks.len() == limit {
                return marks;
            }
            marks.push((
                line as usize + 1,
                if offset < removed {
                    Kind::Modified
                } else {
                    Kind::Added
                },
            ));
        }
        if removed > hunk.after.len() && marks.len() < limit {
            marks.push(((hunk.after.end as usize + 1).min(lines), Kind::Deleted));
        }
    }
    marks
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        fs,
        process::{Command, Output},
    };

    use crossbeam_channel::{Receiver, unbounded};
    use retrowork_host::{
        place::Place,
        work::{Handle, Told, Work, Works},
    };

    use super::*;

    /// The files of this computer, where the repositories of the tests are.
    pub(crate) fn disk() -> Files {
        Arc::new(retrowork_host::files::Disk)
    }

    /// A place on this computer with the works of this crate.
    pub(crate) fn place() -> Place {
        let mut works = Works::default();
        retrowork_projects::works(None, &mut works);
        crate::works(&mut works);
        Place::this_computer(works)
    }

    /// Gets what a work tells, last its answer.
    pub(crate) type News<W> = Receiver<Told<<W as Work>::Event, <W as Work>::Answer>>;

    /// Begins a work, which goes on until the handle is dropped.
    pub(crate) fn begin<W: Work>(place: &Place, work: W) -> (Handle<W::Request>, News<W>) {
        let (send, told) = unbounded();
        let handle = place.start(work, Arc::new(move |news| send.send(news).is_ok()));
        (handle.unwrap(), told)
    }

    /// The answer of a work that needs no requests.
    pub(crate) fn carry_out<W: Work>(work: W) -> W::Answer {
        let place = place();
        let (_handle, told) = begin(&place, work);
        let answer = told.iter().find_map(|news| match news {
            Told::Event(_) => None,
            Told::Ended(answer) => Some(answer),
        });
        answer.expect("each work ends with an answer")
    }

    pub(crate) fn discover(directory: &Path) -> gix::Result<Option<gix::Repository>> {
        super::discover(&disk(), directory)
    }

    pub(crate) fn status(repo: &gix::Repository) -> gix::Result<Status> {
        super::status(&disk(), repo, &Cancellation::default())
    }

    /// The marks beside `text`, which the file at `path` has in an editor.
    fn gutter(path: &Path, text: &str, limit: usize) -> gix::Result<Vec<(usize, Kind)>> {
        let baseline = baseline(&disk(), path)?;
        Ok(baseline.map_or_else(Vec::new, |baseline| baseline.marks(text, limit)))
    }

    fn run(root: &Path, args: &[&str]) -> Output {
        Command::new("git")
            .current_dir(root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=RetroWork",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .output()
            .expect("Git is required for repository fixtures")
    }

    /// What Git prints for a command.
    pub(crate) fn printed(root: &Path, args: &[&str]) -> Vec<u8> {
        let output = run(root, args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    pub(crate) fn git(root: &Path, args: &[&str]) {
        printed(root, args);
    }

    /// Runs a command that Git ends early because of conflicts.
    pub(crate) fn stopped_git(root: &Path, args: &[&str]) {
        assert_eq!(run(root, args).status.code(), Some(1), "{args:?}");
    }

    pub(crate) fn init(root: &Path) {
        git(root, &["init", "-b", "main"]);
    }

    pub(crate) fn snapshot(root: &Path) -> Status {
        status(&discover(root).unwrap().unwrap()).unwrap()
    }

    #[test]
    fn bounds_head_after_staging_a_large_deletion_and_recovers_after_commit() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        init(root);
        fs::create_dir(root.join("bulk")).unwrap();
        for i in 0..=MAX_ENTRIES {
            fs::write(root.join("bulk").join(i.to_string()), "").unwrap();
        }
        git(root, &["add", "bulk"]);
        git(root, &["commit", "-m", "Add bulk files"]);
        git(root, &["rm", "-rq", "bulk"]);
        let repo = discover(root).unwrap().unwrap();
        assert!(repo.index().unwrap().entries().is_empty());

        let limited = status(&repo).unwrap();
        assert!(limited.limited);
        assert!(limited.files.is_empty());
        git(root, &["commit", "-m", "Remove bulk files"]);
        let recovered = snapshot(root);
        assert!(!recovered.limited);
        assert!(recovered.files.is_empty());
    }

    #[test]
    fn external_clean_filters_are_reported_without_comparing_unfiltered_text() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        init(root);
        git(
            root,
            &["config", "filter.example.clean", "sed s/worktree/index/"],
        );
        fs::write(root.join(".gitattributes"), "filtered.txt filter=example\n").unwrap();
        let filtered = root.join("filtered.txt");
        let plain = root.join("plain.txt");
        fs::write(&filtered, "worktree\n").unwrap();
        fs::write(&plain, "before\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "Store cleaned text"]);

        let repo = discover(root).unwrap().unwrap();
        let index = repo.index().unwrap();
        let entry = index.entry_by_path(BStr::new("filtered.txt")).unwrap();
        assert_eq!(repo.find_blob(entry.id).unwrap().data, b"index\n");

        git(
            root,
            &["config", "filter.example.clean", "touch filter-ran; cat"],
        );
        fs::remove_file(&filtered).unwrap();
        fs::write(&filtered, "worktree\n").unwrap();
        fs::write(&plain, "after\n").unwrap();
        let status = snapshot(root);
        assert_eq!(status.skipped_filters, 1);
        assert!(!status.files.contains_key(Path::new("filtered.txt")));
        assert_eq!(
            status.files[Path::new("plain.txt")].unstaged,
            Some(Kind::Modified)
        );
        let error = gutter(&filtered, "worktree\n", 20).unwrap_err();
        assert!(error.to_string().contains("external Git filter 'example'"));
        assert!(!root.join("filter-ran").exists());
    }

    #[test]
    fn reports_a_submodule_commit_change_without_scanning_dirty_files() {
        let temp = tempfile::tempdir().unwrap();
        let remote = temp.path().join("remote");
        let root = temp.path().join("project");
        fs::create_dir(&remote).unwrap();
        fs::create_dir(&root).unwrap();
        init(&remote);
        fs::write(remote.join("data"), "first\n").unwrap();
        git(&remote, &["add", "."]);
        git(&remote, &["commit", "-m", "First"]);
        init(&root);
        git(
            &root,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                remote.to_str().unwrap(),
                "module",
            ],
        );
        git(&root, &["commit", "-m", "Add module"]);

        let module = root.join("module");
        fs::write(module.join("data"), "second\n").unwrap();
        assert!(!snapshot(&root).files.contains_key(Path::new("module")));
        git(&module, &["commit", "-am", "Second"]);
        assert_eq!(
            snapshot(&root).files[Path::new("module")].unstaged,
            Some(Kind::Modified)
        );
        git(&module, &["checkout", "--detach", "HEAD^"]);
        assert!(!snapshot(&root).files.contains_key(Path::new("module")));
    }

    #[test]
    fn discovers_nested_roots_and_linked_worktrees() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        assert!(discover(&root).unwrap().is_none());
        let parent = root.join("parent");
        let nested = parent.join("nested");
        fs::create_dir_all(&nested).unwrap();
        init(&parent);
        git(&parent, &["commit", "--allow-empty", "-m", "Initialize"]);
        assert_eq!(
            discover(&nested).unwrap().unwrap().workdir(),
            Some(parent.as_path())
        );
        init(&nested);
        assert_eq!(
            discover(&nested).unwrap().unwrap().workdir(),
            Some(nested.as_path())
        );
        assert_eq!(snapshot(&nested).branch, "main");
        assert_eq!(
            gutter(&nested.join("draft.txt"), "draft\n", 20).unwrap(),
            [(1, Kind::Added)]
        );
        let damaged = root.join("damaged");
        fs::create_dir(&damaged).unwrap();
        fs::write(damaged.join(".git"), "gitdir: missing\n").unwrap();
        assert!(discover(&damaged).is_err());

        let linked = root.join("linked");
        git(
            &parent,
            &["worktree", "add", "--detach", linked.to_str().unwrap()],
        );
        fs::write(linked.join("linked.txt"), "linked\n").unwrap();
        git(&linked, &["add", "linked.txt"]);
        let linked_status = snapshot(&linked);
        assert!(linked_status.branch.starts_with("Detached "));
        assert_eq!(
            linked_status.files[Path::new("linked.txt")].staged,
            Some(Kind::Added)
        );
        assert!(
            !snapshot(&parent)
                .files
                .contains_key(Path::new("linked.txt"))
        );
        assert!(
            gutter(&linked.join("linked.txt"), "linked\n", 20)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn classifies_staged_unstaged_ignored_and_conflicted_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        init(root);
        fs::write(root.join(".gitignore"), "ignored\n").unwrap();
        fs::write(root.join(".gitattributes"), "*.txt text eol=crlf\n").unwrap();
        for path in ["delete.txt", "conflict.txt", "eol.txt", "both.txt"] {
            fs::write(root.join(path), "first\n").unwrap();
        }
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "Start"]);
        git(root, &["switch", "-c", "side"]);
        fs::write(root.join("conflict.txt"), "side\n").unwrap();
        git(root, &["commit", "-am", "Side"]);
        git(root, &["switch", "main"]);
        fs::write(root.join("conflict.txt"), "main\n").unwrap();
        git(root, &["commit", "-am", "Main"]);
        let merge = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=RetroWork",
                "-c",
                "user.email=test@example.invalid",
                "merge",
                "side",
            ])
            .output()
            .unwrap();
        assert_eq!(merge.status.code(), Some(1));
        fs::remove_file(root.join("delete.txt")).unwrap();
        fs::write(root.join("eol.txt"), "first\r\n").unwrap();
        for path in ["both.txt", "added.txt", "untracked.txt", "ignored"] {
            fs::write(root.join(path), "second\n").unwrap();
        }
        git(root, &["add", "both.txt", "added.txt"]);
        fs::write(root.join("both.txt"), "third\n").unwrap();

        let view = snapshot(root);
        let item = |path: &str| {
            let entry = &view.files[Path::new(path)];
            (entry.staged, entry.unstaged)
        };
        assert_eq!(
            item("both.txt"),
            (Some(Kind::Modified), Some(Kind::Modified))
        );
        assert_eq!(item("added.txt"), (Some(Kind::Added), None));
        assert_eq!(item("delete.txt"), (None, Some(Kind::Deleted)));
        assert_eq!(item("conflict.txt").1, Some(Kind::Conflicted));
        assert_eq!(item("untracked.txt"), (None, Some(Kind::Untracked)));
        assert_eq!(item("ignored"), (None, Some(Kind::Ignored)));
        assert!(!view.files.contains_key(Path::new("eol.txt")));
        assert!(
            gutter(&root.join("ignored"), "text", 20)
                .unwrap()
                .is_empty()
        );
        assert!(
            gutter(&root.join("conflict.txt"), "text", 20)
                .unwrap()
                .is_empty()
        );
        assert!(
            gutter(&root.join("eol.txt"), "first\r\n", 20)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    #[ignore = "Flaky: git commit -am Change intermittently exits unsuccessfully; see #80"]
    fn retries_after_an_interrupted_index_replacement_and_reads_checkout() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        init(root);
        let file = root.join("source.txt");
        fs::write(&file, "old\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "Base"]);
        git(root, &["branch", "base"]);
        assert_eq!(gutter(&file, "new\n", 20).unwrap(), [(1, Kind::Modified)]);
        fs::write(&file, "new\n").unwrap();
        let index = root.join(".git/index");
        let intact = fs::read(&index).unwrap();
        fs::write(&index, "interrupted").unwrap();
        assert!(status(&discover(root).unwrap().unwrap()).is_err());
        assert!(gutter(&file, "new\n", 20).is_err());
        fs::write(&index, intact).unwrap();
        git(root, &["commit", "-am", "Change"]);
        assert!(snapshot(root).files.is_empty());
        assert!(gutter(&file, "new\n", 20).unwrap().is_empty());
        git(root, &["switch", "base"]);
        assert_eq!(snapshot(root).branch, "base");
        assert_eq!(gutter(&file, "new\n", 20).unwrap(), [(1, Kind::Modified)]);
    }

    #[test]
    fn skips_oversized_inputs_and_attributes_marked_binary() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        init(root);
        fs::write(root.join(".gitattributes"), "data.txt -diff\n").unwrap();
        fs::write(root.join("data.txt"), "encoded\n").unwrap();
        git(root, &["add", "."]);
        assert!(
            gutter(&root.join("data.txt"), "different\n", 20)
                .unwrap()
                .is_empty()
        );
        assert!(
            gutter(&root.join("draft.txt"), &"x".repeat(MAX_TEXT_BYTES + 1), 20)
                .unwrap()
                .is_empty()
        );
        let repo = discover(root).unwrap().unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(repo.index_path())
            .unwrap()
            .set_len(MAX_INDEX_BYTES + 1)
            .unwrap();
        let view = status(&repo).unwrap();
        assert!(view.limited);
        assert_eq!(view.branch, "main");
    }

    fn expect_limited_index(root: &Path, file: &Path, reason: &str) {
        let view = snapshot(root);
        assert!(view.limited);
        assert!(view.files.is_empty());
        let error = gutter(file, "tracked\n", 20).unwrap_err();
        assert!(error.to_string().contains(reason), "{error:?}");
    }

    /// Stages paths through Git without creating their working directories.
    fn stage_long_paths(root: &Path, id: gix::ObjectId, version: &str) {
        use std::{
            io::{BufWriter, Write},
            process::Stdio,
        };

        let prefix = format!("{}/", "d".repeat(200)).repeat(17);
        let count = 10_000;
        assert!(prefix.len() * count > MAX_INDEX_BYTES as usize);
        let mut child = Command::new("git")
            .current_dir(root)
            .args(["update-index", "--index-version", version, "--index-info"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = BufWriter::new(child.stdin.take().unwrap());
        for i in 0..count {
            writeln!(input, "100644 {id}\t{prefix}{i:05}").unwrap();
        }
        input.flush().unwrap();
        drop(input);
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn both_readers_limit_a_split_index_with_an_oversized_backing_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let file = root.join("tracked.txt");
        init(root);
        fs::write(&file, "tracked\n").unwrap();
        git(root, &["add", "tracked.txt"]);
        let index = root.join(".git/index");
        let ordinary = fs::read(&index).unwrap();
        let repo = discover(root).unwrap().unwrap();
        stage_long_paths(root, repo.index().unwrap().entries()[0].id, "2");
        git(root, &["update-index", "--split-index"]);
        git(root, &["ls-files", "--error-unmatch", "tracked.txt"]);
        let backing = fs::read_dir(root.join(".git"))
            .unwrap()
            .flatten()
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("sharedindex.")
            })
            .unwrap()
            .path();
        assert!(fs::metadata(&index).unwrap().len() < 1024);
        assert!(fs::metadata(&backing).unwrap().len() > MAX_INDEX_BYTES);
        expect_limited_index(root, &file, "split-index");
        fs::write(index, ordinary).unwrap();
        assert!(!snapshot(root).limited);
        assert!(gutter(&file, "tracked\n", 20).unwrap().is_empty());
    }

    #[test]
    fn both_readers_bound_expanded_version_four_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let file = root.join("tracked.txt");
        init(root);
        fs::write(&file, "tracked\n").unwrap();
        git(root, &["add", "tracked.txt"]);
        git(root, &["update-index", "--index-version", "4"]);
        let repo = discover(root).unwrap().unwrap();
        let index = repo.index_path();
        let ordinary = fs::read(&index).unwrap();
        assert!(gutter(&file, "tracked\n", 20).unwrap().is_empty());
        stage_long_paths(root, repo.index().unwrap().entries()[0].id, "4");
        assert_eq!(&fs::read(&index).unwrap()[4..8], &4u32.to_be_bytes());
        assert!(fs::metadata(&index).unwrap().len() < MAX_INDEX_BYTES);

        expect_limited_index(root, &file, "Expanded Git index paths");
        fs::write(index, ordinary).unwrap();
        assert!(!snapshot(root).limited);
        assert!(gutter(&file, "tracked\n", 20).unwrap().is_empty());
    }

    #[test]
    fn gutter_reports_a_materialized_file_under_a_sparse_index_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let file = root.join("collapsed/file.txt");
        init(root);
        for dir in ["collapsed", "kept"] {
            fs::create_dir(root.join(dir)).unwrap();
            fs::write(root.join(dir).join("file.txt"), "tracked\n").unwrap();
        }
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "Track both directories"]);
        git(
            root,
            &["sparse-checkout", "set", "--cone", "--sparse-index", "kept"],
        );
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "tracked\n").unwrap();
        let repo = discover(root).unwrap().unwrap();
        let index = read_index(&disk(), &repo, &AtomicBool::new(false)).unwrap();
        assert!(index.is_sparse());
        assert!(
            index
                .entry_by_path(BStr::new("collapsed/file.txt"))
                .is_none()
        );
        let error = gutter(&file, "tracked\n", 20).unwrap_err();
        assert!(
            error.to_string().contains("sparse index directory"),
            "{error:?}"
        );
        assert!(
            gutter(&root.join("kept/file.txt"), "tracked\n", 20)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn marks_beside_a_text_leave_out_what_git_does_not_store() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        init(root);
        fs::write(
            root.join(".gitattributes"),
            "*.both text eol=crlf ident\n*.id -text ident\n*.lines text eol=crlf\n\
             *.old working-tree-encoding=ISO-8859-1\n*.wide working-tree-encoding=UTF-16\n",
        )
        .unwrap();
        let text = "$Id$\nfirst\nsecond\n";
        for name in ["a.both", "a.id", "a.lines", "a.plain"] {
            fs::write(root.join(name), text).unwrap();
        }
        git(root, &["add", "."]);
        let marks = |name: &str, text: &str| gutter(&root.join(name), text, 20).unwrap();
        let expanded = "$Id: 0123456789abcdef $\nfirst\nsecond\n";
        let returned = "$Id$\r\nfirst\r\nsecond\r\n";
        let all = "$Id: 0123456789abcdef $\r\nfirst\r\nchanged\r\n";
        let of_line = |line| (line, Kind::Modified);
        assert_eq!(marks("a.both", all), [of_line(3)]);
        assert_eq!(marks("a.id", expanded), []);
        assert_eq!(marks("a.id", returned), [1, 2, 3].map(of_line));
        assert_eq!(marks("a.lines", returned), []);
        assert_eq!(marks("a.lines", expanded), [of_line(1)]);
        assert_eq!(marks("a.plain", text), []);
        assert_eq!(marks("a.plain", all), [1, 2, 3].map(of_line));
        assert_ne!(marks("new.plain", text), []);
        // These files are not in the encoding that Git stores, which only Git can change.
        assert_eq!(marks("new.old", text), []);
        assert_eq!(marks("new.wide", text), []);
    }

    #[test]
    fn a_scan_that_nobody_waits_for_tells_no_files() {
        let temp = tempfile::tempdir().unwrap();
        init(temp.path());
        fs::write(temp.path().join("new.txt"), "").unwrap();
        let repo = discover(temp.path()).unwrap().unwrap();
        assert_eq!(status(&repo).unwrap().files.len(), 1);
        let over = Cancellation::default();
        over.cancel();
        let status = super::status(&disk(), &repo, &over).unwrap();
        assert!(status.limited && status.files.is_empty());
    }

    #[test]
    fn line_changes_bound_marks_and_anchor_deletions() {
        assert_eq!(
            line_changes("old\nremove\nkeep\n", "new\nkeep\nextra\n", 4, 20),
            [(1, Kind::Modified), (2, Kind::Deleted), (3, Kind::Added),]
        );
        assert_eq!(
            line_changes("keep\nremove\n", "keep\n", 2, 20),
            [(2, Kind::Deleted)]
        );
        assert_eq!(line_changes("old\n", "", 1, 20), [(1, Kind::Deleted)]);
        assert_eq!(line_changes("", "one\ntwo\n", 3, 1), [(1, Kind::Added)]);
    }
}
