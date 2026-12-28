//! Code that the assistant reviews on request: which files a project has, what
//! the user can choose of them, and how that is put as questions.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fmt::Write as _,
    ops::{Bound, Range},
    path::{Path, PathBuf},
    sync::Arc,
};

use nucleo::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};
use retrowork_editor::MAX_SOURCE_BYTES;
use retrowork_host::{
    RawPath,
    files::{Files, Kind, walk::Walk},
    place::Place,
    work::{Link, Lost, Never, Question, Work},
};
use retrowork_platform::{ChooserRow, RowKind};
use ropey::Rope;
use serde::{Deserialize, Serialize};

use crate::{ask::UNSAVED, pane::lines, review::write_made, store::Home, thread::Thread};

/// The most files that are listed.
const MAX_FILES: usize = 20_000;
/// The most entries that match a typed text.
const MAX_MATCHES: usize = 200;
/// How much text one question has, in bytes. A larger file has one for itself.
const PART: u64 = 100 * 1024;
/// Larger files are left out. A model could not look at anything else beside
/// one, and most of them were not written by hand.
const MAX_FILE: u64 = 300 * 1024;
/// The most remarks that all questions of a review ask for together, and the
/// most that one asks for.
const MAX_REMARKS: (usize, usize) = (100, 5);
/// The length of a line, in bytes, to tell the price of some lines.
const LINE: u64 = 40;
/// The model whose price is known.
pub(crate) const PRICED: &str = "Claude (sonnet)";
/// What a question costs with it, as measured with files of 4 to 115 KB: a part
/// that is always the same, and one for each kilobyte of text.
const PRICE: (f64, f64) = (0.05, 0.0023);

/// Files with these endings are code. Others can hold secrets, so they are only
/// sent if the user chooses one of them by itself.
const ENDINGS: [&str; 50] = [
    "bash", "c", "cc", "cjs", "clj", "cpp", "cs", "cts", "cxx", "dart", "erl", "ex", "exs", "fish",
    "fs", "glsl", "go", "h", "hh", "hpp", "hs", "hxx", "java", "jl", "js", "jsx", "kt", "kts",
    "lua", "m", "mjs", "ml", "mli", "mm", "mts", "nim", "php", "pl", "pm", "proto", "py", "pyi",
    "rb", "rs", "scala", "sh", "sql", "swift", "ts", "tsx",
];
/// Folders with code that others wrote, or that programs made.
const NOT_OWN: [&str; 3] = ["node_modules", "target", "vendor"];

const INSTRUCTIONS: &str = "\
You review code for the programmer who wrote it. They read your remarks beside the code, and \
decide and edit themselves.

Report what they would want to fix: behaviour that is wrong, a case that is not handled, an error \
that gets lost, a race, a leak, a security hole. Report nothing else: no style, no names, no \
praise, no summary, no wishes, and nothing that a compiler or a linter finds. A document counts \
only if it leads its readers to a mistake.

Make sure of each problem before you report it. Read what the code calls, what calls it and its \
tests with your tools, and think of a case in which it goes wrong. Leave out what you cannot \
confirm. Much code is right as it is; then there are no remarks.

A remark says in one to three sentences what goes wrong in which case. It is Markdown. Name other \
places as links with the path from the folder of the project and the line, such as \
[src/main.rs:12](src/main.rs:12). It is about the files that you were given, and its lines are as \
few as possible.";

/// What the assistant is to do in a review that has this many questions.
pub(crate) fn instructions(questions: usize) -> String {
    let (all, most) = MAX_REMARKS;
    let most = (all / questions.max(1)).clamp(1, most);
    let limit = match most {
        1 => "Give at most one remark, the most important one.".to_owned(),
        _ => format!("Give at most {most} remarks, the most important ones."),
    };
    format!("{INSTRUCTIONS} {limit}")
}

/// Something that the user can have reviewed. Paths start from the root of the
/// home and have `/` between their parts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Subject {
    /// Some rows of a file.
    Rows(String, Range<usize>),
    /// A file.
    File(String),
    /// Everything below a folder. Files beside it that have its name belong to
    /// it: `git.rs` and what is in `git` are one module.
    Folder(String),
}

impl AsRef<str> for Subject {
    fn as_ref(&self) -> &str {
        let (Self::Rows(path, _) | Self::File(path) | Self::Folder(path)) = self;
        path
    }
}

impl Subject {
    /// How messages call it.
    pub(crate) fn name(&self) -> String {
        match self {
            Self::Rows(path, rows) => format!("{path}:{}-{}", rows.start + 1, rows.end),
            Self::File(path) => path.clone(),
            Self::Folder(path) if path.is_empty() => "the project".into(),
            Self::Folder(path) => format!("{path}/"),
        }
    }
}

/// Finds the code of the project around a file or folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ListCode {
    pub(crate) at: RawPath,
    /// The open project around it, and what is not its own code.
    pub(crate) project: Option<PathBuf>,
    pub(crate) skipped: Vec<PathBuf>,
    /// The roots of the open projects.
    pub(crate) projects: Arc<[PathBuf]>,
}

impl Work for ListCode {
    const NAME: &'static str = "list the code of a project";
    type Request = Never;
    type Event = Never;
    type Answer = Result<Listing, String>;

    fn run(self, place: &Place, link: &Link<Never, Never>) -> Self::Answer {
        let files = place.files();
        let at = (files.canonicalize(&self.at)).unwrap_or_else(|_| self.at.clone().into());
        let folder = if files.is_dir(&at) {
            Some(&*at)
        } else {
            at.parent()
        };
        let home = Home::find(files, folder.unwrap_or(&at), &self.projects);
        let is_over = || link.is_over();
        Ok(Listing::new(
            files,
            home,
            &at,
            self.project.as_deref(),
            &self.skipped,
            is_over,
        ))
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// The files of a project that have code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Listing {
    /// Where the comments on the files belong.
    pub(crate) home: Home,
    /// The folder of the project. It is empty if that is the root of the home.
    top: String,
    /// The sizes of the files in bytes, by their paths.
    files: BTreeMap<String, u64>,
    /// Whether there are more.
    is_cut: bool,
    /// The file or folder that the user points at.
    at: String,
    /// The size of that file, also if it has no code.
    size: Option<u64>,
}

/// A review of some code, as questions.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Parts {
    /// The files that each question is about.
    pub(crate) questions: Vec<Vec<String>>,
    /// How many files are too large.
    pub(crate) left_out: usize,
    /// How much text there is, in bytes.
    size: u64,
}

impl Parts {
    /// About what the answers are worth in US dollars if that is known, or how
    /// much text there is.
    fn price(&self, is_priced: bool) -> String {
        let kilobytes = self.size as f64 / 1024.;
        if is_priced {
            let (question, kilobyte) = PRICE;
            let price = question * self.questions.len() as f64 + kilobyte * kilobytes;
            format!("about {}", dollars(price))
        } else {
            format!("{} KB", kilobytes.ceil())
        }
    }
}

impl Listing {
    /// Looks through the `project` around the file or folder `at`, or through all
    /// of its `home` if there is none. Leaves out what Git ignores, repositories
    /// in the project, which have comments of their own, and what is `skipped`.
    /// Files are missing if it `is_over` before the end.
    fn new(
        files: &Files,
        home: Home,
        at: &Path,
        project: Option<&Path>,
        skipped: &[PathBuf],
        is_over: impl Fn() -> bool,
    ) -> Self {
        let project = project.filter(|project| project.starts_with(&home.root));
        let folder = project.unwrap_or(&home.root).to_owned();
        let walk = Walk::new(files, &folder).without_dots().only(|found| {
            let is_other = || {
                NOT_OWN.iter().any(|name| found.name() == *name)
                    || skipped.iter().any(|path| *path == found.path)
                    || files.exists(&found.path.join(".git"))
            };
            !found.is_folder() || !is_other()
        });
        let mut found = (walk.take_while(|_| !is_over()))
            .filter_map(Result::ok)
            .filter(|found| found.is_file() && is_code(&found.path))
            .filter_map(|found| {
                let size = files.metadata(&found.path).ok()?.size;
                Some((path_in(&home.root, &found.path)?, size))
            });
        let listed = found.by_ref().take(MAX_FILES).collect();
        let is_cut = found.next().is_some();
        drop(found);
        Self {
            top: path_in(&home.root, &folder).unwrap_or_default(),
            files: listed,
            is_cut,
            at: path_in(&home.root, at).unwrap_or_default(),
            size: (files.metadata(at).ok())
                .filter(|file| file.kind == Kind::File)
                .map(|file| file.size),
            home,
        }
    }

    /// The files in a folder and below it. The folder with the empty path has all.
    fn inside(&self, folder: &str) -> impl Iterator<Item = (&str, u64)> {
        let bounds = match folder {
            "" => (Bound::Unbounded, Bound::Unbounded),
            // `0` comes right after `/`.
            _ => (
                Bound::Included(format!("{folder}/")),
                Bound::Excluded(format!("{folder}0")),
            ),
        };
        (self.files.range(bounds)).map(|(path, size)| (path.as_str(), *size))
    }

    /// The files beside a folder that have its name with some ending.
    fn beside(&self, folder: &str) -> impl Iterator<Item = (&str, u64)> {
        // `/` comes right after `.`.
        let named = format!("{folder}.")..format!("{folder}/");
        let end = folder.len();
        (self.files.range(named))
            .filter(move |(path, _)| !path[end..].contains('/'))
            .map(|(path, size)| (path.as_str(), *size))
    }

    /// The files of `subject` with their sizes.
    fn files<'a>(&'a self, subject: &'a Subject) -> Vec<(&'a str, u64)> {
        match subject {
            Subject::Folder(path) => self.beside(path).chain(self.inside(path)).collect(),
            Subject::File(path) => (self.size_of(path).into_iter())
                .map(|size| (path.as_str(), size))
                .collect(),
            Subject::Rows(path, rows) => {
                let size = rows.len() as u64 * LINE;
                vec![(path, size.min(self.size_of(path).unwrap_or(size)))]
            }
        }
    }

    fn size_of(&self, path: &str) -> Option<u64> {
        let at = self.size.filter(|_| self.at == path);
        self.files.get(path).copied().or(at)
    }

    /// Shares the files of `subject` out among questions, in the order of their
    /// paths, so that files of one module come together.
    pub(crate) fn parts(&self, subject: &Subject) -> Parts {
        let mut parts = Parts::default();
        let mut room = 0;
        for (path, size) in self.files(subject) {
            if size > MAX_FILE {
                parts.left_out += 1;
                continue;
            }
            if size > room {
                parts.questions.push(Vec::new());
                room = PART;
            }
            room = room.saturating_sub(size);
            parts.size += size;
            parts
                .questions
                .extend(parts.questions.is_empty().then(Vec::new));
            if let Some(question) = parts.questions.last_mut() {
                question.push(path.to_owned());
            }
        }
        parts
    }

    /// What the user can choose without typing: the selected `rows` of the file
    /// that they point at, that file, its module, and the folders around it up
    /// to the project.
    pub(crate) fn around(&self, rows: Option<Range<usize>>) -> Vec<Subject> {
        let mut around = Vec::new();
        let mut folder = Some(self.at.as_str());
        if self.size.is_some() {
            around.extend(rows.map(|rows| Subject::Rows(self.at.clone(), rows)));
            around.push(Subject::File(self.at.clone()));
            let module = (self.at.rsplit_once('.'))
                .filter(|(module, _)| self.inside(module).next().is_some());
            around.extend(module.map(|(module, _)| Subject::Folder(module.to_owned())));
            folder = parent(&self.at);
        }
        while let Some(path) = folder.filter(|path| is_below(path, &self.top)) {
            let next = Subject::Folder(path.to_owned());
            // Of folders with the same files the outer one says more.
            let count = self.files(&next).len();
            around.pop_if(|last| {
                matches!(last, Subject::Folder(_)) && self.files(last).len() == count
            });
            around.extend((count > 0).then_some(next));
            folder = parent(path);
        }
        around
    }

    /// The folders and files whose paths match the `typed` text, best first, with
    /// the letters that do.
    pub(crate) fn matching(&self, typed: &str) -> Vec<(Subject, Vec<usize>)> {
        let folders: BTreeSet<&str> = (self.files.keys())
            .flat_map(|path| std::iter::successors(parent(path), |path| parent(path)))
            .filter(|path| !path.is_empty() && is_below(path, &self.top))
            .collect();
        let folders = (folders.into_iter()).map(|path| Subject::Folder(path.to_owned()));
        let files = (self.files.keys()).map(|path| Subject::File(path.clone()));
        let pattern = Pattern::parse(typed, CaseMatching::Smart, Normalization::Smart);
        let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
        let mut found = pattern.match_list(folders.chain(files), &mut matcher);
        found.truncate(MAX_MATCHES);
        let mut buffer = Vec::new();
        (found.into_iter())
            .map(|(subject, _)| {
                let mut letters = Vec::new();
                let path = Utf32Str::new(subject.as_ref(), &mut buffer);
                pattern.indices(path, &mut matcher, &mut letters);
                letters.sort_unstable();
                letters.dedup();
                let letters = letters.into_iter().map(|letter| letter as usize).collect();
                (subject, letters)
            })
            .collect()
    }

    /// How a list shows `subject`, with the `letters` of its path that match. The
    /// `project` has this name.
    pub(crate) fn row(
        &self,
        subject: &Subject,
        letters: &[usize],
        project: &str,
        is_priced: bool,
    ) -> ChooserRow {
        let path = subject.as_ref();
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        let start = path.chars().count() - name.chars().count();
        let (label, note, kind) = match subject {
            Subject::Rows(path, rows) => (lines(rows), path.as_str(), RowKind::File),
            Subject::File(_) => (name.to_owned(), folder, RowKind::File),
            Subject::Folder(path) if *path == self.top => {
                let kind = RowKind::Project { active: true };
                (project.to_owned(), "the whole project", kind)
            }
            Subject::Folder(path) => {
                let kind = match self.beside(path).next() {
                    Some(_) => RowKind::Module,
                    None => RowKind::Folder,
                };
                (name.to_owned(), folder, kind)
            }
        };
        let shows_path = note == folder;
        let letters = letters.iter().filter(|_| shows_path);
        let (before, after): (Vec<_>, Vec<_>) = letters.partition(|letter| **letter < start);
        let parts = self.parts(subject);
        let count = parts.questions.iter().map(Vec::len).sum();
        let detail = match count {
            0 => "too large".to_owned(),
            1 => parts.price(is_priced),
            count => format!("{count} files, {}", parts.price(is_priced)),
        };
        ChooserRow {
            label,
            letters: after.into_iter().map(|letter| letter - start).collect(),
            note: note.to_owned(),
            note_letters: (before.into_iter().copied())
                .filter(|letter| letter + 1 < start)
                .collect(),
            detail,
            kind: Some(kind),
            ..ChooserRow::default()
        }
    }

    /// What there is to choose from, in words.
    pub(crate) fn summary(&self, is_priced: bool) -> String {
        let more = if self.is_cut {
            ", and there are more"
        } else {
            ""
        };
        let prices = if is_priced {
            " API prices for sonnet; a subscription uses up its limits instead."
        } else {
            ""
        };
        format!("{} files with code{more}.{prices}", self.files.len())
    }
}

fn is_code(path: &Path) -> bool {
    let ending = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    let name = path.file_stem().and_then(OsStr::to_str).unwrap_or_default();
    ENDINGS.contains(&ending) && !name.ends_with(".min")
}

/// The path from `root` with `/` between its parts. There is none outside of
/// `root`, and none for names that are no text.
pub(crate) fn path_in(root: &Path, path: &Path) -> Option<String> {
    let parts = path.strip_prefix(root).ok()?.iter().map(OsStr::to_str);
    Some(parts.collect::<Option<Vec<_>>>()?.join("/"))
}

/// The folder around `path`. The one around everything has an empty path.
fn parent(path: &str) -> Option<&str> {
    (!path.is_empty()).then(|| path.rsplit_once('/').map_or("", |(folder, _)| folder))
}

/// Whether `path` is `folder` or below it.
fn is_below(path: &str, folder: &str) -> bool {
    folder.is_empty()
        || (path.strip_prefix(folder)).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn dollars(price: f64) -> String {
    if price < 1. {
        format!("${price:.2}")
    } else if price < 10. {
        format!("${price:.1}")
    } else {
        format!("${price:.0}")
    }
}

/// A file as the assistant gets it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Told {
    pub(crate) path: String,
    pub(crate) text: String,
    /// Whether the file on disk is older.
    is_unsaved: bool,
}

impl Told {
    /// `files` as they are in the editor, where they are `unsaved`, or on disk. Those
    /// that have no text there are left out.
    pub(crate) fn new(
        files: Vec<String>,
        mut unsaved: BTreeMap<String, Rope>,
        mut on_disk: BTreeMap<String, String>,
    ) -> Vec<Self> {
        let told = |path: String| {
            let unsaved = unsaved.remove(&path);
            Some(Self {
                is_unsaved: unsaved.is_some(),
                text: match unsaved {
                    Some(text) => text.to_string(),
                    None => on_disk.remove(&path)?,
                },
                path,
            })
        };
        files.into_iter().filter_map(told).collect()
    }
}

/// Reads files below a root. The answer has their texts by their paths, without those
/// that are gone, too large or no text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReadCode {
    #[serde(with = "retrowork_host::raw_path")]
    pub(crate) root: PathBuf,
    pub(crate) files: Vec<String>,
}

impl Question for ReadCode {
    const NAME: &'static str = "read code for the assistant";
    type Answer = BTreeMap<String, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let text = |path: &String| read_source(place.files(), &self.root.join(path));
        (self.files.iter())
            .filter_map(|path| Some((path.clone(), text(path)?)))
            .collect()
    }

    fn lost(_: Lost) -> Self::Answer {
        BTreeMap::new()
    }
}

/// The text of a file, if it has one of the size that an editor opens.
pub(crate) fn read_source(files: &Files, file: &Path) -> Option<String> {
    files.read_to_string_up_to(file, MAX_SOURCE_BYTES).ok()
}

/// Puts `files` as a question, or only some `rows` of the one that there is, with
/// the remarks that were made on them before.
pub(crate) fn question<'a>(
    files: &[Told],
    rows: Option<&Range<usize>>,
    threads: impl Iterator<Item = &'a Thread>,
) -> String {
    let mut question = String::from(if rows.is_some() {
        "Review these lines of a file. Each has its number.\n"
    } else {
        "Review these files. Each line has its number.\n"
    });
    for file in files {
        let _ = writeln!(question, "\n## {}\n", file.path);
        if file.is_unsaved {
            let _ = writeln!(question, "{UNSAVED}\n");
        }
        for (row, line) in file.text.lines().enumerate() {
            if rows.is_none_or(|rows| rows.contains(&row)) {
                let _ = writeln!(question, "{:>6} {}", row + 1, line.trim_end());
            }
        }
    }
    let is_told = |thread: &&Thread| files.iter().any(|file| file.path == thread.path);
    write_made(&mut question, threads.filter(is_told));
    question
}

#[cfg(test)]
mod tests {
    use super::*;
    use retrowork_host::files::Memory;

    fn folder(path: &str) -> Subject {
        Subject::Folder(path.into())
    }

    fn file(path: &str) -> Subject {
        Subject::File(path.into())
    }

    /// Lists files of these sizes, as seen from `at`.
    fn listing(sizes: &[(&str, usize)], at: &str) -> Listing {
        let (files, root): (Files, _) = (Arc::new(Memory::new()), Path::new("/repository"));
        for (path, size) in sizes {
            let path = root.join(path);
            files.create_dir_all(path.parent().unwrap()).unwrap();
            files.write(&path, "x".repeat(*size).as_bytes()).unwrap();
        }
        let home = Home::find(&files, root, &[]);
        let project = Some(root.join("app")).filter(|app| files.exists(app));
        let skipped = [root.join("app/generated")];
        let at = root.join(at);
        Listing::new(&files, home, &at, project.as_deref(), &skipped, || false)
    }

    #[test]
    fn only_code_of_the_project_is_listed() {
        let files = [
            ("other/lib.rs", 1),
            ("app/.gitignore", 0),
            ("app/.env.sh", 1),
            ("app/secrets.toml", 1),
            ("app/src/main.rs", 1),
            ("app/web/site.min.js", 1),
            ("app/web/site.js", 1),
            ("app/target/made.rs", 1),
            ("app/generated/made.rs", 1),
            ("app/vendor/theirs.rs", 1),
            ("app/module/.git/HEAD", 1),
            ("app/module/lib.rs", 1),
        ];
        let listing = listing(&files, "app/secrets.toml");
        let paths: Vec<_> = listing.files.keys().collect();
        assert_eq!(paths, ["app/src/main.rs", "app/web/site.js"]);
        // The user can choose the file that they look at, whatever it is.
        let around = [file("app/secrets.toml"), folder("app")];
        assert_eq!(listing.around(None), around);
        assert_eq!(
            listing.parts(&around[0]).questions,
            [["app/secrets.toml".to_owned()]]
        );
    }

    #[test]
    fn what_is_around_comes_first() {
        let files = [
            ("src/git.rs", 1),
            ("src/git/marks.rs", 1),
            ("src/git/view/rows.rs", 1),
            ("src/git_log.rs", 1),
            ("tests/git.rs", 1),
        ];
        let seen_from = |at: &str, rows| listing(&files, at).around(rows);
        let rows = Subject::Rows("src/git.rs".into(), 2..5);
        assert_eq!(
            seen_from("src/git.rs", Some(2..5)),
            [
                rows,
                file("src/git.rs"),
                folder("src/git"),
                folder("src"),
                folder("")
            ]
        );
        assert_eq!(
            seen_from("src/git/view/rows.rs", None),
            [
                file("src/git/view/rows.rs"),
                folder("src/git/view"),
                folder("src/git"),
                folder("src"),
                folder(""),
            ]
        );
        assert_eq!(seen_from("src/git", None)[0], folder("src/git"));
        assert_eq!(seen_from("", None), [folder("")]);
        // Folders with the same files are offered once.
        let single = listing(&[("a/b/c.rs", 1)], "a/b/c.rs");
        assert_eq!(single.around(None), [file("a/b/c.rs"), folder("")]);
    }

    #[test]
    fn a_module_has_the_file_beside_its_folder() {
        let files = [
            ("src/git.rs", 1),
            ("src/git/marks.rs", 1),
            ("src/git.old/marks.rs", 1),
            ("src/git_log.rs", 1),
        ];
        let listing = listing(&files, "src/git.rs");
        let parts = listing.parts(&folder("src/git"));
        assert_eq!(parts.questions, [["src/git.rs", "src/git/marks.rs"]]);
        let kind = |path: &str| listing.row(&folder(path), &[], "app", true).kind;
        assert_eq!(kind("src/git"), Some(RowKind::Module));
        assert_eq!(kind("src"), Some(RowKind::Folder));
    }

    #[test]
    fn files_are_shared_out_among_questions() {
        let part = PART as usize;
        let files = [
            ("a.rs", part / 2),
            ("b.rs", part / 2),
            ("c.rs", 10),
            ("d.rs", MAX_FILE as usize + 1),
            ("e.rs", 2 * part),
            ("f.rs", 10),
            ("g.rs", 0),
        ];
        let listing = listing(&files, "d.rs");
        let parts = listing.parts(&folder(""));
        let questions: Vec<_> = parts.questions.iter().map(|part| part.join(" ")).collect();
        assert_eq!(questions, ["a.rs b.rs", "c.rs", "e.rs", "f.rs g.rs"]);
        assert_eq!(parts.left_out, 1);
        let detail = |subject: &Subject| listing.row(subject, &[], "app", true).detail;
        assert_eq!(detail(&folder("")), "6 files, about $0.89");
        assert_eq!(detail(&file("c.rs")), "about $0.05");
        assert_eq!(detail(&file("d.rs")), "too large");
        assert_eq!(detail(&Subject::Rows("d.rs".into(), 0..9)), "about $0.05");
        assert_eq!([0.7, 1.84, 21.7].map(dollars), ["$0.70", "$1.8", "$22"]);
        for (questions, remarks) in [(1, "5 remarks"), (30, "3 remarks"), (400, "one remark")] {
            let instructions = instructions(questions);
            assert!(instructions.contains(&format!("at most {remarks}")));
        }
    }

    #[test]
    fn typing_finds_folders_and_files() {
        let files = [("src/git.rs", 1), ("src/git/marks.rs", 1), ("docs/a.rs", 1)];
        let listing = listing(&files, "");
        let found = listing.matching("sgit");
        let subjects: Vec<_> = found.iter().map(|(subject, _)| subject.as_ref()).collect();
        assert_eq!(subjects, ["src/git", "src/git.rs", "src/git/marks.rs"]);
        let (subject, letters) = &found[0];
        let row = listing.row(subject, letters, "app", false);
        assert_eq!((&*row.label, &*row.note), ("git", "src"));
        assert_eq!((row.letters, row.note_letters), (vec![0, 1, 2], vec![0]));
        assert!(listing.matching("nothing").is_empty());
    }

    #[test]
    fn a_question_has_numbered_lines() {
        let told = |path: &str, text: &str, is_unsaved| Told {
            path: path.into(),
            text: text.into(),
            is_unsaved,
        };
        let files = [
            told("a.rs", "one  \r\ntwo\n", false),
            told("b.rs", "three", true),
        ];
        let expected = format!(
            "Review these files. Each line has its number.\n\n## a.rs\n\n     1 one\n     2 two\n\n\
             ## b.rs\n\n{UNSAVED}\n\n     1 three\n"
        );
        assert_eq!(question(&files, None, std::iter::empty()), expected);
        assert_eq!(
            question(&files[..1], Some(&(1..2)), std::iter::empty()),
            "Review these lines of a file. Each has its number.\n\n## a.rs\n\n     2 two\n"
        );
    }
}
