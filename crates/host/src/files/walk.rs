//! Goes through folders without what their ignore files leave out.

use std::{
    borrow::Cow,
    ffi::OsStr,
    fmt,
    io::{self, BufRead as _, BufReader, Read as _},
    iter,
    path::{Path, PathBuf},
    sync::Arc,
    vec,
};

use ignore::{
    Match,
    gitignore::{Gitignore, GitignoreBuilder},
};

use super::{Entry, Files, Kind};

/// The files with rules for their folder and all below it. What the first one says counts
/// more.
pub const RULE_FILES: [&str; 2] = [".ignore", ".gitignore"];
/// The file with rules that a clone of a repository does not share with others.
pub const EXCLUDE_FILE: &str = "exclude";

/// The most bytes that are read of a file with rules.
const MAX_RULES: u64 = 1024 * 1024;
/// The most bytes in a line that names a folder of Git.
const MAX_LINE: u64 = 4096;

/// What the ignore files in a folder and in those above it say.
///
/// They count across the borders of repositories. The settings of the user do not count, so
/// the same files are left out on every computer.
#[derive(Clone, Default)]
pub struct Rules(Option<Arc<Level>>);

/// The rules in one folder.
struct Level {
    /// Those of `.ignore`, of `.gitignore` and of the file that is not shared. What comes
    /// first counts more.
    rules: [Gitignore; 3],
    above: Rules,
}

impl Rules {
    /// The rules for what is in `folder`, whose path has no links.
    pub fn of(files: &Files, folder: &Path) -> Self {
        let mut folders: Vec<_> = folder.ancestors().collect();
        folders.reverse();
        let begin = Self::default();
        (folders.into_iter()).fold(begin, |above, folder| above.inside(files, folder, |_| true))
    }

    /// The rules for what is in `folder`, which these rules are about. `has` says which names
    /// can be there.
    fn inside(&self, files: &Files, folder: &Path, has: impl Fn(&str) -> bool) -> Self {
        let read = |path: PathBuf| rules(files, folder, &path);
        let [ignore, git] = RULE_FILES.map(|name| {
            let file = has(name).then(|| folder.join(name));
            file.and_then(read)
        });
        let exclude = has(".git").then(|| exclude_file(files, folder)).flatten();
        let rules = [ignore, git, exclude.and_then(read)];
        if rules.iter().all(Option::is_none) {
            return self.clone();
        }
        let level = Level {
            rules: rules.map(|rules| rules.unwrap_or_else(Gitignore::empty)),
            above: self.clone(),
        };
        Self(Some(Arc::new(level)))
    }

    /// Whether the rules leave out what is at `path`. They say so only about the path itself
    /// and not about the folders that it is in.
    pub fn hide(&self, path: &Path, is_folder: bool) -> bool {
        self.decide(path, is_folder) == Some(true)
    }

    /// Whether `path` is left out. `None` if no rule is about it.
    fn decide(&self, path: &Path, is_folder: bool) -> Option<bool> {
        let level = |rules: &Self| rules.0.clone();
        let levels: Vec<_> = iter::successors(level(self), |below| level(&below.above)).collect();
        (0..3).find_map(|kind| {
            // The rule that is next to the path counts.
            levels
                .iter()
                .find_map(|level| match level.rules[kind].matched(path, is_folder) {
                    Match::None => None,
                    Match::Ignore(_) => Some(true),
                    Match::Whitelist(_) => Some(false),
                })
        })
    }
}

/// The rules of `folder` in the file at `path`. A line that is no rule counts as none.
fn rules(files: &Files, folder: &Path, path: &Path) -> Option<Gitignore> {
    let mut bytes = Vec::new();
    let file = files.open(path).ok()?;
    file.take(MAX_RULES).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut builder = GitignoreBuilder::new(folder);
    for line in text.trim_start_matches('\u{feff}').lines() {
        let _ = builder.add_line(None, line);
    }
    builder.build().ok().filter(|rules| !rules.is_empty())
}

/// The file with the rules of `folder` that are not shared, if it is the folder of a
/// repository. That of a linked worktree is in the repository it belongs to.
pub fn exclude_file(files: &Files, folder: &Path) -> Option<PathBuf> {
    let git = folder.join(".git");
    let shared = if files.metadata(&git).ok()?.is_file() {
        let own = first_line(files, &git)?;
        let own = folder.join(own.strip_prefix("gitdir: ")?);
        let shared = first_line(files, &own.join("commondir"))?;
        if shared.starts_with('.') {
            own.join(shared)
        } else {
            shared.into()
        }
    } else {
        git
    };
    Some(shared.join("info").join(EXCLUDE_FILE))
}

/// The first line of a file without its end. `None` for one that is no text or too long,
/// and then the rest of the file is not read.
fn first_line(files: &Files, path: &Path) -> Option<String> {
    let mut reader = BufReader::new(files.open(path).ok()?.take(MAX_LINE));
    let mut line = String::new();
    let count = reader.read_line(&mut line).ok()?;
    let is_cut = !line.ends_with('\n') && reader.get_ref().limit() == 0;
    (count > 0 && !is_cut).then(|| line.trim_end_matches(['\r', '\n']).to_owned())
}

/// Whether rules leave out `path`, or a folder that it is in. They are not asked about
/// `root` and what is above it, which has a path without links.
pub fn is_left_out(files: &Files, root: &Path, path: &Path, is_folder: bool) -> bool {
    let Ok(below) = path.strip_prefix(root) else {
        return false;
    };
    let mut rules = Rules::of(files, root);
    let mut path = root.to_owned();
    let mut names = below.components().peekable();
    while let Some(name) = names.next() {
        path.push(name);
        let is_last = names.peek().is_none();
        if rules.hide(&path, is_folder || !is_last) {
            return true;
        }
        if !is_last {
            rules = rules.inside(files, &path, |_| true);
        }
    }
    false
}

/// Something that a [`Walk`] came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// Its path, which begins as the walk was told.
    pub path: PathBuf,
    /// What it is. Links are not followed, except the one that a walk begins with.
    pub kind: Kind,
    /// How many folders down it is. The one that the walk began with has 0.
    pub depth: usize,
}

impl Found {
    /// The name without the folder.
    pub fn name(&self) -> &OsStr {
        self.path.file_name().unwrap_or_default()
    }

    /// Whether it is a regular file.
    pub fn is_file(&self) -> bool {
        self.kind == Kind::File
    }

    /// Whether it is a folder.
    pub fn is_folder(&self) -> bool {
        self.kind == Kind::Folder
    }
}

/// A folder that could not be read, or only in part.
#[derive(Debug)]
pub struct Unread {
    /// The path of the folder.
    pub path: PathBuf,
    /// Why.
    pub error: io::Error,
}

impl fmt::Display for Unread {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.path.display(), self.error)
    }
}

impl std::error::Error for Unread {}

/// Goes through a folder and all below it, without what ignore files leave out.
///
/// A folder comes before what is in it, and names come in their order. A folder is read
/// only when what comes after it is asked for, so whoever follows its changes from then on
/// misses none.
pub struct Walk<'a> {
    files: &'a Files,
    start: PathBuf,
    /// The path of the start without links, if that is another one.
    real: Option<PathBuf>,
    max_depth: usize,
    with_dots: bool,
    is_wanted: Box<dyn Fn(&Found) -> bool + 'a>,
    has_begun: bool,
    /// The folder to read next.
    entered: Option<PathBuf>,
    /// The folders that the walk is in.
    open: Vec<Folder>,
}

struct Folder {
    path: PathBuf,
    rules: Rules,
    entries: vec::IntoIter<Entry>,
}

impl<'a> Walk<'a> {
    /// Begins at the folder `start`, which counts also if a rule leaves it out.
    pub fn new(files: &'a Files, start: &Path) -> Self {
        let real = files.canonicalize(start).ok();
        Self {
            files,
            start: start.to_owned(),
            real: real.filter(|real| real != start),
            max_depth: usize::MAX,
            with_dots: true,
            is_wanted: Box::new(|_| true),
            has_begun: false,
            entered: None,
            open: Vec::new(),
        }
    }

    /// Leaves out names that begin with a dot, unless a rule lets them in.
    pub fn without_dots(mut self) -> Self {
        self.with_dots = false;
        self
    }

    /// Goes at most this many folders down.
    pub fn max_depth(mut self, depth: usize) -> Self {
        self.max_depth = depth;
        self
    }

    /// Leaves out what does not pass the test, with all below it. The start is not tested.
    pub fn only(mut self, is_wanted: impl Fn(&Found) -> bool + 'a) -> Self {
        self.is_wanted = Box::new(is_wanted);
        self
    }

    /// The path that rules know something by.
    fn real<'b>(&self, path: &'b Path) -> Cow<'b, Path> {
        let real = self.real.as_ref();
        let real = real.and_then(|real| Some(real.join(path.strip_prefix(&self.start).ok()?)));
        real.map_or(Cow::Borrowed(path), Cow::Owned)
    }

    /// Reads a folder. What was read counts also if there is more that cannot be.
    fn enter(&mut self, path: PathBuf) -> Option<Unread> {
        let mut entries = Vec::new();
        let mut problem = None;
        match self.files.read_dir(&path) {
            Ok(listed) => {
                for entry in listed {
                    match entry {
                        Ok(entry) => entries.push(entry),
                        Err(error) => problem = Some(error),
                    }
                }
            }
            Err(error) => problem = Some(error),
        }
        entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        let rules = {
            let real = self.real(&path);
            let above = match self.open.last() {
                Some(folder) => folder.rules.clone(),
                None => (real.parent()).map_or_else(Rules::default, |up| Rules::of(self.files, up)),
            };
            let has = |name: &str| {
                (entries.binary_search_by(|entry| entry.name.as_os_str().cmp(name.as_ref())))
                    .is_ok()
            };
            above.inside(self.files, &real, has)
        };
        self.open.push(Folder {
            path: path.clone(),
            rules,
            entries: entries.into_iter(),
        });
        problem.map(|error| Unread { path, error })
    }

    /// Whether it is left out, by its name, by a rule or by the test.
    fn is_left_out(&self, found: &Found, rules: &Rules) -> bool {
        let has_dot = || found.name().as_encoded_bytes().starts_with(b".");
        let by_rule = rules.decide(&self.real(&found.path), found.is_folder());
        by_rule.unwrap_or_else(|| !self.with_dots && has_dot()) || !(self.is_wanted)(found)
    }
}

impl Iterator for Walk<'_> {
    type Item = Result<Found, Unread>;

    fn next(&mut self) -> Option<Self::Item> {
        if !self.has_begun {
            self.has_begun = true;
            let path = self.start.clone();
            let kind = match self.files.metadata(&path) {
                Ok(found) => found.kind,
                Err(error) => return Some(Err(Unread { path, error })),
            };
            let depth = 0;
            self.entered = (kind == Kind::Folder && self.max_depth > 0).then(|| path.clone());
            return Some(Ok(Found { path, kind, depth }));
        }
        if let Some(path) = self.entered.take()
            && let Some(problem) = self.enter(path)
        {
            return Some(Err(problem));
        }
        loop {
            let depth = self.open.len();
            let folder = self.open.last_mut()?;
            let Some(entry) = folder.entries.next() else {
                self.open.pop();
                continue;
            };
            let found = Found {
                path: folder.path.join(entry.name),
                kind: entry.kind,
                depth,
            };
            if self.is_left_out(&found, &self.open[depth - 1].rules) {
                continue;
            }
            if found.is_folder() && depth < self.max_depth {
                self.entered = Some(found.path.clone());
            }
            return Some(Ok(found));
        }
    }
}
