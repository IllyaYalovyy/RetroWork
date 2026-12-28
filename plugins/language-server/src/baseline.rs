//! The files of a workspace from before a language server was asked for an edit.
//!
//! An edit is meant for the files as the server knew them, and what changed since must not
//! get lost. So each closed file that an edit is about is compared with how it was. This is
//! kept beside the files, and the window gets only those that an edit is about.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_editor::MAX_SOURCE_BYTES;
use retrowork_host::{
    RawPath,
    files::{Files, Kind},
    place::Place,
    work::{Link, Lost, Told, Work},
};
use retrowork_platform::{
    CommandContext, Shell,
    document_file::{Digest, DocumentFile, FileIdentity},
    host::{Host, Running},
    workspace_edit::{Captured, EditError as Unedited, Target},
};
use serde::{Deserialize, Serialize};

use crate::edits::{EditError, MAX_PATHS, MAX_PREVIEW_BYTES, invalid};

const MAX_ENTRIES: usize = 25_000;
const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Notes how the files in a folder are, and tells later how those are that an edit is about.
///
/// The first thing it tells is empty and means that the files are noted. Then there is one
/// for each question.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct KeepBaseline(RawPath);

/// The files that an edit is about, as far as they are not open or go away.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Concerned {
    pub(crate) files: BTreeSet<RawPath>,
    /// Those that get another path. Whole folders can be among them.
    pub(crate) moves: Vec<(RawPath, RawPath)>,
}

/// How the files are that an edit is about.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Looked {
    root: RawPath,
    files: BTreeMap<RawPath, Found>,
    /// What is in the folders that get another path, by the present path.
    pub(crate) folders: BTreeMap<RawPath, Vec<Moved>>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Found {
    captured: Captured,
    /// Whether it is as it was when the files were noted.
    is_unchanged: bool,
}

/// A folder that gets another path, or something in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Moved {
    pub(crate) from: RawPath,
    pub(crate) to: RawPath,
    pub(crate) is_folder: bool,
}

impl Work for KeepBaseline {
    const NAME: &'static str = "keep the baseline of an edit";
    type Request = Concerned;
    type Event = Result<Looked, String>;
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Concerned, Self::Event>) -> Self::Answer {
        let files = place.files();
        let noted = Noted::read(files, self.0, &mut { MAX_BYTES }, || link.is_over());
        link.tell(Ok(Looked::default()));
        for concerned in link.requests() {
            let looked = noted.look(files, concerned);
            link.tell(looked.map_err(|error| error.to_string()));
        }
        Ok(())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

impl Looked {
    /// The file at `path`, or that there is none, as it was before the server was asked.
    pub(crate) fn closed(&self, shell: &Shell, path: &Path) -> Result<Target, EditError> {
        let target = self.target(shell, path)?;
        if self.is_unchanged(path) && target.open().is_none() {
            Ok(target)
        } else {
            Err(EditError::Changed(path.display().to_string()))
        }
    }

    /// What is at `path`, also if a document has it open.
    pub(crate) fn target(&self, shell: &Shell, path: &Path) -> Result<Target, EditError> {
        let found =
            (self.files.get(path)).ok_or_else(|| EditError::Changed(path.display().to_string()))?;
        Ok(Target::new(shell, found.captured.clone())?)
    }

    pub(crate) fn is_unchanged(&self, path: &Path) -> bool {
        (self.files.get(path)).is_some_and(|found| found.is_unchanged)
    }

    /// The path as it is named in the workspace.
    pub(crate) fn name(&self, path: &Path) -> String {
        let within = path.strip_prefix(&self.root).unwrap_or(path);
        within.display().to_string()
    }
}

/// The files in a folder at one time.
#[derive(Default)]
struct Noted {
    root: RawPath,
    /// `None` stands for one that is no text to edit.
    files: BTreeMap<PathBuf, Option<(FileIdentity, Digest)>>,
    folders: BTreeSet<PathBuf>,
    /// Whether nothing was left out.
    is_complete: bool,
}

impl Noted {
    /// Reads all files that are not ignored, as long as their size stays within the `budget`.
    fn read(files: &Files, root: RawPath, budget: &mut u64, is_over: impl Fn() -> bool) -> Self {
        let walk = ignore::WalkBuilder::new(&root)
            .hidden(false)
            .require_git(false)
            .git_global(false)
            .filter_entry(|entry| {
                !matches!(
                    entry.file_name().to_str(),
                    Some(".git" | "target" | ".retrowork")
                )
            })
            .build();
        let mut noted = Self {
            root,
            is_complete: true,
            ..Self::default()
        };
        for (index, entry) in walk.enumerate() {
            if is_over() || index >= MAX_ENTRIES {
                noted.is_complete = false;
                break;
            }
            let Ok(entry) = entry else {
                noted.is_complete = false;
                continue;
            };
            let kind = entry.file_type();
            let path = entry.into_path();
            if kind.is_some_and(|kind| kind.is_dir()) {
                noted.folders.insert(path);
                continue;
            }
            let file = (kind.filter(|kind| kind.is_file()))
                .and_then(|_| {
                    DocumentFile::open_budgeted(files, &path, MAX_SOURCE_BYTES, budget).ok()
                })
                .map(|file| (file.file_identity(), *file.digest()));
            noted.files.insert(path, file);
        }
        noted
    }

    /// Reads the files that an edit is about, and compares them with how they were.
    fn look(&self, files: &Files, concerned: Concerned) -> Result<Looked, EditError> {
        let Concerned {
            files: mut paths,
            moves,
        } = concerned;
        let mut folders = BTreeMap::new();
        for (from, to) in moves {
            if !files.is_dir(&from) {
                continue;
            }
            let moved = moved(files, &from, &to)?;
            for path in [&from, &to] {
                paths.remove(path);
            }
            for file in moved.iter().filter(|moved| !moved.is_folder) {
                paths.extend([file.from.clone(), file.to.clone()]);
            }
            folders.insert(from, moved);
        }
        if paths.len() > MAX_PATHS {
            return Err(EditError::TooMany);
        }
        let mut looked = Looked {
            root: self.root.clone(),
            files: BTreeMap::new(),
            folders,
        };
        let mut size = 0;
        for path in paths {
            let captured = Captured::read(files, PathBuf::from(path.clone()), MAX_SOURCE_BYTES);
            size += captured.file().map_or(0, |(_, image)| image.text().len());
            if size > MAX_PREVIEW_BYTES {
                return Err(EditError::PreviewTooLarge);
            }
            let is_unchanged = self.is_unchanged(files, &path, &captured);
            let found = Found {
                captured,
                is_unchanged,
            };
            looked.files.insert(path, found);
        }
        Ok(looked)
    }

    fn is_unchanged(&self, files: &Files, path: &Path, now: &Captured) -> bool {
        path.starts_with(&self.root)
            && match now.file() {
                Some((file, _)) => (self.files.get(path).and_then(Option::as_ref))
                    .is_some_and(|noted| *noted == (file.file_identity(), *file.digest())),
                None => {
                    // The file is created together with its folder if that is missing.
                    let folder = path.ancestors().skip(1).find(|folder| files.exists(folder));
                    self.is_complete
                        && !self.files.contains_key(path)
                        && folder.is_some_and(|folder| self.folders.contains(folder))
                }
            }
    }
}

/// Everything in the folder `from`, itself first, with the path that it gets in `to`. So each
/// file can be checked, shown and put back.
fn moved(files: &Files, from: &Path, to: &Path) -> Result<Vec<Moved>, EditError> {
    if files.exists(to) {
        let name = to.display().to_string();
        return Err(invalid(&name, "the folder exists already"));
    }
    let folder = |from: &Path, to: &Path| Moved {
        from: from.into(),
        to: to.into(),
        is_folder: true,
    };
    let mut moved = vec![folder(from, to)];
    let mut next = 0;
    while let Some(Moved { from, to, .. }) = moved.get(next).cloned() {
        next += 1;
        if !moved[next - 1].is_folder {
            continue;
        }
        let unread = |error| EditError::Checked(Unedited::at(&from, error));
        for entry in files.read_dir(&from).map_err(unread)? {
            let entry = entry.map_err(unread)?;
            if moved.len() > MAX_PATHS {
                return Err(EditError::TooMany);
            }
            moved.push(Moved {
                from: from.join(&entry.name).into(),
                to: to.join(&entry.name).into(),
                is_folder: entry.kind == Kind::Folder,
            });
        }
    }
    Ok(moved)
}

/// Called with how the files are, or why that is not known.
type Wait = Box<dyn FnOnce(Result<Looked, String>, &mut CommandContext<'_>)>;

/// A [`KeepBaseline`] for the edits of one request.
pub(crate) struct Baseline {
    keeping: Running<Concerned>,
    /// Who waits for the next answers, in their order. Some may have gone away.
    waits: Rc<RefCell<VecDeque<Option<Wait>>>>,
}

impl Baseline {
    /// Notes how the files in `folder` are, and calls `noted` then.
    pub(crate) fn note(
        host: &Host,
        folder: PathBuf,
        noted: impl FnOnce(Result<Looked, String>, &mut CommandContext<'_>) + 'static,
    ) -> Self {
        let noted: Wait = Box::new(noted);
        let waits = Rc::new(RefCell::new(VecDeque::from([Some(noted)])));
        let waiting = Rc::clone(&waits);
        let keeping = host.start(KeepBaseline(folder.into()), move |told, cx| {
            let looked = match told {
                Told::Event(looked) => looked,
                Told::Ended(Ok(())) => return,
                Told::Ended(Err(reason)) => Err(reason),
            };
            let wait = waiting.borrow_mut().pop_front().flatten();
            if let Some(wait) = wait {
                wait(looked, cx);
            }
        });
        Self { keeping, waits }
    }

    /// Finds out how the files are now, and gives that to `looked`.
    pub(crate) fn look(
        &self,
        concerned: Concerned,
        cx: &mut CommandContext<'_>,
        looked: impl FnOnce(Result<Looked, String>, &mut CommandContext<'_>) + 'static,
    ) {
        if self.keeping.send(concerned) {
            self.waits.borrow_mut().push_back(Some(Box::new(looked)));
        } else {
            looked(Err("the files cannot be read any more".into()), cx);
        }
    }

    /// Nobody waits for an answer any more.
    pub(crate) fn forget(&self) {
        let gone: Vec<_> = (self.waits.borrow_mut().iter_mut())
            .map(Option::take)
            .collect();
        drop(gone);
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::Arc};

    use retrowork_host::files::Disk;

    use super::*;

    fn disk() -> Files {
        Arc::new(Disk)
    }

    fn concerned(files: &[PathBuf]) -> Concerned {
        Concerned {
            files: files.iter().map(|file| file.as_path().into()).collect(),
            moves: Vec::new(),
        }
    }

    #[test]
    fn rejected_reads_count_against_the_budget() {
        let folder = tempfile::tempdir().unwrap();
        let file = |index| folder.path().join(format!("{index}.rs"));
        let read = |budget: &mut u64| Noted::read(&disk(), folder.path().into(), budget, || false);
        for index in 0..8 {
            fs::write(file(index), [0xff; 4]).unwrap();
        }
        fs::write(folder.path().join("large.rs"), [0; 20]).unwrap();
        let mut budget = 10;
        assert!(read(&mut budget).files.values().all(Option::is_none));
        assert_eq!(budget, 2);
        for index in 0..8 {
            fs::write(file(index), "text").unwrap();
        }
        assert_eq!(read(&mut { 10 }).files.values().flatten().count(), 2);
    }

    #[test]
    fn only_what_is_as_it_was_may_change() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let path = |name: &str| root.join(name);
        fs::create_dir(path("src")).unwrap();
        for name in ["same.rs", "edited.rs", "deleted.rs", ".gitignore"] {
            fs::write(path(name), "ignored.rs\n").unwrap();
        }
        fs::write(path("ignored.rs"), "").unwrap();
        let noted = Noted::read(&disk(), root.as_path().into(), &mut { 1 << 20 }, || false);
        fs::write(path("edited.rs"), "edited\n").unwrap();
        fs::remove_file(path("deleted.rs")).unwrap();
        fs::write(path("taken.rs"), "").unwrap();
        fs::create_dir(path("later")).unwrap();

        let outside = root.with_file_name("outside.rs");
        let names = [
            ("same.rs", true),
            ("edited.rs", false),
            ("deleted.rs", false),
            // It may be there without the server knowing it.
            ("ignored.rs", false),
            ("new.rs", true),
            ("src/deep/new.rs", true),
            ("taken.rs", false),
            ("later/new.rs", false),
        ];
        let files: Vec<_> = (names.iter())
            .map(|(name, _)| path(name))
            .chain([outside.clone()])
            .collect();
        let looked = noted.look(&disk(), concerned(&files)).unwrap();
        for (name, is_unchanged) in names {
            assert_eq!(looked.is_unchanged(&path(name)), is_unchanged, "{name}");
        }
        assert!(!looked.is_unchanged(&outside));
        assert!(!looked.is_unchanged(&path("unasked.rs")));
        assert_eq!(looked.name(&path("src/lib.rs")), "src/lib.rs");
    }

    #[test]
    fn a_folder_moves_with_all_that_is_in_it() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let (from, to) = (root.join("old"), root.join("new"));
        fs::create_dir_all(from.join("deep")).unwrap();
        fs::write(from.join("a.rs"), "a").unwrap();
        fs::write(from.join("deep/b.rs"), "b").unwrap();
        let noted = Noted::read(&disk(), root.as_path().into(), &mut { 1 << 20 }, || false);
        let moves = Concerned {
            files: [from.as_path().into(), to.as_path().into()].into(),
            moves: vec![(from.as_path().into(), to.as_path().into())],
        };
        let looked = noted.look(&disk(), moves.clone()).unwrap();
        let mut moved = looked.folders[from.as_path()].clone();
        assert_eq!(&*moved[0].from, from, "the folder comes before its files");
        moved.sort_by(|a, b| a.from.cmp(&b.from));
        let expected = [
            ("", true),
            ("a.rs", false),
            ("deep", true),
            ("deep/b.rs", false),
        ];
        let expected = expected.map(|(name, is_folder)| Moved {
            from: from.join(name).components().collect::<PathBuf>().into(),
            to: to.join(name).components().collect::<PathBuf>().into(),
            is_folder,
        });
        assert_eq!(moved, expected);
        let files = ["a.rs", "deep/b.rs"];
        let paths = files
            .iter()
            .flat_map(|name| [from.join(name), to.join(name)]);
        let known: BTreeSet<_> = paths.map(RawPath::from).collect();
        assert!(looked.files.keys().eq(&known));
        assert!(looked.files.values().all(|found| found.is_unchanged));

        fs::create_dir(&to).unwrap();
        let refused = noted.look(&disk(), moves).unwrap_err();
        assert!(refused.to_string().contains("the folder exists already"));
    }
}
