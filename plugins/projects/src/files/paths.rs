//! Finds places for files and folders of a project, and deletes them.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use retrowork_host::{
    RawPath,
    files::{Files, Kind},
    place::Place,
    task::{self, ProcessSpec},
    work::{Lost, Question},
};
use retrowork_platform::TRASH_TOOL;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::languages::module_parts;

/// The longest message of the desktop's trash that is kept.
const MAX_REASON: usize = 4096;
/// How long moving something to the trash may take. It is copied if the trash is on
/// another disk.
const TRASH_TIME: Duration = Duration::from_secs(600);

/// Makes a folder, or those that a new file needs, unless something is there already.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct MakeFolder {
    pub(super) directory: PathBuf,
    /// The path of the new file or folder below that.
    pub(super) name: PathBuf,
    /// Whether it is a folder itself.
    pub(super) is_folder: bool,
}

impl Question for MakeFolder {
    const NAME: &'static str = "make a folder";
    /// The whole path.
    type Answer = Result<PathBuf, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let files = place.files();
        let path = self.directory.join(&self.name);
        if files.symlink_metadata(&path).is_ok() {
            return Err(format!("{} exists already", self.name.display()));
        }
        let folder = match self.is_folder {
            true => Some(&*path),
            false => path.parent(),
        };
        if let Some(folder) = folder {
            (files.create_dir_all(folder))
                .map_err(|error| format!("Cannot create {}: {error}", folder.display()))?;
        }
        Ok(path)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Finds out whether a file or folder can get another path, and makes the folder that
/// it needs there.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindDestination {
    /// The folder of the project. Messages tell paths as they lead there from it.
    pub(super) root: PathBuf,
    /// Where it is now.
    pub(super) source: PathBuf,
    pub(super) path: PathBuf,
    /// Whether it keeps its name and goes into the folder if `path` is one.
    pub(super) goes_into: bool,
}

/// A path that a file or folder can get.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Destination {
    /// The path without links.
    pub(super) path: PathBuf,
    /// If only the name changes, all that belongs to the module with that name, each
    /// with its new path.
    pub(super) parts: Vec<(PathBuf, PathBuf)>,
}

impl Question for FindDestination {
    const NAME: &'static str = "find a destination";
    /// There is none if the path is that of now. The error tells what is wrong with it.
    type Answer = Result<Option<Destination>, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let files = place.files();
        let mut path = self.path;
        if self.goes_into && path != self.source && files.is_dir(&path) {
            path.push(self.source.file_name().unwrap_or_default());
        }
        if path == self.source {
            return Ok(None);
        }
        let shown = |path: &Path| {
            let path = path.strip_prefix(&self.root).unwrap_or(path);
            path.display().to_string()
        };
        if files.symlink_metadata(&path).is_ok() {
            return Err(format!("{} exists already", shown(&path)));
        }
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return Err("Enter a path, such as `src/parser.rs`".into());
        };
        let made = files.create_dir_all(folder);
        let folder = (made.and_then(|()| files.canonicalize(folder)))
            .map_err(|error| format!("Cannot use {}: {error}", shown(folder)))?;
        let path = folder.join(name);
        let parts = if path.parent() == self.source.parent() {
            module_parts(place, &self.source, &path)
        } else {
            Vec::new()
        };
        Ok(Some(Destination { path, parts }))
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Finds the source of the module that has the name of a file or folder. There is none if
/// no module has it.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindModule(pub(super) PathBuf);

impl Question for FindModule {
    const NAME: &'static str = "find a module";
    type Answer = Option<PathBuf>;

    fn answer(self, place: &Place) -> Self::Answer {
        let (source, _) = module_parts(place, &self.0, &self.0).into_iter().next()?;
        Some(source)
    }

    fn lost(_: Lost) -> Self::Answer {
        None
    }
}

/// Deletes a file or folder. The trash of the desktop can bring it back if it is not `for_good`.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Delete {
    pub(super) path: RawPath,
    pub(super) for_good: bool,
}

impl Question for Delete {
    const NAME: &'static str = "delete a file or folder";
    type Answer = Result<(), String>;

    fn answer(self, place: &Place) -> Self::Answer {
        if !self.for_good {
            return move_to_trash(place, &trash(&self.path)?);
        }
        let files = place.files();
        // A link is deleted and not what it leads to.
        let is_folder = (files.symlink_metadata(&self.path)).is_ok_and(|found| found.is_dir());
        if !is_folder {
            let deleted = files.remove_file(&self.path);
            return deleted.map_err(|error| error.to_string());
        }
        let (all, _) = files_in(files, &self.path);
        files.remove_dir_all(&self.path).map_err(|error| {
            let (left, first) = files_in(files, &self.path);
            // It is where the deletion has ended.
            let place = first.map_or(String::new(), |path| format!(" at {}", path.display()));
            format!(
                "{error}{place}. {} of its {all} files are deleted",
                all - left.min(all)
            )
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// How many files are in `folder` and below it, and the first one in the order in which
/// they are deleted.
fn files_in(files: &Files, folder: &Path) -> (usize, Option<PathBuf>) {
    let entries = files.read_dir(folder).into_iter().flatten().flatten();
    entries.fold((0, None), |(count, first), entry| {
        let path = folder.join(entry.name);
        let (more, inner) = match entry.kind {
            Kind::Folder => files_in(files, &path),
            _ => (1, Some(path)),
        };
        (count + more, first.or(inner))
    })
}

/// How to move something to the trash. An address can have any name, also one that is no text.
fn trash(path: &Path) -> Result<ProcessSpec, String> {
    let address = Url::from_file_path(path).map_err(|()| "its path is not whole")?;
    Ok(ProcessSpec::new(TRASH_TOOL, "/").args(["trash", "--", address.as_str()]))
}

fn move_to_trash(place: &Place, spec: &ProcessSpec) -> Result<(), String> {
    let ended = task::capture(place, spec, MAX_REASON, TRASH_TIME)?;
    if ended.outcome.succeeded() {
        return Ok(());
    }
    Err(match ended.stderr.trim() {
        "" => "the desktop does not take it".into(),
        reason => reason.into(),
    })
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, ffi::OsStr, fs, io, os::unix::ffi::OsStrExt as _, sync::Arc};

    use retrowork_host::{
        files::{Access, FileSystem as _, Guarded, Memory},
        work::Works,
    };

    use super::*;
    use crate::{Language, share_language};

    /// A computer with the folders and files at these paths. Folders end with `/`.
    fn computer(paths: &[&str]) -> Place {
        let files = Memory::new();
        for path in paths {
            match path.strip_suffix('/') {
                Some(folder) => files.create_dir_all(Path::new(folder)).unwrap(),
                None => files.write(Path::new(path), b"text").unwrap(),
            }
        }
        Place::without_programs(Arc::new(files), Works::default())
    }

    #[test]
    fn a_new_file_or_folder_gets_the_folders_it_needs_and_takes_no_place() {
        let place = computer(&["/work/", "/work/taken"]);
        let files = place.files();
        let make = |name: &str, is_folder| {
            let (directory, name) = ("/work".into(), name.into());
            let question = MakeFolder {
                directory,
                name,
                is_folder,
            };
            question.answer(&place)
        };
        assert_eq!(make("a/b/new.rs", false), Ok("/work/a/b/new.rs".into()));
        assert!(
            files.is_dir(Path::new("/work/a/b")) && !files.exists(Path::new("/work/a/b/new.rs"))
        );
        assert_eq!(make("c/d", true), Ok("/work/c/d".into()));
        assert!(files.is_dir(Path::new("/work/c/d")));

        // A link is something, also when it leads nowhere.
        (files.symlink(Path::new("nowhere"), Path::new("/work/link"))).unwrap();
        for (name, is_folder) in [("taken", false), ("taken", true), ("link", false)] {
            let expected = format!("{name} exists already");
            assert_eq!(make(name, is_folder), Err(expected));
        }
        let error = make("taken/below.rs", false).unwrap_err();
        assert!(error.starts_with("Cannot create /work/taken: "), "{error}");
    }

    #[test]
    fn a_destination_is_a_free_path_without_links() {
        let place = computer(&[
            "/work/src/",
            "/work/src/a.rs",
            "/work/lib/",
            "/work/lib/b.rs",
        ]);
        let files = place.files();
        (files.symlink(Path::new("lib"), Path::new("/work/alias"))).unwrap();
        let find = |path: &str, goes_into| {
            let question = FindDestination {
                root: "/work".into(),
                source: "/work/src/a.rs".into(),
                path: path.into(),
                goes_into,
            };
            question.answer(&place)
        };
        let found = |path: &str| {
            let (path, parts) = (path.into(), Vec::new());
            Ok(Some(Destination { path, parts }))
        };
        assert_eq!(find("/work/src/c.rs", false), found("/work/src/c.rs"));
        assert_eq!(find("/work/alias/c.rs", true), found("/work/lib/c.rs"));
        assert_eq!(
            find("/work/new/deep/c.rs", true),
            found("/work/new/deep/c.rs")
        );
        assert!(files.is_dir(Path::new("/work/new/deep")));

        // It goes into a folder only if that is meant, and can be there already.
        assert_eq!(find("/work/lib", true), found("/work/lib/a.rs"));
        assert_eq!(find("/work/src", true), Ok(None));
        assert_eq!(find("/work/src/a.rs", false), Ok(None));
        for (path, reason) in [
            ("/work/lib", "lib exists already"),
            ("/work/lib/b.rs", "lib/b.rs exists already"),
            ("/work/none/..", "Enter a path, such as `src/parser.rs`"),
        ] {
            assert_eq!(find(path, false), Err(reason.into()), "{path}");
        }
        let error = find("/work/lib/b.rs/c.rs", true).unwrap_err();
        assert!(error.starts_with("Cannot use lib/b.rs: "), "{error}");
    }

    #[test]
    fn a_module_gets_another_name_with_all_its_parts() {
        let mut works = Works::default();
        let language = Language {
            tested_code: str::to_owned,
            test_files: |_, _| BTreeSet::new(),
            rule: |_, _| None,
            test_place: |_, _, _, _| None,
            // A module is a file and the folder of the same name.
            module_parts: |files, path, destination| {
                let folder = (path.with_extension(""), destination.with_extension(""));
                if !files.is_dir(&folder.0) {
                    return Vec::new();
                }
                vec![(path.into(), destination.into()), folder]
            },
        };
        share_language(&mut works, "src", language);
        let files = Memory::new();
        files.create_dir_all(Path::new("/work/a")).unwrap();
        files.create_dir_all(Path::new("/work/other")).unwrap();
        for file in ["/work/a.src", "/work/b.src"] {
            files.write(Path::new(file), b"text").unwrap();
        }
        let place = Place::without_programs(Arc::new(files), works);
        let parts = |source: &str, path: &str| {
            let question = FindDestination {
                root: "/work".into(),
                source: source.into(),
                path: path.into(),
                goes_into: false,
            };
            question.answer(&place).unwrap().unwrap().parts
        };
        let pair = |from: &str, to: &str| (PathBuf::from(from), PathBuf::from(to));
        assert_eq!(
            parts("/work/a.src", "/work/c.src"),
            [
                pair("/work/a.src", "/work/c.src"),
                pair("/work/a", "/work/c")
            ]
        );
        assert_eq!(parts("/work/b.src", "/work/c.src"), []);
        // In another folder it is another module.
        assert_eq!(parts("/work/a.src", "/work/other/a.src"), []);
        let module = |path: &str| FindModule(path.into()).answer(&place);
        assert_eq!(module("/work/a.src"), Some("/work/a.src".into()));
        assert_eq!(module("/work/b.src"), None);
    }

    #[test]
    fn the_desktop_gets_any_name_and_can_refuse_it() {
        // The shell runs the file `trash` in the place of `gio`.
        let folder = tempfile::tempdir().unwrap();
        fs::write(
            folder.path().join("trash"),
            "echo $REASON $2 >&2; exit $STATUS",
        )
        .unwrap();
        let place = Place::this_computer(Works::default());
        let name = OsStr::from_bytes(b"/a b/caf\xe9 %");
        let ask = |status: &str, reason: &str| {
            let mut spec = trash(Path::new(name)).unwrap();
            spec.cwd = folder.path().into();
            spec.path_tools.insert(TRASH_TOOL.into(), "/bin/sh".into());
            spec.env.insert("STATUS".into(), status.into());
            spec.env.insert("REASON".into(), reason.into());
            move_to_trash(&place, &spec)
        };
        assert_eq!(ask("0", "gone"), Ok(()));
        assert_eq!(
            ask("1", "no trash for"),
            Err("no trash for file:///a%20b/caf%E9%20%25".into())
        );
        assert!(trash(Path::new("a/b")).is_err());
    }

    #[test]
    fn a_link_is_deleted_for_good_and_not_what_it_leads_to() {
        let place = computer(&[
            "/work/src/",
            "/work/src/a.rs",
            "/work/src/deep/",
            "/work/b.rs",
        ]);
        let files = place.files();
        (files.symlink(Path::new("src"), Path::new("/work/link"))).unwrap();
        let delete = |path: &str| {
            let path = PathBuf::from(path).into();
            let delete = Delete {
                path,
                for_good: true,
            };
            delete.answer(&place)
        };
        assert_eq!(delete("/work/link"), Ok(()));
        assert!(files.exists(Path::new("/work/src/a.rs")));
        assert_eq!(delete("/work/src"), Ok(()));
        assert_eq!(delete("/work/b.rs"), Ok(()));
        assert!(files.read_dir(Path::new("/work")).unwrap().next().is_none());
        assert!(delete("/work/b.rs").is_err());
    }

    #[test]
    fn a_folder_that_is_deleted_half_way_tells_where_that_ended() {
        let whole = computer(&[
            "/work/deep/",
            "/work/a.rs",
            "/work/deep/b.rs",
            "/work/deep/kept.rs",
            "/work/z.rs",
        ]);
        let guarded = Guarded::new(whole.files().clone(), |access, path| {
            match access == Access::Change && path.ends_with("kept.rs") {
                true => Err(io::ErrorKind::PermissionDenied.into()),
                false => Ok(()),
            }
        });
        let place = Place::without_programs(Arc::new(guarded), Works::default());
        let path = PathBuf::from("/work").into();
        let delete = Delete {
            path,
            for_good: true,
        };
        assert_eq!(
            delete.answer(&place),
            Err("permission denied at /work/deep/kept.rs. 2 of its 4 files are deleted".into())
        );
        assert!(whole.files().exists(Path::new("/work/z.rs")));
    }
}
