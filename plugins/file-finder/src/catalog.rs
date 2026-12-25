//! The files of the open projects, kept current from filesystem changes.
//!
//! A [`Catalog`] lists the files of each project in a sorted set and feeds them
//! to a Nucleo matcher. Directory traversal uses the `ignore` crate, so ignore
//! files apply as they do for other tools. Changes reach the catalog as a set
//! of changed paths: only those paths are read again, and a whole project is
//! read again only when an ignore file that applies to it changes, wherever
//! that file lies, or events were lost.
//!
//! Everything here is bounded. A walk visits at most [`Limits::entries`]
//! entries, the catalog holds at most that many files and
//! [`Limits::path_bytes`] bytes of relative paths, and a project watches at
//! most one directory per allowed entry. Reaching a bound marks the project
//! truncated instead of failing.

use ignore::{
    WalkBuilder,
    gitignore::{Gitignore, GitignoreBuilder},
};
use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};
use nucleo::{Injector, Nucleo};
use retrowork_projects::OpenProject;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::File,
    io::{BufRead as _, BufReader, Read as _},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

/// Shown while change notifications were lost and the projects have not been read in full since.
const LOST_NOTICE: &str = "Change notifications were lost; the file list was read again";

/// Deepest directory level read; deeper directories mark the project truncated.
const MAX_DEPTH: usize = 64;
/// Most error messages kept per project.
const MAX_ERRORS: usize = 8;

/// Bounds on discovered entries and retained path text across all projects.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub entries: usize,
    pub path_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            entries: 100_000,
            path_bytes: 32 * 1024 * 1024,
        }
    }
}

/// A file with the project that owns it, so equal names in two projects stay apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub project: Arc<str>,
    pub root: Arc<Path>,
    pub relative: PathBuf,
    pub generated: bool,
}

impl Candidate {
    /// Checks the file on disk and returns its canonical path. Fails when the
    /// file is gone or a symbolic link now leads out of its project.
    ///
    /// This reads the filesystem; call it off the UI thread.
    pub fn canonical_path(&self) -> Result<PathBuf, String> {
        let canonical = self
            .root
            .join(&self.relative)
            .canonicalize()
            .map_err(|error| format!("{}: {error}", self.relative.display()))?;
        if canonical.starts_with(&self.root) && canonical.is_file() {
            Ok(canonical)
        } else {
            Err(format!(
                "{} is no longer a file of {}",
                self.relative.display(),
                self.project
            ))
        }
    }
}

/// What a walk found below one directory.
#[derive(Default)]
struct Found {
    files: BTreeSet<PathBuf>,
    directories: BTreeSet<PathBuf>,
    truncated: bool,
    cancelled: bool,
    errors: Vec<String>,
}

/// Files that hold ignore rules for the directory they are in and everything below it.
const RULE_FILES: [&str; 2] = [".gitignore", ".ignore"];
/// The git exclude file, inside a git directory's `info` directory.
const EXCLUDE_FILE: &str = "exclude";

fn named_one_of(path: &Path, names: &[&str]) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| names.contains(&name))
}

/// The canonical roots of the projects the catalog holds or is reading,
/// shared with the watcher so it can drop events that concern no project.
pub(crate) type Roots = Arc<Mutex<Vec<PathBuf>>>;

/// Whether a change to `path` can matter to a project: it lies inside one of
/// `roots`, or it is named like a rule file, which projects inherit from the
/// directories above them. Looks at the path only.
pub(crate) fn concerns_a_project(roots: &[PathBuf], path: &Path) -> bool {
    named_one_of(path, &[RULE_FILES[0], RULE_FILES[1], EXCLUDE_FILE])
        || roots.iter().any(|root| path.starts_with(root))
}

/// Names that are never indexed or watched, at any depth.
pub(crate) fn excluded(name: &OsStr) -> bool {
    matches!(name.to_str(), Some(".git" | ".retrowork" | "target"))
}

/// A walk over `root` that never leaves it or follows links. Global git
/// configuration is not read, so the same files are hidden on every machine.
fn walker(start: &Path, max_depth: usize, excluded_roots: Vec<PathBuf>) -> ignore::Walk {
    walk_builder(start)
        .max_depth(Some(max_depth))
        .filter_entry(move |entry| {
            !excluded(entry.file_name()) && !excluded_roots.iter().any(|root| root == entry.path())
        })
        .build()
}

/// The shared ignore and symlink policy for project walks.
pub(crate) fn walk_builder(root: &Path) -> WalkBuilder {
    let mut walker = WalkBuilder::new(root);
    walker
        .hidden(false)
        .require_git(false)
        .git_global(false)
        .follow_links(false);
    walker
}

/// Reads every file below `root` that ignore rules allow. `on_directory` is
/// told about each directory before its contents are listed, so a watch it
/// installs cannot miss a file created during the walk.
fn walk(
    root: &Path,
    dependencies: &[PathBuf],
    limit: usize,
    cancelled: &dyn Fn() -> bool,
    on_directory: &mut dyn FnMut(&Path),
) -> Found {
    collect(
        walker(
            root,
            MAX_DEPTH,
            dependencies.iter().map(|dir| root.join(dir)).collect(),
        ),
        root,
        0,
        limit,
        cancelled,
        on_directory,
    )
}

/// Reads `target`, a file or directory below `root`, as [`walk`] would. Only
/// `target` and what it contains are visited: whether ignore rules hide it or
/// a directory above it is decided from the rule files alone.
fn walk_path(
    root: &Path,
    target: &Path,
    dependencies: &[PathBuf],
    limit: usize,
    cancelled: &dyn Fn() -> bool,
    on_directory: &mut dyn FnMut(&Path),
) -> Found {
    let Ok(metadata) = target.symlink_metadata() else {
        return Found::default();
    };
    let relative = target.strip_prefix(root).unwrap_or(target);
    if dependencies.iter().any(|dir| relative.starts_with(dir)) {
        return Found::default();
    }
    let depth = relative.components().count();
    if depth > MAX_DEPTH {
        return Found {
            truncated: true,
            ..Found::default()
        };
    }
    if !(metadata.is_file() || metadata.is_dir()) || hidden(root, target, metadata.is_dir()) {
        return Found::default();
    }
    collect(
        walker(
            target,
            MAX_DEPTH - depth,
            dependencies.iter().map(|dir| root.join(dir)).collect(),
        ),
        root,
        depth,
        limit,
        cancelled,
        on_directory,
    )
}

/// Reads what `walker` yields. `depth` is how far the walker's start lies below `root`.
fn collect(
    walker: ignore::Walk,
    root: &Path,
    depth: usize,
    limit: usize,
    cancelled: &dyn Fn() -> bool,
    on_directory: &mut dyn FnMut(&Path),
) -> Found {
    let mut found = Found::default();
    for (visited, entry) in walker.enumerate() {
        if cancelled() {
            found.cancelled = true;
            break;
        }
        if visited >= limit {
            found.truncated = true;
            break;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                if found.errors.len() < MAX_ERRORS {
                    found.errors.push(error.to_string());
                }
                continue;
            }
        };
        let Some(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if entry.depth() + depth == MAX_DEPTH {
                found.truncated = true;
            } else {
                on_directory(entry.path());
                found.directories.insert(entry.path().to_owned());
            }
        } else if kind.is_file()
            && let Ok(relative) = entry.path().strip_prefix(root)
        {
            found.files.insert(relative.to_owned());
        }
    }
    found
}

/// Longest first line of git metadata accepted, in bytes. Real ones are paths.
const MAX_METADATA_LINE: u64 = 4096;

/// The first line of `path` without its line ending. `None` when the file
/// cannot be read, is empty, is not UTF-8 or starts with a longer line than
/// [`MAX_METADATA_LINE`]; the rest of the file is never read.
fn first_line(path: &Path) -> Option<String> {
    let mut reader = BufReader::new(File::open(path).ok()?.take(MAX_METADATA_LINE));
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0
        || (!line.ends_with('\n') && reader.get_ref().limit() == 0)
    {
        return None;
    }
    Some(line.trim_end_matches(['\r', '\n']).to_owned())
}

/// The git exclude file the walker reads for `directory`. A linked worktree
/// has a `.git` file that names its own git directory, whose `commondir` file
/// leads to the directory that holds the exclude file. `None` when the walker
/// finds none.
///
/// The walker's own lookup is private, so this repeats it.
fn git_exclude_file(directory: &Path) -> Option<PathBuf> {
    let dot_git = directory.join(".git");
    if !dot_git.metadata().ok().is_some_and(|data| data.is_file()) {
        return Some(dot_git.join("info/exclude"));
    }
    let line = first_line(&dot_git)?;
    let git_dir = PathBuf::from(line.strip_prefix("gitdir: ")?);
    let common = first_line(&git_dir.join("commondir"))?;
    let common = if common.starts_with('.') {
        git_dir.join(common)
    } else {
        PathBuf::from(common)
    };
    Some(common.join("info/exclude"))
}

/// The ignore rules in one directory.
struct DirRules {
    directory: PathBuf,
    ignore: Gitignore,
    git: Gitignore,
    exclude: Gitignore,
}

impl DirRules {
    fn load(directory: &Path) -> Self {
        let read = |file: Option<PathBuf>| {
            let mut builder = GitignoreBuilder::new(directory);
            // A missing rule file is the usual case, not an error.
            if let Some(file) = file {
                let _ = builder.add(file);
            }
            builder.build().unwrap_or_else(|_| Gitignore::empty())
        };
        Self {
            directory: directory.to_owned(),
            ignore: read(Some(directory.join(".ignore"))),
            git: read(Some(directory.join(".gitignore"))),
            exclude: read(git_exclude_file(directory)),
        }
    }
}

/// Whether ignore rules hide `target`, or a directory between `root` and it.
/// Uses the walker's rule sources and precedence: `.ignore` files, then
/// `.gitignore` files, then the git exclude file; the deepest directory with a
/// matching rule decides, and a directory hidden by a rule hides all it holds.
/// Like the walker, which is told not to require a repository, it applies the
/// rules of every directory above, even across a repository's root.
pub(crate) fn hidden(root: &Path, target: &Path, is_dir: bool) -> bool {
    let rules: Vec<DirRules> = target.ancestors().skip(1).map(DirRules::load).collect();
    target
        .ancestors()
        .take_while(|path| *path != root)
        .any(|path| {
            let above = rules
                .iter()
                .filter(|rules| path.starts_with(&rules.directory));
            let decide = |kind: fn(&DirRules) -> &Gitignore| {
                above
                    .clone()
                    .map(|rules| kind(rules).matched(path, is_dir || path != target))
                    .find(|matched| !matched.is_none())
                    .map(|matched| matched.is_ignore())
            };
            decide(|rules| &rules.ignore)
                .or_else(|| decide(|rules| &rules.git))
                .or_else(|| decide(|rules| &rules.exclude))
                .unwrap_or(false)
        })
}

/// How a changed path affects a project.
enum Effect {
    Ignored,
    /// Ignore rules may have changed.
    Rescan,
    Path,
}

fn classify(relative: &Path) -> Effect {
    if relative.as_os_str().is_empty() || named_one_of(relative, &RULE_FILES) {
        Effect::Rescan
    } else if relative.components().any(|part| excluded(part.as_os_str())) {
        Effect::Ignored
    } else {
        Effect::Path
    }
}

/// The places outside a project whose rule files the walker applies to it:
/// one directory per level above the project root, and the directories of the
/// git exclude files of the root and of each level above. Their number is
/// bounded by the depth of the root. They are watched, not indexed.
#[derive(Default, PartialEq, Eq)]
struct RuleSources {
    /// Directories above the root; their `.ignore` and `.gitignore` apply.
    above: Vec<PathBuf>,
    /// Existing directories that hold a git exclude file, in canonical form
    /// so that projects sharing the file share the watch.
    excludes: Vec<PathBuf>,
}

impl RuleSources {
    fn of(root: &Path) -> Self {
        let excludes = root
            .ancestors()
            .filter_map(|directory| {
                git_exclude_file(directory)?
                    .parent()?
                    .canonicalize()
                    .ok()
                    .filter(|directory| directory.is_dir())
            })
            .collect();
        Self {
            above: root.ancestors().skip(1).map(Path::to_owned).collect(),
            excludes,
        }
    }

    fn directories(&self) -> impl Iterator<Item = &PathBuf> {
        self.above.iter().chain(&self.excludes)
    }

    /// Whether `changed`, anywhere on disk, is one of the rule files. Looks at
    /// the path only.
    fn concern(&self, changed: &Path) -> bool {
        let directory = changed.parent();
        let in_one = |directories: &[PathBuf]| {
            directories
                .iter()
                .any(|candidate| Some(candidate.as_path()) == directory)
        };
        (named_one_of(changed, &RULE_FILES) && in_one(&self.above))
            || (named_one_of(changed, &[EXCLUDE_FILE]) && in_one(&self.excludes))
    }
}

/// The files and watched directories of one project.
struct Tree {
    project: OpenProject,
    name: Arc<str>,
    root: Arc<Path>,
    files: BTreeSet<PathBuf>,
    /// Absolute paths of the indexed directories, each of them watched.
    directories: BTreeSet<PathBuf>,
    /// Where the rules that apply from outside the project come from.
    sources: RuleSources,
    /// Bytes of the relative paths in `files`.
    bytes: usize,
    truncated: bool,
    errors: Vec<String>,
}

impl Tree {
    fn new(project: &OpenProject, root: Arc<Path>) -> Self {
        Self {
            project: project.clone(),
            name: project.name.as_str().into(),
            root,
            files: BTreeSet::new(),
            directories: BTreeSet::new(),
            sources: RuleSources::default(),
            bytes: 0,
            truncated: false,
            errors: Vec::new(),
        }
    }

    /// The files at or under `relative`.
    fn below<'a>(&'a self, relative: &'a Path) -> impl Iterator<Item = &'a PathBuf> {
        self.files
            .range(relative.to_owned()..)
            .take_while(move |file| file.starts_with(relative))
    }

    fn candidate(&self, relative: &Path) -> Candidate {
        Candidate {
            project: self.name.clone(),
            root: self.root.clone(),
            relative: relative.to_owned(),
            generated: self.project.is_generated(relative),
        }
    }

    fn remove(&mut self, file: &Path) {
        if self.files.remove(file) {
            self.bytes -= file.as_os_str().len();
        }
    }
}

/// Files and bytes of relative paths held by `trees`.
fn used<'a>(trees: impl IntoIterator<Item = &'a Tree>) -> (usize, usize) {
    trees.into_iter().fold((0, 0), |(files, bytes), tree| {
        (files + tree.files.len(), bytes + tree.bytes)
    })
}

/// Adds the files that fit within `limits` given what is already `used`.
/// Marks the project truncated when one does not fit. Returns the files added.
fn admit(
    limits: Limits,
    (mut files, mut bytes): (usize, usize),
    tree: &mut Tree,
    new: impl IntoIterator<Item = PathBuf>,
) -> Vec<PathBuf> {
    let mut added = Vec::new();
    for file in new {
        let size = file.as_os_str().len();
        if files >= limits.entries || bytes + size > limits.path_bytes {
            tree.truncated = true;
            break;
        }
        files += 1;
        bytes += size;
        tree.bytes += size;
        tree.files.insert(file.clone());
        added.push(file);
    }
    added
}

/// Offers one file to the matcher unless it is generated and generated files are hidden.
fn inject(injector: &Injector<Candidate>, include_generated: bool, tree: &Tree, relative: &Path) {
    let file = tree.candidate(relative);
    if file.generated && !include_generated {
        return;
    }
    let label = format!("{} {}", relative.display(), tree.name);
    injector.push(file, |_, columns| columns[0] = label.as_str().into());
}

/// Watches directories and records why it cannot.
/// Projects can overlap, so a directory stays watched until its last owner
/// lets go.
struct Watches {
    watcher: Option<RecommendedWatcher>,
    owners: BTreeMap<PathBuf, usize>,
    notices: Vec<String>,
    roots: Roots,
}

impl Watches {
    /// Makes events inside `root` count. Do it before the first watch there.
    fn register(&self, root: &Path) {
        let mut roots = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
        roots.push(root.to_owned());
    }

    fn unregister(&self, root: &Path) {
        let mut roots = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = roots.iter().position(|registered| registered == root) {
            roots.swap_remove(at);
        }
    }

    fn note(&mut self, message: String) {
        if self.notices.len() < MAX_ERRORS && !self.notices.contains(&message) {
            self.notices.push(message);
        }
    }

    fn watch(&mut self, directory: &Path) {
        let owners = self.owners.entry(directory.to_owned()).or_insert(0);
        *owners += 1;
        if *owners > 1 {
            return;
        }
        if let Some(watcher) = &mut self.watcher
            && let Err(error) = watcher.watch(directory, RecursiveMode::NonRecursive)
        {
            self.note(format!(
                "Changes are not tracked in {}: {error}",
                directory.display()
            ));
        }
    }

    fn unwatch_tree(&mut self, tree: &Tree) {
        self.unregister(&tree.root);
        for directory in tree.directories.iter().chain(tree.sources.directories()) {
            self.unwatch(directory);
        }
    }

    /// Releases one owner. A directory that no longer exists has no watch left to stop.
    fn unwatch(&mut self, directory: &Path) {
        let Some(owners) = self.owners.get_mut(directory) else {
            return;
        };
        *owners -= 1;
        if *owners > 0 {
            return;
        }
        self.owners.remove(directory);
        if let Some(watcher) = &mut self.watcher {
            let _ = watcher.unwatch(directory);
        }
    }
}

/// Files of the open projects and the matcher that searches them.
pub(crate) struct Catalog {
    limits: Limits,
    trees: Vec<Tree>,
    include_generated: bool,
    matcher: Nucleo<Candidate>,
    injector: Injector<Candidate>,
    watches: Watches,
    /// The matcher holds files that were removed or reclassified.
    fill_again: bool,
    /// The files, or anything else the results show, changed.
    changed: bool,
    /// Change notifications were lost since the projects were last read in full.
    lost: bool,
}

impl Catalog {
    /// An empty catalog. Without a `watcher`, changes are found only by rescanning.
    pub fn new(
        limits: Limits,
        matcher: Nucleo<Candidate>,
        watcher: Option<RecommendedWatcher>,
        roots: Roots,
    ) -> Self {
        Self {
            limits,
            injector: matcher.injector(),
            matcher,
            trees: Vec::new(),
            include_generated: false,
            watches: Watches {
                watcher,
                owners: BTreeMap::new(),
                notices: Vec::new(),
                roots,
            },
            fill_again: false,
            changed: false,
            lost: false,
        }
    }

    /// The matcher, for the worker to set patterns and read matches.
    pub fn matcher(&mut self) -> &mut Nucleo<Candidate> {
        &mut self.matcher
    }

    /// The file at `path`, if it is one of those of an open project.
    pub fn file(&self, path: &Path) -> Option<Candidate> {
        self.trees.iter().find_map(|tree| {
            let relative = path.strip_prefix(&tree.root).ok()?;
            (tree.files.contains(relative)).then(|| tree.candidate(relative))
        })
    }

    /// Whether any project stopped at a bound.
    pub fn truncated(&self) -> bool {
        self.trees.iter().any(|tree| tree.truncated)
    }

    /// Problems of the projects and of change tracking.
    pub fn errors(&self) -> Vec<String> {
        self.trees
            .iter()
            .flat_map(|tree| tree.errors.iter().cloned())
            .chain(self.watches.notices.iter().cloned())
            .chain(self.lost.then(|| LOST_NOTICE.to_owned()))
            .collect()
    }

    /// Records a problem with change tracking that lasts.
    pub fn note(&mut self, message: String) {
        self.watches.note(message);
    }

    /// Records that change notifications were lost and the files were read
    /// again. The next full read of the projects clears it.
    pub fn note_lost(&mut self) {
        self.lost = true;
    }

    /// Gives the matcher the current files if they changed. Returns whether
    /// anything the results show, files or status, changed since the last call.
    pub fn flush(&mut self) -> bool {
        if self.fill_again {
            self.matcher.restart(true);
            self.injector = self.matcher.injector();
            for tree in &self.trees {
                for relative in &tree.files {
                    inject(&self.injector, self.include_generated, tree, relative);
                }
            }
            self.fill_again = false;
        }
        std::mem::take(&mut self.changed)
    }

    /// Makes the catalog describe exactly `projects`. A project that stays
    /// open keeps its files and a closed one is dropped; only a new one is
    /// read, against the space left by the projects that stay. Returns
    /// `false`, leaving the catalog unchanged, when `cancelled` ended the work
    /// early.
    pub fn set_projects(
        &mut self,
        projects: &[OpenProject],
        include_generated: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> bool {
        let same_walk = |tree: &Tree, project: &OpenProject| {
            tree.project.root == project.root && tree.project.dependencies == project.dependencies
        };
        let staying = |tree: &&Tree| projects.iter().any(|project| same_walk(tree, project));
        let kept = used(self.trees.iter().filter(staying));
        let mut fresh: Vec<Tree> = Vec::new();
        for project in projects {
            if self
                .trees
                .iter()
                .chain(&fresh)
                .all(|tree| !same_walk(tree, project))
            {
                let (files, bytes) = used(&fresh);
                let already = (kept.0 + files, kept.1 + bytes);
                match self.read_project(project, already, cancelled) {
                    Some(tree) => fresh.push(tree),
                    None => {
                        for tree in &fresh {
                            self.watches.unwatch_tree(tree);
                        }
                        return false;
                    }
                }
            }
        }
        let mut old = std::mem::take(&mut self.trees);
        let mut ordered: Vec<Tree> = Vec::with_capacity(projects.len());
        for project in projects {
            if ordered.iter().any(|tree| tree.project.root == project.root) {
                continue;
            }
            let mut tree = if let Some(at) = old.iter().position(|tree| same_walk(tree, project)) {
                old.swap_remove(at)
            } else {
                let at = fresh.iter().position(|t| t.project.root == project.root);
                fresh.swap_remove(at.expect("a new project was read"))
            };
            tree.project = project.clone();
            tree.name = project.name.as_str().into();
            ordered.push(tree);
        }
        for unused in old.iter().chain(&fresh) {
            self.watches.unwatch_tree(unused);
        }
        self.trees = ordered;
        self.include_generated = include_generated;
        self.fill_again = true;
        self.changed = true;
        true
    }

    /// Reads every project again, as after lost change notifications.
    /// Returns `false` when `cancelled` ended the work early.
    pub fn rescan(&mut self, cancelled: &dyn Fn() -> bool) -> bool {
        let before = self.status();
        self.lost = false;
        let finished = (0..self.trees.len()).all(|position| self.rescan_tree(position, cancelled));
        self.changed |= self.status() != before;
        finished
    }

    /// What the summary line shows besides the matches.
    fn status(&self) -> (bool, Vec<String>) {
        (self.truncated(), self.errors())
    }

    /// Applies filesystem changes to the files they name. Paths
    /// that no longer exist go first, so that a renamed directory stops being
    /// watched under its old name before it is watched under its new one.
    pub fn apply_changes(&mut self, paths: &BTreeSet<PathBuf>, cancelled: &dyn Fn() -> bool) {
        let before = self.status();
        let (present, missing): (Vec<_>, Vec<_>) = paths
            .iter()
            .partition(|path| path.symlink_metadata().is_ok());
        for path in missing.into_iter().chain(present) {
            self.apply_change(path, cancelled);
        }
        self.changed |= self.status() != before;
    }

    /// Applies one change to every project it concerns: those that contain
    /// the path, and those that inherit rules from a file it is, wherever
    /// that lies.
    fn apply_change(&mut self, path: &Path, cancelled: &dyn Fn() -> bool) {
        for position in 0..self.trees.len() {
            let tree = &self.trees[position];
            if tree.sources.concern(path) {
                self.rescan_tree(position, cancelled);
                continue;
            }
            let Ok(relative) = path.strip_prefix(&tree.root) else {
                continue;
            };
            let relative = relative.to_owned();
            match classify(&relative) {
                Effect::Ignored => {}
                Effect::Rescan => {
                    self.rescan_tree(position, cancelled);
                }
                Effect::Path => self.reconcile(position, &relative, cancelled),
            }
        }
    }

    /// Reads a project that is not in the catalog yet, watching each directory
    /// before it is listed. A cancelled read leaves no watch behind.
    fn read_project(
        &mut self,
        project: &OpenProject,
        already: (usize, usize),
        cancelled: &dyn Fn() -> bool,
    ) -> Option<Tree> {
        let Some(root) = project
            .root
            .canonicalize()
            .ok()
            .filter(|root| root.is_dir())
        else {
            let mut tree = Tree::new(project, Arc::from(project.root.as_path()));
            tree.errors
                .push(format!("Project unavailable: {}", project.root.display()));
            return Some(tree);
        };
        self.watches.register(&root);
        let sources = RuleSources::of(&root);
        for directory in sources.directories() {
            self.watches.watch(directory);
        }
        let found = walk(
            &root,
            &project.dependencies,
            self.limits.entries,
            cancelled,
            &mut |directory| self.watches.watch(directory),
        );
        if found.cancelled {
            self.watches.unregister(&root);
            for directory in found.directories.iter().chain(sources.directories()) {
                self.watches.unwatch(directory);
            }
            return None;
        }
        let mut tree = Tree::new(project, root.as_path().into());
        tree.sources = sources;
        tree.directories = found.directories;
        tree.truncated = found.truncated;
        tree.errors = found.errors;
        admit(self.limits, already, &mut tree, found.files);
        Some(tree)
    }

    /// Replaces the files of one project with what is on disk now, watching
    /// each new directory before it is listed.
    fn rescan_tree(&mut self, position: usize, cancelled: &dyn Fn() -> bool) -> bool {
        let root = self.trees[position].root.clone();
        let sources = RuleSources::of(&root);
        let moved = sources != self.trees[position].sources;
        if moved {
            for directory in sources.directories() {
                self.watches.watch(directory);
            }
        }
        let mut watched = Vec::new();
        let tree = &self.trees[position];
        let found = walk(
            &root,
            &tree.project.dependencies,
            self.limits.entries,
            cancelled,
            &mut |directory| {
                if !tree.directories.contains(directory) {
                    self.watches.watch(directory);
                    watched.push(directory.to_owned());
                }
            },
        );
        if found.cancelled {
            let new_sources = sources.directories().filter(|_| moved);
            for directory in watched.iter().chain(new_sources) {
                self.watches.unwatch(directory);
            }
            return false;
        }
        let tree = &mut self.trees[position];
        for directory in tree.directories.difference(&found.directories) {
            self.watches.unwatch(directory);
        }
        if moved {
            for directory in tree.sources.directories() {
                self.watches.unwatch(directory);
            }
            tree.sources = sources;
        }
        tree.directories = found.directories;
        let before = std::mem::take(&mut tree.files);
        tree.bytes = 0;
        tree.truncated = found.truncated;
        tree.errors = found.errors;
        admit(
            self.limits,
            used(&self.trees),
            &mut self.trees[position],
            found.files,
        );
        if self.trees[position].files != before {
            self.fill_again = true;
            self.changed = true;
        }
        true
    }

    /// Makes the files and directories at and under `relative` match the disk,
    /// watching each new directory before it is listed.
    fn reconcile(&mut self, position: usize, relative: &Path, cancelled: &dyn Fn() -> bool) {
        let root = self.trees[position].root.clone();
        let target = root.join(relative);
        let limit = self.limits.entries;
        let mut watched = Vec::new();
        let mut full = false;
        let tree = &self.trees[position];
        let found = walk_path(
            &root,
            &target,
            &tree.project.dependencies,
            limit,
            cancelled,
            &mut |directory| {
                if tree.directories.contains(directory) {
                    return;
                }
                if tree.directories.len() + watched.len() >= limit {
                    full = true;
                    return;
                }
                self.watches.watch(directory);
                watched.push(directory.to_owned());
            },
        );
        if found.cancelled {
            for directory in &watched {
                self.watches.unwatch(directory);
            }
            return;
        }
        let tree = &mut self.trees[position];
        tree.truncated |= found.truncated || full;
        tree.directories.extend(watched);
        let gone: Vec<PathBuf> = tree
            .below(relative)
            .filter(|file| !found.files.contains(*file))
            .cloned()
            .collect();
        for file in &gone {
            tree.remove(file);
        }
        let new: Vec<PathBuf> = found
            .files
            .into_iter()
            .filter(|file| !tree.files.contains(file))
            .collect();
        let vanished: Vec<PathBuf> = tree
            .directories
            .range(target.clone()..)
            .take_while(|directory| directory.starts_with(&target))
            .filter(|directory| !found.directories.contains(*directory))
            .cloned()
            .collect();
        for directory in &vanished {
            tree.directories.remove(directory);
            self.watches.unwatch(directory);
        }
        let added = admit(
            self.limits,
            used(&self.trees),
            &mut self.trees[position],
            new,
        );
        if !gone.is_empty() {
            self.fill_again = true;
        } else if !self.fill_again {
            for file in &added {
                inject(
                    &self.injector,
                    self.include_generated,
                    &self.trees[position],
                    file,
                );
            }
        }
        self.changed |= !gone.is_empty() || !added.is_empty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(root: &Path, name: &str) {
        let file = root.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "source").unwrap();
    }

    fn never() -> bool {
        false
    }

    fn scan(root: &Path, limit: usize, cancelled: &dyn Fn() -> bool) -> Found {
        walk(root, &[], limit, cancelled, &mut |_| {})
    }

    fn scan_path(root: &Path, target: &Path, limit: usize, cancelled: &dyn Fn() -> bool) -> Found {
        walk_path(root, target, &[], limit, cancelled, &mut |_| {})
    }

    fn candidate(root: &Path, relative: &str) -> Candidate {
        Candidate {
            project: "alpha".into(),
            root: root.canonicalize().unwrap().into(),
            relative: relative.into(),
            generated: false,
        }
    }

    #[test]
    fn walking_honours_ignore_files_and_skips_build_output() {
        let root = tempfile::tempdir().unwrap();
        for name in [
            "src/a.rs",
            "skip.txt",
            "target/b",
            ".git/config",
            ".retrowork/p.toml",
            "src/target/c",
        ] {
            write(root.path(), name);
        }
        fs::write(root.path().join(".gitignore"), "skip.txt\n").unwrap();
        let found = scan(root.path(), 100, &never);
        let files: Vec<_> = found.files.iter().map(|f| f.to_str().unwrap()).collect();
        assert_eq!(files, [".gitignore", "src/a.rs"]);
        assert!(found.directories.contains(&root.path().join("src")));
        assert!(!found.directories.contains(&root.path().join("target")));
    }

    #[test]
    fn walking_one_path_applies_the_rules_of_its_parents() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "build/out.rs");
        write(root.path(), "src/a.rs");
        write(root.path(), "src/b.rs");
        fs::write(root.path().join(".gitignore"), "build/\n").unwrap();
        let ignored = scan_path(root.path(), &root.path().join("build/out.rs"), 100, &never);
        assert!(ignored.files.is_empty());
        let one = scan_path(root.path(), &root.path().join("src/a.rs"), 100, &never);
        assert_eq!(one.files.len(), 1);
        let missing = scan_path(root.path(), &root.path().join("src/none.rs"), 100, &never);
        assert!(missing.files.is_empty());
    }

    #[test]
    fn walking_stops_at_its_bounds_and_when_cancelled() {
        let root = tempfile::tempdir().unwrap();
        for n in 0..10 {
            write(root.path(), &format!("f{n}"));
        }
        assert!(scan(root.path(), 3, &never).truncated);
        assert!(scan(root.path(), 100, &|| true).cancelled);
        let mut deep = root.path().to_owned();
        for _ in 0..MAX_DEPTH + 1 {
            deep.push("d");
        }
        fs::create_dir_all(&deep).unwrap();
        assert!(scan(root.path(), 1000, &never).truncated);
        let missing = scan(&root.path().join("gone"), 10, &never);
        assert_eq!(missing.errors.len(), 1);
    }

    #[test]
    fn changed_paths_are_classified() {
        for path in ["", "src/.gitignore", ".ignore"] {
            assert!(
                matches!(classify(Path::new(path)), Effect::Rescan),
                "{path}"
            );
        }
        // The exclude file is routed by the project that owns it, not by its name.
        for path in [
            ".git/info/exclude",
            ".git/HEAD",
            "target/debug/x",
            "a/target/b",
            ".retrowork/p.toml",
        ] {
            assert!(
                matches!(classify(Path::new(path)), Effect::Ignored),
                "{path}"
            );
        }
        assert!(matches!(classify(Path::new("src/a.rs")), Effect::Path));
    }

    #[test]
    fn admission_respects_the_bounds() {
        let project = OpenProject {
            dependencies: Vec::new(),
            name: "a".into(),
            root: "/".into(),
            generated: vec![],
        };
        let mut tree = Tree::new(&project, Arc::from(Path::new("/")));
        let limits = Limits {
            entries: 3,
            path_bytes: 6,
        };
        let names = ["a", "bb", "ccc", "d"].map(PathBuf::from);
        let added = admit(limits, (0, 0), &mut tree, names.clone());
        assert_eq!(added.len(), 3);
        assert!(tree.truncated);
        assert_eq!(used(std::slice::from_ref(&tree)), (3, 6));
        tree.remove(Path::new("bb"));
        tree.remove(Path::new("bb"));
        assert_eq!(used(std::slice::from_ref(&tree)), (2, 4));
        assert_eq!(tree.below(Path::new("ccc")).count(), 1);
    }

    #[test]
    fn candidates_must_still_be_files_inside_their_project() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write(root.path(), "src/a.rs");
        write(outside.path(), "secret.rs");
        let inside = candidate(root.path(), "src/a.rs");
        assert_eq!(
            inside.canonical_path().unwrap(),
            root.path().canonicalize().unwrap().join("src/a.rs")
        );
        std::os::unix::fs::symlink(
            outside.path().join("secret.rs"),
            root.path().join("link.rs"),
        )
        .unwrap();
        assert!(
            candidate(root.path(), "link.rs")
                .canonical_path()
                .unwrap_err()
                .contains("no longer a file")
        );
        assert!(candidate(root.path(), "src").canonical_path().is_err());
        assert!(
            candidate(root.path(), "missing.rs")
                .canonical_path()
                .unwrap_err()
                .contains("missing.rs")
        );
    }

    fn catalog(limits: Limits) -> Catalog {
        let matcher = Nucleo::new(
            nucleo::Config::DEFAULT.match_paths(),
            Arc::new(|| {}),
            Some(1),
            1,
        );
        Catalog::new(limits, matcher, None, Roots::default())
    }

    fn open(root: &Path, name: &str) -> OpenProject {
        OpenProject {
            dependencies: Vec::new(),
            name: name.into(),
            root: root.canonicalize().unwrap(),
            generated: Vec::new(),
        }
    }

    fn set(catalog: &mut Catalog, projects: &[OpenProject]) {
        assert!(catalog.set_projects(projects, false, &never));
    }

    fn change(catalog: &mut Catalog, paths: &[PathBuf]) {
        catalog.apply_changes(&paths.iter().cloned().collect(), &never);
    }

    fn files(catalog: &Catalog, project: usize) -> Vec<String> {
        catalog.trees[project]
            .files
            .iter()
            .map(|file| file.display().to_string())
            .collect()
    }

    /// Writes the files and rule files of a tree that exercises every rule source.
    fn rule_tree(root: &Path) {
        for name in [
            "a.rs",
            "keep.log",
            "drop.log",
            "build/out.rs",
            "build/keep/x.rs",
            "src/b.rs",
            "src/inner/c.rs",
            "src/inner/skip.rs",
            "only-ignore.txt",
            ".git/info/exclude",
        ] {
            write(root, name);
        }
        fs::write(
            root.join(".gitignore"),
            "*.log\n!keep.log\nbuild/\n!build/keep/\n",
        )
        .unwrap();
        fs::write(root.join("src/inner/.gitignore"), "skip.rs\n").unwrap();
        fs::write(root.join(".ignore"), "only-ignore.txt\n").unwrap();
        fs::write(root.join(".git/info/exclude"), "src/b.rs\n").unwrap();
    }

    /// Checks `scan_path` on each of `paths` against the full walk.
    fn assert_targets_agree(root: &Path, paths: &[&str]) {
        let full = scan(root, 1000, &never);
        for relative in paths {
            let found = scan_path(root, &root.join(relative), 1000, &never);
            let expected: BTreeSet<_> = full
                .files
                .iter()
                .filter(|file| file.starts_with(relative))
                .cloned()
                .collect();
            assert_eq!(found.files, expected, "{relative}");
        }
    }

    #[test]
    fn targeted_walks_agree_with_the_full_walk() {
        let root = tempfile::tempdir().unwrap();
        rule_tree(root.path());
        let root_path = root.path().canonicalize().unwrap();
        // Written by hand: a walker that applies ignore rules would leave out
        // the very paths that matter.
        assert_targets_agree(
            &root_path,
            &[
                "a.rs",
                "keep.log",
                "drop.log",
                "build",
                "build/out.rs",
                "build/keep",
                "build/keep/x.rs",
                "src",
                "src/b.rs",
                "src/inner",
                "src/inner/c.rs",
                "src/inner/skip.rs",
                "only-ignore.txt",
                "missing.rs",
            ],
        );
        let full = scan(&root_path, 1000, &never);
        let files: Vec<_> = full.files.iter().map(|f| f.to_str().unwrap()).collect();
        assert_eq!(
            files,
            [
                ".gitignore",
                ".ignore",
                "a.rs",
                "keep.log",
                "src/inner/.gitignore",
                "src/inner/c.rs"
            ]
        );
    }

    #[test]
    fn rules_above_a_repository_root_apply_to_both_walks() {
        let outer = tempfile::tempdir().unwrap();
        fs::write(outer.path().join(".gitignore"), "*.log\n").unwrap();
        for name in ["inner/.git/HEAD", "inner/x.log", "inner/y.rs"] {
            write(outer.path(), name);
        }
        let outer_path = outer.path().canonicalize().unwrap();
        let inner_path = outer_path.join("inner");
        for root in [&outer_path, &inner_path] {
            let relative = if root == &outer_path {
                "inner/x.log"
            } else {
                "x.log"
            };
            assert_targets_agree(root, &[relative, "inner", "y.rs", "inner/y.rs"]);
            assert!(
                !scan(root, 100, &never)
                    .files
                    .iter()
                    .any(|file| file.ends_with("x.log"))
            );
            let project = open(root, "p");
            let mut catalog = catalog(Limits::default());
            set(&mut catalog, &[project]);
            let before = files(&catalog, 0);
            change(&mut catalog, &[root.join(relative)]);
            assert_eq!(files(&catalog, 0), before);
        }
    }

    /// A linked worktree whose `.git` file leads to a repository in `main`,
    /// where `ex.rs` is excluded. Returns the worktree.
    fn linked_worktree(base: &Path) -> PathBuf {
        let main = base.join("main");
        let worktree = base.join("wt");
        fs::create_dir_all(main.join(".git/worktrees/w")).unwrap();
        fs::write(main.join(".git/worktrees/w/commondir"), "../..\n").unwrap();
        write(&main, ".git/info/exclude");
        fs::write(main.join(".git/info/exclude"), "ex.rs\n").unwrap();
        write(&worktree, "ex.rs");
        write(&worktree, "keep.rs");
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", main.join(".git/worktrees/w").display()),
        )
        .unwrap();
        worktree
    }

    #[test]
    fn a_linked_worktree_honours_the_common_exclude_file() {
        let base = tempfile::tempdir().unwrap();
        let worktree = linked_worktree(base.path()).canonicalize().unwrap();
        let info = base.path().join("main/.git/info").canonicalize().unwrap();
        assert_targets_agree(&worktree, &["ex.rs", "keep.rs"]);
        assert!(
            !scan(&worktree, 100, &never)
                .files
                .contains(Path::new("ex.rs"))
        );

        let mut catalog = catalog(Limits::default());
        set(&mut catalog, &[open(&worktree, "wt")]);
        assert_eq!(files(&catalog, 0), ["keep.rs"]);
        assert_eq!(
            catalog.trees[0].sources.excludes,
            std::slice::from_ref(&info)
        );
        assert!(catalog.watches.owners.contains_key(&info));
        change(&mut catalog, &[worktree.join("ex.rs")]);
        assert_eq!(files(&catalog, 0), ["keep.rs"]);

        // The exclude file lies outside the project; editing it still reaches it.
        fs::write(info.join("exclude"), "keep.rs\n").unwrap();
        change(&mut catalog, &[info.join("exclude")]);
        assert_eq!(files(&catalog, 0), ["ex.rs"]);
    }

    #[test]
    fn the_git_exclude_file_is_found_as_the_walker_finds_it() {
        let base = tempfile::tempdir().unwrap();
        let plain = base.path().join("plain");
        assert_eq!(
            git_exclude_file(&plain),
            Some(plain.join(".git/info/exclude"))
        );
        fs::create_dir_all(&plain).unwrap();
        for dot_git in ["not a git file", "gitdir: /nowhere\n"] {
            fs::write(plain.join(".git"), dot_git).unwrap();
            assert_eq!(git_exclude_file(&plain), None);
        }
        let git_dir = base.path().join("g");
        fs::create_dir_all(&git_dir).unwrap();
        fs::write(
            plain.join(".git"),
            format!("gitdir: {}\n", git_dir.display()),
        )
        .unwrap();
        fs::write(
            git_dir.join("commondir"),
            format!("{}\n", base.path().display()),
        )
        .unwrap();
        assert_eq!(
            git_exclude_file(&plain),
            Some(base.path().join("info/exclude"))
        );
        assert!(RuleSources::of(&plain).excludes.is_empty());
    }

    /// A catalog whose watcher reports the paths it sees on the returned channel.
    fn watching_catalog() -> (
        Catalog,
        std::sync::mpsc::Receiver<notify::Result<notify::Event>>,
    ) {
        let (sender, receiver) = std::sync::mpsc::channel();
        let watcher = notify::recommended_watcher(sender).unwrap();
        let matcher = Nucleo::new(
            nucleo::Config::DEFAULT.match_paths(),
            Arc::new(|| {}),
            Some(1),
            1,
        );
        (
            Catalog::new(Limits::default(), matcher, Some(watcher), Roots::default()),
            receiver,
        )
    }

    /// Everything the watcher reported for `path`, or a panic after a while.
    fn reported(
        receiver: &std::sync::mpsc::Receiver<notify::Result<notify::Event>>,
        path: &Path,
    ) -> BTreeSet<PathBuf> {
        let mut seen = BTreeSet::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !seen.contains(path) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let event = receiver
                .recv_timeout(left)
                .expect("the file was reported")
                .unwrap();
            if !matches!(event.kind, notify::EventKind::Access(_)) {
                seen.extend(event.paths);
            }
        }
        seen
    }

    /// Runs `walk_with` with a cancellation check that creates `late` in
    /// `directory` once `after` entries have been visited.
    fn creating_during<T>(
        after: usize,
        late: &Path,
        walk_with: impl FnOnce(&dyn Fn() -> bool) -> T,
    ) -> T {
        let visited = std::cell::Cell::new(0);
        walk_with(&|| {
            visited.set(visited.get() + 1);
            if visited.get() == after {
                fs::write(late, "text").unwrap();
            }
            false
        })
    }

    #[test]
    fn a_file_created_while_the_project_is_read_is_not_missed() {
        let root = tempfile::tempdir().unwrap();
        for n in 0..6 {
            write(root.path(), &format!("f{n}.rs"));
        }
        let project = open(root.path(), "alpha");
        let late = project.root.join("late.rs");
        let (mut catalog, receiver) = watching_catalog();
        // The root is listed at the first entry; this file arrives afterwards.
        let read = creating_during(4, &late, |cancelled| {
            catalog.set_projects(std::slice::from_ref(&project), false, cancelled)
        });
        assert!(read);
        let seen = reported(&receiver, &late);
        catalog.apply_changes(&seen, &never);
        assert!(files(&catalog, 0).contains(&"late.rs".to_owned()));
    }

    #[test]
    fn a_file_created_in_a_directory_found_by_a_rescan_is_not_missed() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "a/one.rs");
        let project = open(root.path(), "alpha");
        let (mut catalog, receiver) = watching_catalog();
        assert!(catalog.set_projects(std::slice::from_ref(&project), false, &never));
        for n in 0..6 {
            write(&project.root, &format!("fresh/f{n}.rs"));
        }
        let late = project.root.join("fresh/late.rs");
        let rescanned = creating_during(5, &late, |cancelled| catalog.rescan(cancelled));
        assert!(rescanned);
        let seen = reported(&receiver, &late);
        catalog.apply_changes(&seen, &never);
        assert!(files(&catalog, 0).contains(&"fresh/late.rs".to_owned()));
    }

    #[test]
    fn a_cancelled_read_leaves_no_watch_behind() {
        let (old, new) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write(old.path(), "a/one.rs");
        write(new.path(), ".git/info/exclude");
        for n in 0..6 {
            write(new.path(), &format!("b/f{n}.rs"));
        }
        let mut catalog = catalog(Limits::default());
        set(&mut catalog, &[open(old.path(), "old")]);
        let owned = catalog.watches.owners.clone();
        let visited = std::cell::Cell::new(0);
        let stop_late = || {
            visited.set(visited.get() + 1);
            visited.get() > 3
        };
        let both = [open(old.path(), "old"), open(new.path(), "new")];
        assert!(!catalog.set_projects(&both, false, &stop_late));
        assert_eq!(catalog.watches.owners, owned);

        visited.set(0);
        write(old.path(), "c/two.rs");
        assert!(!catalog.rescan(&stop_late));
        assert_eq!(catalog.watches.owners, owned);
    }

    #[test]
    fn a_targeted_walk_visits_only_its_target() {
        let root = tempfile::tempdir().unwrap();
        for n in 0..1000 {
            write(root.path(), &format!("wide/sibling{n}.rs"));
        }
        write(root.path(), "wide/target.rs");
        let root_path = root.path().canonicalize().unwrap();
        let found = scan_path(&root_path, &root_path.join("wide/target.rs"), 2, &never);
        assert!(!found.truncated);
        assert_eq!(found.files.len(), 1);
        let all = scan_path(&root_path, &root_path.join("wide"), 2, &never);
        assert!(all.truncated);
        assert!(scan_path(&root_path, &root_path.join("wide/target.rs"), 2, &|| true).cancelled);
    }

    #[test]
    fn a_targeted_walk_respects_depth_and_links() {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let mut deep = root_path.clone();
        for _ in 0..MAX_DEPTH + 2 {
            deep.push("d");
        }
        fs::create_dir_all(&deep).unwrap();
        assert!(scan_path(&root_path, &deep, 100, &never).truncated);
        write(&root_path, "src/a.rs");
        std::os::unix::fs::symlink("src/a.rs", root_path.join("link.rs")).unwrap();
        assert!(
            scan_path(&root_path, &root_path.join("link.rs"), 100, &never)
                .files
                .is_empty()
        );
    }

    #[test]
    fn files_changed_in_overlapping_projects_reach_every_project() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "outer.rs");
        write(root.path(), "inner/old.rs");
        let projects = [
            open(root.path(), "outer"),
            open(&root.path().join("inner"), "inner"),
        ];
        let mut catalog = catalog(Limits::default());
        set(&mut catalog, &projects);
        let created = projects[1].root.join("new.rs");
        fs::write(&created, "text").unwrap();
        change(&mut catalog, std::slice::from_ref(&created));
        assert!(files(&catalog, 0).contains(&"inner/new.rs".to_owned()));
        assert!(files(&catalog, 1).contains(&"new.rs".to_owned()));
        fs::remove_file(&created).unwrap();
        change(&mut catalog, &[created]);
        assert_eq!(files(&catalog, 0), ["inner/old.rs", "outer.rs"]);
        assert_eq!(files(&catalog, 1), ["old.rs"]);
    }

    #[test]
    fn a_shared_directory_stays_watched_until_its_last_project_closes() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "inner/old.rs");
        let outer = open(root.path(), "outer");
        let inner = open(&root.path().join("inner"), "inner");
        let shared = inner.root.clone();
        let mut catalog = catalog(Limits::default());
        set(&mut catalog, &[outer.clone(), inner.clone()]);
        assert_eq!(catalog.watches.owners[&shared], 2);

        set(&mut catalog, std::slice::from_ref(&inner));
        assert_eq!(catalog.watches.owners[&shared], 1);
        let created = shared.join("after.rs");
        fs::write(&created, "text").unwrap();
        change(&mut catalog, &[created]);
        assert_eq!(files(&catalog, 0), ["after.rs", "old.rs"]);

        set(&mut catalog, &[outer.clone(), inner]);
        set(&mut catalog, &[outer]);
        assert_eq!(catalog.watches.owners[&shared], 1);
        let created = shared.join("again.rs");
        fs::write(&created, "text").unwrap();
        change(&mut catalog, &[created]);
        assert!(files(&catalog, 0).contains(&"inner/again.rs".to_owned()));

        set(&mut catalog, &[]);
        assert!(catalog.watches.owners.is_empty());
    }

    #[test]
    fn new_directories_never_exceed_the_watch_limit() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "a.rs");
        let limits = Limits {
            entries: 4,
            path_bytes: 1000,
        };
        let project = open(root.path(), "alpha");
        let mut catalog = catalog(limits);
        set(&mut catalog, std::slice::from_ref(&project));
        for batch in 0..5 {
            let mut created = Vec::new();
            for n in 0..2 {
                let directory = project.root.join(format!("empty{batch}-{n}"));
                fs::create_dir(&directory).unwrap();
                created.push(directory);
            }
            change(&mut catalog, &created);
            assert!(catalog.trees[0].directories.len() <= limits.entries);
        }
        assert_eq!(catalog.trees[0].directories.len(), limits.entries);
        assert!(catalog.truncated());
        let sources = catalog.trees[0].sources.directories().count();
        assert_eq!(catalog.watches.owners.len(), limits.entries + sources);
    }

    #[test]
    fn editing_the_git_exclude_file_hides_files_without_a_refresh() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "a.rs");
        write(root.path(), "b.rs");
        write(root.path(), ".git/info/exclude");
        let project = open(root.path(), "alpha");
        let mut catalog = catalog(Limits::default());
        set(&mut catalog, std::slice::from_ref(&project));
        assert_eq!(files(&catalog, 0), ["a.rs", "b.rs"]);
        let rules = project.root.join(".git/info");
        assert!(catalog.watches.owners.contains_key(&rules));
        assert!(!catalog.trees[0].directories.contains(&rules));

        let exclude = rules.join("exclude");
        fs::write(&exclude, "b.rs\n").unwrap();
        change(&mut catalog, &[exclude]);
        assert_eq!(files(&catalog, 0), ["a.rs"]);
        set(&mut catalog, &[]);
        assert!(catalog.watches.owners.is_empty());
    }

    #[test]
    fn a_rules_directory_created_later_is_watched_after_a_rescan() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "a.rs");
        let project = open(root.path(), "alpha");
        let mut catalog = catalog(Limits::default());
        set(&mut catalog, std::slice::from_ref(&project));
        assert!(catalog.trees[0].sources.excludes.is_empty());
        write(root.path(), ".git/info/exclude");
        assert!(catalog.rescan(&never));
        let rules = project.root.join(".git/info");
        assert_eq!(
            catalog.trees[0].sources.excludes,
            std::slice::from_ref(&rules)
        );
        fs::remove_dir_all(project.root.join(".git")).unwrap();
        assert!(catalog.rescan(&never));
        assert!(catalog.trees[0].sources.excludes.is_empty());
        assert!(!catalog.watches.owners.contains_key(&rules));
    }

    #[test]
    fn a_replacement_project_is_admitted_into_the_space_the_old_one_frees() {
        let (old, new) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for name in ["a", "b", "c"] {
            write(old.path(), name);
            write(new.path(), name);
        }
        let limits = Limits {
            entries: 4,
            path_bytes: 1000,
        };
        let mut catalog = catalog(limits);
        set(&mut catalog, &[open(old.path(), "old")]);
        set(&mut catalog, &[open(new.path(), "new")]);
        assert_eq!(files(&catalog, 0), ["a", "b", "c"]);
        assert!(!catalog.truncated());
        set(
            &mut catalog,
            &[open(new.path(), "new"), open(old.path(), "old")],
        );
        assert!(catalog.truncated(), "a staying project keeps its space");
    }

    #[test]
    fn only_the_first_line_of_git_metadata_is_read_and_it_must_be_short() {
        let base = tempfile::tempdir().unwrap();
        let file = base.path().join("metadata");
        let tail = "x\n".repeat(2 << 20);
        fs::write(&file, format!("gitdir: /somewhere\r\n{tail}")).unwrap();
        assert_eq!(first_line(&file).as_deref(), Some("gitdir: /somewhere"));
        fs::write(&file, "only line").unwrap();
        assert_eq!(first_line(&file).as_deref(), Some("only line"));
        fs::write(&file, "\n").unwrap();
        assert_eq!(first_line(&file).as_deref(), Some(""));
        fs::write(&file, "").unwrap();
        assert_eq!(first_line(&file), None);
        fs::write(&file, [0xff, b'\n']).unwrap();
        assert_eq!(first_line(&file), None);
        assert_eq!(first_line(&base.path().join("missing")), None);
        let long = "a".repeat(MAX_METADATA_LINE as usize);
        fs::write(&file, format!("{long}\n{tail}")).unwrap();
        assert_eq!(first_line(&file), None);
        fs::write(&file, &long).unwrap();
        assert_eq!(first_line(&file), None);
    }

    #[test]
    fn a_worktree_with_oversized_metadata_has_no_exclude_file() {
        let base = tempfile::tempdir().unwrap();
        let worktree = linked_worktree(base.path());
        let tail = "x\n".repeat(2 << 20);
        let git_file = fs::read_to_string(worktree.join(".git")).unwrap();
        fs::write(worktree.join(".git"), format!("{git_file}{tail}")).unwrap();
        assert!(git_exclude_file(&worktree).is_some());
        let common = base.path().join("main/.git/worktrees/w/commondir");
        fs::write(&common, format!("{}{tail}", "../..".repeat(1500))).unwrap();
        assert_eq!(git_exclude_file(&worktree), None);
    }

    /// `repo/crate` is the only open project; `repo/.gitignore` hides its `private.rs`.
    fn child_of_a_repository(rule_file: &str, rule: &str) -> (tempfile::TempDir, PathBuf) {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "crate/private.rs");
        write(repo.path(), "crate/public.rs");
        let rule_file = repo.path().join(rule_file);
        fs::create_dir_all(rule_file.parent().unwrap()).unwrap();
        fs::write(rule_file, rule).unwrap();
        let child = repo.path().canonicalize().unwrap().join("crate");
        (repo, child)
    }

    #[test]
    fn rules_inherited_from_above_the_project_follow_their_files() {
        for (rule_file, rule) in [
            (".gitignore", "private.rs\n"),
            (".ignore", "private.rs\n"),
            (".git/info/exclude", "private.rs\n"),
        ] {
            let (repo, child) = child_of_a_repository(rule_file, rule);
            let project = open(&child, "crate");
            let mut catalog = catalog(Limits::default());
            set(&mut catalog, std::slice::from_ref(&project));
            assert_eq!(files(&catalog, 0), ["public.rs"], "{rule_file}");

            let changed = repo.path().canonicalize().unwrap().join(rule_file);
            fs::write(&changed, "").unwrap();
            change(&mut catalog, std::slice::from_ref(&changed));
            assert_eq!(
                files(&catalog, 0),
                ["private.rs", "public.rs"],
                "{rule_file}"
            );
            fs::write(&changed, rule).unwrap();
            change(&mut catalog, std::slice::from_ref(&changed));
            assert_eq!(files(&catalog, 0), ["public.rs"], "{rule_file}");
        }
    }

    #[test]
    fn unrelated_events_above_the_project_change_nothing() {
        let (repo, child) = child_of_a_repository(".gitignore", "private.rs\n");
        let parent = repo.path().canonicalize().unwrap();
        let mut catalog = catalog(Limits::default());
        set(&mut catalog, &[open(&child, "crate")]);
        assert!(catalog.flush());
        let before = files(&catalog, 0);
        fs::write(parent.join("notes.txt"), "text").unwrap();
        fs::write(parent.join("exclude"), "text").unwrap();
        let unrelated = [
            parent.join("notes.txt"),
            parent.join("exclude"),
            PathBuf::from("/nowhere/.gitignore"),
        ];
        change(&mut catalog, &unrelated);
        assert!(!catalog.fill_again && !catalog.changed);
        assert_eq!(files(&catalog, 0), before);
    }

    #[test]
    fn inherited_rule_directories_are_watched_while_their_project_is_open() {
        let (repo, child) = child_of_a_repository(".git/info/exclude", "private.rs\n");
        let parent = repo.path().canonicalize().unwrap();
        let mut catalog = catalog(Limits::default());
        set(&mut catalog, &[open(&child, "crate")]);
        for directory in [&parent, &parent.join(".git/info")] {
            assert_eq!(catalog.watches.owners[directory], 1, "{directory:?}");
        }
        // Two projects below one parent share its watch until the last closes.
        write(&parent, "other/o.rs");
        let (crate_project, other) = (open(&child, "crate"), open(&parent.join("other"), "other"));
        set(&mut catalog, &[crate_project.clone(), other.clone()]);
        assert_eq!(catalog.watches.owners[&parent], 2);
        set(&mut catalog, &[other]);
        assert_eq!(catalog.watches.owners[&parent], 1);
        set(&mut catalog, &[]);
        assert!(catalog.watches.owners.is_empty());

        // A cancelled read takes none of them.
        assert!(!catalog.set_projects(&[crate_project], false, &|| true));
        assert!(catalog.watches.owners.is_empty());
    }

    #[test]
    fn a_rescan_follows_changed_rule_sources() {
        let (repo, child) = child_of_a_repository(".gitignore", "private.rs\n");
        let parent = repo.path().canonicalize().unwrap();
        let mut catalog = catalog(Limits::default());
        set(&mut catalog, &[open(&child, "crate")]);
        assert_eq!(catalog.watches.owners.get(&parent.join(".git/info")), None);
        write(&parent, ".git/info/exclude");
        assert!(catalog.rescan(&never));
        assert_eq!(catalog.watches.owners[&parent.join(".git/info")], 1);
        assert!(!catalog.rescan(&|| true));
        assert_eq!(catalog.watches.owners[&parent.join(".git/info")], 1);
        fs::remove_dir_all(parent.join(".git")).unwrap();
        assert!(catalog.rescan(&never));
        assert!(
            !catalog
                .watches
                .owners
                .contains_key(&parent.join(".git/info"))
        );
    }

    #[test]
    fn inherited_rule_changes_reach_a_real_watcher() {
        let (repo, child) = child_of_a_repository(".gitignore", "private.rs\n");
        let (mut catalog, receiver) = watching_catalog();
        set(&mut catalog, &[open(&child, "crate")]);
        let rule_file = repo.path().canonicalize().unwrap().join(".gitignore");
        fs::write(&rule_file, "").unwrap();
        let seen = reported(&receiver, &rule_file);
        catalog.apply_changes(&seen, &never);
        assert_eq!(files(&catalog, 0), ["private.rs", "public.rs"]);
    }

    #[test]
    fn only_paths_that_can_matter_to_a_project_are_kept() {
        let roots = [PathBuf::from("/work/repo/crate")];
        for kept in [
            "/work/repo/crate/src/lib.rs",
            "/work/repo/crate",
            "/work/repo/.gitignore",
            "/work/.ignore",
            "/anywhere/info/exclude",
        ] {
            assert!(concerns_a_project(&roots, Path::new(kept)), "{kept}");
        }
        for dropped in ["/work/repo/notes.txt", "/work/repo/crate2/a.rs", "/tmp/x"] {
            assert!(!concerns_a_project(&roots, Path::new(dropped)), "{dropped}");
        }
        assert!(!concerns_a_project(&[], Path::new("/work/repo/crate/a.rs")));
    }

    #[test]
    fn a_project_counts_for_events_from_before_its_first_watch_until_it_closes() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "a/one.rs");
        let project = open(root.path(), "alpha");
        let roots = Roots::default();
        let matcher = Nucleo::new(
            nucleo::Config::DEFAULT.match_paths(),
            Arc::new(|| {}),
            Some(1),
            1,
        );
        let mut catalog = Catalog::new(Limits::default(), matcher, None, roots.clone());
        let held = || roots.lock().unwrap().clone();

        assert!(!catalog.set_projects(std::slice::from_ref(&project), false, &|| true));
        assert!(held().is_empty(), "a cancelled read registers nothing");
        let registered = std::cell::Cell::new(Vec::new());
        // The cancellation check runs after the root's first directory is announced.
        let peek = || {
            registered.set(held());
            false
        };
        set_with(&mut catalog, &project, &peek);
        assert_eq!(registered.take(), std::slice::from_ref(&project.root));
        assert_eq!(held(), std::slice::from_ref(&project.root));
        set(&mut catalog, &[]);
        assert!(held().is_empty());
    }

    fn set_with(catalog: &mut Catalog, project: &OpenProject, cancelled: &dyn Fn() -> bool) {
        assert!(catalog.set_projects(std::slice::from_ref(project), false, cancelled));
    }

    #[test]
    fn reaching_a_bound_is_a_change_even_though_no_file_was_added() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "a.rs");
        let limits = Limits {
            entries: 100,
            path_bytes: "a.rs".len(),
        };
        let project = open(root.path(), "alpha");
        let mut catalog = catalog(limits);
        set(&mut catalog, std::slice::from_ref(&project));
        assert!(catalog.flush());
        assert!(!catalog.flush(), "nothing happened since");
        let extra = project.root.join("b.rs");
        fs::write(&extra, "text").unwrap();
        change(&mut catalog, std::slice::from_ref(&extra));
        assert_eq!(files(&catalog, 0), ["a.rs"]);
        assert!(catalog.truncated());
        assert!(catalog.flush(), "the summary line now shows the limit");
        change(&mut catalog, std::slice::from_ref(&extra));
        assert!(
            !catalog.flush(),
            "the same rejection again shows nothing new"
        );
    }
}
