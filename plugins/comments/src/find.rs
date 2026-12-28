//! Finds out where comments belong, and looks for their lines.

use std::{
    collections::BTreeMap,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use retrowork_host::{
    RawPath,
    files::Files,
    place::Place,
    work::{Lost, Question},
};
use retrowork_platform::EditorText;
use serde::{Deserialize, Serialize};

use crate::{
    anchor::{Anchor, Source},
    code::{path_in, read_source},
    follow,
    store::Home,
    thread::{Thread, ThreadId},
};

/// A thread whose lines are looked for in a text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Wanted {
    pub(crate) id: ThreadId,
    lines: Anchor,
    /// The lines the thread was started on, if they were others.
    original: Option<Anchor>,
    /// Whether similar lines do not count.
    deleted: bool,
    /// Where the lines are if the text of an open document was only edited.
    followed: Option<Range<usize>>,
}

impl Wanted {
    pub(crate) fn new(id: &ThreadId, thread: &Thread, followed: Option<Range<usize>>) -> Self {
        Self {
            id: id.clone(),
            lines: thread.lines.clone(),
            original: (thread.original.clone()).map(|code| Anchor {
                code,
                ..thread.lines.clone()
            }),
            deleted: thread.deleted,
            followed,
        }
    }

    /// Lines that read as they once did come first. They are where they were
    /// before a switch to another branch and back, for example.
    fn find(&self, source: &Source<'_>) -> Option<Range<usize>> {
        let unchanged = (std::iter::once(&self.lines).chain(&self.original))
            .find_map(|lines| Some((source.find_unchanged(lines)?, lines.code.len())));
        let similar = || {
            (!self.deleted)
                .then(|| source.find(&self.lines))
                .flatten()
                .map(|row| row..row + self.lines.code.len())
        };
        unchanged
            .map(|(row, count)| row..row + count)
            .or_else(|| self.followed.clone())
            .or_else(similar)
    }
}

/// Looks for threads in the text of a document.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindLines {
    pub(crate) text: EditorText,
    pub(crate) wanted: Vec<Wanted>,
}

impl Question for FindLines {
    const NAME: &'static str = "find the lines of comments";
    type Answer = Vec<(ThreadId, follow::Place)>;

    fn answer(self, _: &Place) -> Self::Answer {
        let text = self.text.to_string();
        let source = Source::new(&text);
        let find = |wanted: Wanted| {
            let place = match wanted.find(&source) {
                Some(rows) => follow::Place::At(rows),
                None => follow::Place::Gone {
                    lines: wanted.lines,
                    deleted: false,
                },
            };
            (wanted.id, place)
        };
        self.wanted.into_iter().map(find).collect()
    }

    fn lost(_: Lost) -> Self::Answer {
        Vec::new()
    }
}

/// Looks for threads in files on disk, which `wanted` names by their paths below the
/// root. The threads that are not in the answer are not in their files.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindInFiles {
    #[serde(with = "retrowork_host::raw_path")]
    pub(crate) root: PathBuf,
    pub(crate) wanted: BTreeMap<String, Vec<Wanted>>,
}

impl Question for FindInFiles {
    const NAME: &'static str = "find the lines of comments in files";
    type Answer = BTreeMap<ThreadId, Range<usize>>;

    fn answer(self, place: &Place) -> Self::Answer {
        let mut rows = BTreeMap::new();
        for (path, wanted) in self.wanted {
            let Some(text) = read_source(place.files(), &self.root.join(path)) else {
                continue;
            };
            let source = Source::new(&text);
            for wanted in wanted {
                if let Some(found) = wanted.find(&source) {
                    rows.insert(wanted.id, found);
                }
            }
        }
        rows
    }

    fn lost(_: Lost) -> Self::Answer {
        BTreeMap::new()
    }
}

/// Finds out where the comments on the files of a directory belong.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FindHome {
    pub(crate) directory: RawPath,
    /// The roots of the open projects.
    pub(crate) projects: Arc<[PathBuf]>,
}

impl Question for FindHome {
    const NAME: &'static str = "find where comments belong";
    /// The home and the path of the directory from its root.
    type Answer = Result<(Home, RawPath), String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let files = place.files();
        // Paths in threads are relative, so both must be free of links.
        let real = (files.canonicalize(&self.directory)).unwrap_or_else(|_| self.directory.into());
        let home = Home::find(files, &real, &self.projects);
        let inside =
            (real.strip_prefix(&home.root)).map_or_else(|_| RawPath::default(), RawPath::from);
        Ok((home, inside))
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Finds out which comments go along with a file or folder that has another path now.
///
/// A document can also have been saved under another path. Then its comments stay if the
/// old file is still there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FindMoved {
    pub(crate) from: RawPath,
    pub(crate) to: RawPath,
    /// The roots of the open projects.
    pub(crate) projects: Arc<[PathBuf]>,
    pub(crate) is_saved: bool,
}

/// The threads of a home on the file or folder `from`, and on the files in it, belong to
/// `to` now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Moved {
    /// The name of the home.
    pub(crate) home: String,
    pub(crate) from: String,
    pub(crate) to: String,
}

impl FindMoved {
    /// Threads stay behind when a file goes to another home.
    fn find(&self, files: &Files) -> Option<Moved> {
        if self.is_saved && files.exists(&self.from) {
            return None;
        }
        let (from, to) = (real(files, &self.from)?, real(files, &self.to)?);
        // By now the folder can have moved, too.
        let folder = to.ancestors().skip(1).find(|folder| files.is_dir(folder))?;
        let home = Home::find(files, folder, &self.projects);
        Some(Moved {
            from: path_in(&home.root, &from)?,
            to: path_in(&home.root, &to)?,
            home: home.name,
        })
    }
}

impl Question for FindMoved {
    const NAME: &'static str = "find the comments on moved files";
    type Answer = Option<Moved>;

    fn answer(self, place: &Place) -> Self::Answer {
        self.find(place.files())
    }

    fn lost(_: Lost) -> Self::Answer {
        None
    }
}

/// `path` without links in the folders around it, some of which can be gone.
fn real(files: &Files, path: &Path) -> Option<PathBuf> {
    let folder = path.parent()?;
    let folder = folder.ancestors().find_map(|known| {
        let rest = folder.strip_prefix(known).ok()?;
        Some(files.canonicalize(known).ok()?.join(rest))
    })?;
    Some(folder.join(path.file_name()?))
}
