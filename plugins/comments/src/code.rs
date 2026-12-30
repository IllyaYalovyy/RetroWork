//! Lists and reads the code of a project, for a review of the assistant.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::Arc,
};

use retrowork_editor::MAX_SOURCE_BYTES;
use retrowork_host::{
    RawPath,
    files::{Files, Kind, walk::Walk},
    place::Place,
    work::{Link, Lost, Never, Question, Work},
};
use serde::{Deserialize, Serialize};

use crate::store::Home;

/// The most files that are listed.
const MAX_FILES: usize = 20_000;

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
    pub(crate) top: String,
    /// The sizes of the files in bytes, by their paths.
    pub(crate) files: BTreeMap<String, u64>,
    /// Whether there are more.
    pub(crate) is_cut: bool,
    /// The file or folder that the user points at.
    pub(crate) at: String,
    /// The size of that file, also if it has no code.
    pub(crate) size: Option<u64>,
}

impl Listing {
    /// Looks through the `project` around the file or folder `at`, or through all
    /// of its `home` if there is none. Leaves out what Git ignores, repositories
    /// in the project, which have comments of their own, and what is `skipped`.
    /// Files are missing if it `is_over` before the end.
    pub(crate) fn new(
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
                    || skipped.contains(&found.path)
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
