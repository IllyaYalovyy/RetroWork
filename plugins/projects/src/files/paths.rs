//! Finds places for files and folders of a project, and puts them into the trash.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use retrowork_host::{
    RawPath,
    place::Place,
    task::{self, ProcessSpec},
    work::{Lost, Question},
};
use serde::{Deserialize, Serialize};
use url::Url;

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

impl Question for FindDestination {
    const NAME: &'static str = "find a destination";
    /// The path without links, or `None` if it is there already. The error tells what
    /// is wrong with the path.
    type Answer = Result<Option<PathBuf>, String>;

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
        Ok(Some(folder.join(name)))
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Moves a file or folder to the trash of the desktop, which can bring it back.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Trash(pub(super) RawPath);

impl Trash {
    /// An address can have any name, also one that is no text.
    fn spec(&self) -> Result<ProcessSpec, String> {
        let address = Url::from_file_path(&self.0).map_err(|()| "its path is not whole")?;
        Ok(ProcessSpec::new("gio", "/").args(["trash", "--", address.as_str()]))
    }
}

impl Question for Trash {
    const NAME: &'static str = "move to the trash";
    type Answer = Result<(), String>;

    fn answer(self, place: &Place) -> Self::Answer {
        move_to_trash(place, &self.spec()?)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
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
    use std::{ffi::OsStr, fs, os::unix::ffi::OsStrExt as _, sync::Arc};

    use retrowork_host::{
        files::{FileSystem as _, Memory},
        work::Works,
    };

    use super::*;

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
        let found = |path: &str| Ok(Some(PathBuf::from(path)));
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
        let trash = |status: &str, reason: &str| {
            let mut spec = Trash(PathBuf::from(name).into()).spec().unwrap();
            spec.cwd = folder.path().into();
            spec.path_tools.insert("gio".into(), "/bin/sh".into());
            spec.env.insert("STATUS".into(), status.into());
            spec.env.insert("REASON".into(), reason.into());
            move_to_trash(&place, &spec)
        };
        assert_eq!(trash("0", "gone"), Ok(()));
        assert_eq!(
            trash("1", "no trash for"),
            Err("no trash for file:///a%20b/caf%E9%20%25".into())
        );
        assert!(Trash(PathBuf::from("a/b").into()).spec().is_err());
    }
}
