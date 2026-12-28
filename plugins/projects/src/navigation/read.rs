//! Reads what the trees show, beside the files.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
};

use retrowork_host::{
    RawPath,
    files::{Files, Kind},
    place::Place,
    work::{Link, Lost, Never, Question, Work},
};
use serde::{Deserialize, Serialize};

use super::{DISK_ROOT, disk_id, file_id, file_id_path, has_text, is_disk_id};
use crate::config::LogicalRoot;

/// Most files and folders that a tree has rows for.
pub(super) const MOST_PATHS: usize = 20_000;

/// Most files and folders that a folder with rows can have.
const MOST_ENTRIES: usize = 2000;

/// A file or a folder that is in another one.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Listed {
    pub(super) name: RawPath,
    pub(super) is_folder: bool,
}

/// What some folders have, by the ids of their rows.
pub(super) type Folders = BTreeMap<String, Vec<Listed>>;

/// The entries of a folder by their names, the folders first.
fn list(files: &Files, folder: &Path) -> Result<Vec<Listed>, String> {
    let entries = (files.read_dir(folder)).map_err(|error| error.to_string())?;
    let mut listed = Vec::new();
    for (index, entry) in entries.enumerate() {
        if index == MOST_ENTRIES {
            return Err(format!(
                "directory exceeds the {MOST_ENTRIES}-entry navigation limit"
            ));
        }
        let entry = entry.map_err(|error| error.to_string())?;
        // What Git keeps for itself is of no use here.
        if entry.kind != Kind::Link && entry.name != ".git" {
            listed.push(Listed {
                name: entry.name.into(),
                is_folder: entry.kind == Kind::Folder,
            });
        }
    }
    listed.sort_by_cached_key(|it| (!it.is_folder, it.name.to_string_lossy().into_owned()));
    Ok(listed)
}

/// The folders among `listed`, which are in `folder`, with the ids of their rows. They
/// belong to the same tree as the row `id` of that folder.
fn folders_in<'a>(
    root: &'a Path,
    id: &'a str,
    folder: &'a Path,
    listed: &'a [Listed],
) -> impl Iterator<Item = (String, PathBuf)> + 'a {
    let row = if is_disk_id(id) { disk_id } else { file_id };
    (listed.iter())
        .filter(|it| it.is_folder)
        .filter_map(move |it| {
            let path = folder.join(&it.name);
            Some((row(path.strip_prefix(root).ok()?), path))
        })
}

/// The rows of a project that are shown, open or closed.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Shown {
    /// The rows of the folders whose own rows are needed.
    pub(crate) folders: BTreeSet<String>,
    /// A row that is needed as well, with the folders that lead there.
    pub(crate) selected: Option<String>,
}

/// What the trees of a project are made of.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Tree {
    /// The files and folders that Projects shows, with paths in the project.
    pub(super) roots: Vec<LogicalRoot>,
    /// Where each of them really is, and whether it is a folder. `None` if it is not
    /// there, or not in the project.
    pub(super) targets: Vec<Option<(RawPath, bool)>>,
    pub(super) folders: Folders,
}

impl Tree {
    /// Reads the project at `root` as far as it is `shown`.
    pub(crate) fn read(files: &Files, root: &Path, roots: Vec<LogicalRoot>, shown: &Shown) -> Self {
        // The folders that are known so far, by the ids of their rows.
        let mut known = BTreeMap::from([(DISK_ROOT.to_owned(), root.to_owned())]);
        let mut targets = Vec::new();
        for mapped in &roots {
            let target = files.canonicalize(&root.join(&mapped.path)).ok();
            let target = target.filter(|target| target.starts_with(root));
            targets.push(target.map(|target| {
                let is_folder = files.is_dir(&target);
                if is_folder {
                    (known.entry(file_id(&mapped.path))).or_insert_with(|| target.clone());
                }
                (target.into(), is_folder)
            }));
        }
        let mut wanted = shown.folders.clone();
        wanted.insert(DISK_ROOT.to_owned());
        if let Some(selected) = &shown.selected {
            wanted.extend(leading_to(root, selected, &known));
        }
        let mut tree = Self {
            roots,
            targets,
            folders: Folders::new(),
        };
        // First the folder of the project and the mapped ones, as they can have other
        // names than their targets. Then a folder always comes before what is in it. A
        // name that is no text can only be in a folder with such a name or in one whose
        // name is text.
        let mapped: Vec<_> = (tree.roots.iter().map(|mapped| file_id(&mapped.path)))
            .filter(|id| wanted.contains(id))
            .collect();
        let first = std::iter::once(DISK_ROOT.to_owned()).chain(mapped);
        let (texts, others) = wanted.into_iter().partition::<Vec<_>, _>(|id| has_text(id));
        let mut count = 0;
        for id in first.chain(texts).chain(others) {
            if count >= MOST_PATHS {
                break;
            }
            if tree.folders.contains_key(&id) {
                continue;
            }
            let Some(folder) = known.get(&id).cloned() else {
                continue;
            };
            let Ok(listed) = list(files, &folder) else {
                continue;
            };
            count += listed.len();
            known.extend(folders_in(root, &id, &folder, &listed));
            tree.folders.insert(id, listed);
        }
        tree
    }
}

/// The rows of the folders that lead to the row `selected`.
fn leading_to(root: &Path, selected: &str, known: &BTreeMap<String, PathBuf>) -> BTreeSet<String> {
    let is_plain = |path: &Path| {
        (path.components()).all(|part| matches!(part, std::path::Component::Normal(_)))
    };
    let Some(path) = file_id_path(selected).filter(|path| is_plain(path)) else {
        return BTreeSet::new();
    };
    let above = path.ancestors().skip(1).map(|folder| {
        let folder = if folder.as_os_str().is_empty() {
            Path::new(".")
        } else {
            folder
        };
        if is_disk_id(selected) {
            disk_id(folder)
        } else {
            file_id(folder)
        }
    });
    let mut rows: BTreeSet<_> = above.collect();
    // The path of the row has no links. A mapped folder above it can be one.
    if !is_disk_id(selected) {
        let path = root.join(path);
        let mapped = (known.iter()).filter(|(id, _)| !is_disk_id(id));
        rows.extend(
            mapped
                .filter(|(_, target)| path != **target && path.starts_with(target))
                .map(|(id, _)| id.clone()),
        );
    }
    rows
}

/// Reads one folder.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReadFolder(pub(super) RawPath);

impl Question for ReadFolder {
    const NAME: &'static str = "read a folder";
    type Answer = Result<Vec<Listed>, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        list(place.files(), &self.0)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Reads all folders of a tree, the nearest ones first.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReadFolders {
    /// The folder of the project.
    pub(super) root: PathBuf,
    /// The outermost folders, with the ids of their rows.
    pub(super) outermost: Vec<(String, RawPath)>,
    /// Folders that stay closed, such as those that Git ignores, unless they are
    /// among the `opened` ones.
    pub(super) skipped: BTreeSet<RawPath>,
    pub(super) opened: BTreeSet<String>,
}

/// What [`ReadFolders`] found.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct FoldersRead {
    pub(super) folders: Folders,
    /// Why some are missing.
    pub(super) error: Option<String>,
}

impl Work for ReadFolders {
    const NAME: &'static str = "read all folders";
    type Request = Never;
    type Event = Never;
    type Answer = FoldersRead;

    fn run(self, place: &Place, link: &Link<Never, Never>) -> FoldersRead {
        let mut read = FoldersRead::default();
        let mut count = 0;
        let outermost = (self.outermost.into_iter()).map(|(id, path)| (id, path.into(), false));
        let mut waiting: VecDeque<(String, PathBuf, bool)> = outermost.collect();
        while let Some((id, folder, mut is_skipped)) = waiting.pop_front() {
            if link.is_over() {
                break;
            }
            is_skipped |= self.skipped.contains(folder.as_path());
            if is_skipped && !self.opened.contains(&id) || read.folders.contains_key(&id) {
                continue;
            }
            if count >= MOST_PATHS {
                read.error = Some(format!("the project has more than {MOST_PATHS} files"));
                break;
            }
            match list(place.files(), &folder) {
                Ok(listed) => {
                    count += listed.len();
                    let below = folders_in(&self.root, &id, &folder, &listed);
                    waiting.extend(below.map(|(id, path)| (id, path, is_skipped)));
                    read.folders.insert(id, listed);
                }
                Err(error) => read.error = Some(format!("{}: {error}", folder.display())),
            }
        }
        read
    }

    fn lost(lost: Lost) -> FoldersRead {
        FoldersRead {
            folders: Folders::new(),
            error: Some(lost.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use retrowork_host::files::{FileSystem as _, Memory};

    use super::*;

    #[test]
    fn open_folders_have_their_rows_whatever_their_names_are() {
        let root = Path::new("/work");
        let files = Memory::new();
        // The first ones come before the row of the project.
        let names = ["#notes", "#notes/deep", "+more", "src", "src/deep", "~"];
        for name in names {
            files.create_dir_all(&root.join(name)).unwrap();
            files.write(&root.join(name).join("in"), b"").unwrap();
        }
        let files: Files = Arc::new(files);
        let shown = Shown {
            folders: names.map(|name| disk_id(Path::new(name))).into(),
            selected: None,
        };
        let tree = Tree::read(&files, root, Vec::new(), &shown);
        for name in names {
            assert!(
                tree.folders.contains_key(&disk_id(Path::new(name))),
                "{name}"
            );
        }
    }
}
