//! What the editor does beside the files: it reads, writes, creates and moves them.

use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

use retrowork_host::{
    files::Files,
    place::Place,
    work::{Lost, Question, Works},
};
use retrowork_platform::{
    document_file::{
        self, Baseline, Destination, Digest, Disk, DocumentFile, FileError, FileIdentity, FileView,
    },
    document_session::{SaveError, SaveFile},
};
use serde::{Deserialize, Serialize};

use crate::{MAX_SOURCE_BYTES, MAX_VIEW_BYTES, file_config::FileConfig};

/// Adds all that a place has to know for the editor.
pub(crate) fn add_to(works: &mut Works) {
    works
        .add::<ReadSource>()
        .add::<LookAtSource>()
        .add::<ReadConfig>()
        .add::<SaveSource>()
        .add::<LookAtDestination>()
        .add::<FindAlias>()
        .add::<MoveFiles>()
        .add::<CheckFiles>();
}

/// Finds a file and reads it, to show it.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReadSource {
    pub(crate) path: PathBuf,
    /// Whether the path must be that of the file, and not lead there over a link.
    pub(crate) is_exact: bool,
}

/// What [`ReadSource`] found.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Found {
    /// The path of the file without links. Also the one that a missing file would have.
    pub(crate) path: PathBuf,
    /// The path that was asked for, if it leads there over a link.
    pub(crate) alias: Option<PathBuf>,
    pub(crate) source: Result<Source, Refusal>,
}

/// A file that can be shown.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Source {
    pub(crate) contents: Contents,
    pub(crate) config: FileConfig,
}

/// What was read of a file.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Contents {
    /// A text that can be edited if the system allows it.
    File(DocumentFile),
    /// One that is only shown.
    View(FileView),
}

/// Why a file is not shown.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Refusal {
    pub(crate) reason: String,
    /// Whether another program may show it.
    pub(crate) is_foreign: bool,
}

impl From<String> for Refusal {
    fn from(reason: String) -> Self {
        Self {
            reason,
            is_foreign: false,
        }
    }
}

impl Question for ReadSource {
    const NAME: &'static str = "read a source";
    type Answer = Result<Found, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let files = place.files();
        let path = document_file::identity(files, &self.path);
        let asked = self.path.display();
        if path.to_str().is_none() {
            return Err(format!(
                "Cannot open {asked}: its resolved path is not valid UTF-8"
            ));
        }
        if self.is_exact && path != self.path {
            let found = path.display();
            return Err(format!("Cannot open {asked}: it now resolves to {found}"));
        }
        let source = read(files, &path).map_err(|error| Refusal {
            reason: format!("Cannot open {}: {error}", path.display()),
            is_foreign: matches!(error, FileError::TooLarge(_) | FileError::NotText),
        });
        Ok(Found {
            alias: Some(without_parents(files, &self.path)).filter(|alias| *alias != path),
            path,
            source,
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(format!("Cannot open the file: {lost}"))
    }
}

/// Reads the file at `path`, which has no links. Fails if one is there by now, so
/// that no document shows another file than the one it belongs to.
fn read(files: &Files, path: &Path) -> Result<Source, FileError> {
    let contents = match DocumentFile::open(files, path, MAX_SOURCE_BYTES) {
        Err(FileError::TooLarge(_) | FileError::InvalidUtf8) => {
            FileView::read(files, path, MAX_VIEW_BYTES).map(Contents::View)
        }
        file => file.map(Contents::File),
    }?;
    let found = match &contents {
        Contents::File(file) => file.path(),
        Contents::View(view) => &view.path,
    };
    if found != path {
        return Err(FileError::SymbolicLink);
    }
    Ok(Source {
        contents,
        config: FileConfig::read(files, path),
    })
}

/// The path with the folder that its `..` lead to. A link at its end stays.
fn without_parents(files: &Files, path: &Path) -> PathBuf {
    let has_parents = (path.components()).any(|part| part == Component::ParentDir);
    let folder = path.parent().filter(|_| has_parents);
    let folder = folder.and_then(|folder| files.canonicalize(folder).ok());
    match (folder, path.file_name()) {
        (Some(folder), Some(name)) => folder.join(name),
        _ => path.to_owned(),
    }
}

/// Looks whether a file still has the text that the window knows.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct LookAtSource {
    pub(crate) path: PathBuf,
    pub(crate) known: Option<Digest>,
}

impl Question for LookAtSource {
    const NAME: &'static str = "look at a source";
    /// `None` when nobody could look.
    type Answer = Option<Disk>;

    fn answer(self, place: &Place) -> Self::Answer {
        let known = self.known.as_ref();
        Some(Disk::read(
            place.files(),
            &self.path,
            MAX_SOURCE_BYTES,
            known,
        ))
    }

    fn lost(_: Lost) -> Self::Answer {
        None
    }
}

/// Reads what the configuration files of a project decide for a file.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReadConfig(pub(crate) PathBuf);

impl Question for ReadConfig {
    const NAME: &'static str = "read the configuration of a source";
    /// `None` when nobody could read them.
    type Answer = Option<FileConfig>;

    fn answer(self, place: &Place) -> Self::Answer {
        Some(FileConfig::read(place.files(), &self.0))
    }

    fn lost(_: Lost) -> Self::Answer {
        None
    }
}

/// Writes a document.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SaveSource {
    pub(crate) save: SaveFile,
    /// Other paths of the tab.
    pub(crate) aliases: Vec<PathBuf>,
}

/// What came of a save.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Saved {
    pub(crate) result: Result<Baseline, SaveError>,
    /// The other paths that lead to the saved file.
    pub(crate) aliases: Vec<PathBuf>,
}

impl Question for SaveSource {
    const NAME: &'static str = "save a source";
    type Answer = Saved;

    fn answer(self, place: &Place) -> Saved {
        let files = place.files();
        let Self { save, mut aliases } = self;
        let result = save.write(files);
        aliases.retain(|alias| {
            let target = files.canonicalize(alias).ok();
            target.is_some() && target.as_deref() == result.as_ref().ok().map(Baseline::path)
        });
        Saved { result, aliases }
    }

    fn lost(lost: Lost) -> Saved {
        Saved {
            result: Err(String::from(lost).into()),
            aliases: Vec::new(),
        }
    }
}

/// Looks at the path that a document is to be saved to.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct LookAtDestination(pub(crate) PathBuf);

impl Question for LookAtDestination {
    const NAME: &'static str = "look at a destination";
    type Answer = Result<Destination, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        Destination::inspect(place.files(), &self.0).map_err(|error| error.to_string())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Asks whether one of the paths leads to a file.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindAlias {
    pub(crate) file: FileIdentity,
    pub(crate) paths: Vec<PathBuf>,
}

impl Question for FindAlias {
    const NAME: &'static str = "find an alias";
    type Answer = Result<bool, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let files = place.files();
        Ok(self.paths.iter().any(|path| {
            let found = files.metadata(path);
            found.is_ok_and(|found| found.is_file() && found.identity == self.file)
        }))
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Moves a file or a folder to a path where nothing is yet.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct MoveFiles {
    pub(crate) source: PathBuf,
    pub(crate) destination: PathBuf,
    /// The open documents among what moves.
    pub(crate) open: Vec<Baseline>,
}

impl Question for MoveFiles {
    const NAME: &'static str = "move files";
    /// The open documents with their new paths, in the same order.
    type Answer = Result<Vec<Baseline>, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        document_file::rename(place.files(), &self.source, &self.destination, self.open)
            .map_err(|error| error.to_string())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Looks for the first of some files that can be read.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CheckFiles(pub(crate) Vec<PathBuf>);

impl Question for CheckFiles {
    const NAME: &'static str = "check files";
    /// The files before it, with why they cannot be read.
    type Answer = Result<BTreeMap<PathBuf, String>, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let checked = (self.0.into_iter()).map_while(|path| {
            let reason = check(place.files(), &path).err()?;
            Some((path, reason))
        });
        Ok(checked.collect())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Opens a file for reading, but reads nothing of it.
fn check(files: &Files, path: &Path) -> Result<(), String> {
    match files.metadata(path) {
        Ok(found) if !found.is_file() => return Err("it is not a regular file".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err("the file no longer exists".into());
        }
        _ => {}
    }
    (files.open(path).map(drop)).map_err(|error| format!("the file cannot be read: {error}"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use retrowork_host::files::Memory;
    use retrowork_platform::document_session::DocumentSession;

    use super::*;

    /// A place that has only these files, and `/home/link`, which leads to `/home/app`.
    fn place(contents: &[(&str, &[u8])]) -> Place {
        let files: Files = Arc::new(Memory::new());
        for (path, bytes) in contents {
            let path = Path::new(path);
            files.create_dir_all(path.parent().unwrap()).unwrap();
            files.write(path, bytes).unwrap();
        }
        files
            .symlink("/home/app".as_ref(), "/home/link".as_ref())
            .unwrap();
        Place::without_programs(files, Works::default())
    }

    fn read_source(place: &Place, path: &str, is_exact: bool) -> Result<Found, String> {
        let path = path.into();
        ReadSource { path, is_exact }.answer(place)
    }

    fn document(place: &Place, path: &str) -> DocumentFile {
        match read_source(place, path, true).unwrap().source.unwrap() {
            Source {
                contents: Contents::File(file),
                ..
            } => file,
            source => panic!("{path} cannot be edited: {source:?}"),
        }
    }

    fn text(place: &Place, path: &str) -> String {
        place.files().read_to_string(path.as_ref()).unwrap()
    }

    #[test]
    fn a_link_leads_to_the_source_unless_the_path_must_be_exact() {
        let place = place(&[("/home/app/main.rs", b"fn main() {}\n")]);
        let found = read_source(&place, "/home/link/main.rs", false).unwrap();
        assert_eq!(found.path, Path::new("/home/app/main.rs"));
        assert_eq!(found.alias, Some("/home/link/main.rs".into()));
        assert!(matches!(
            found.source.unwrap().contents,
            Contents::File(file) if &*file.text() == "fn main() {}\n"
        ));
        // Only a link makes another path of the file.
        let found = read_source(&place, "/home/app/../app/main.rs", false).unwrap();
        assert_eq!(found.path, Path::new("/home/app/main.rs"));
        assert_eq!(found.alias, None);

        let reason = read_source(&place, "/home/link/main.rs", true).unwrap_err();
        assert_eq!(
            reason,
            "Cannot open /home/link/main.rs: it now resolves to /home/app/main.rs"
        );
    }

    #[test]
    fn a_source_that_cannot_be_read_says_why_and_whether_another_program_may_show_it() {
        let place = place(&[
            ("/home/app/picture", b"\x89PNG\0\0"),
            ("/home/app/old.txt", b"caf\xe9\n"),
        ]);
        let gone = read_source(&place, "/home/link/gone.rs", false).unwrap();
        assert_eq!(gone.path, Path::new("/home/app/gone.rs"));
        let refusal = gone.source.unwrap_err();
        assert!(!refusal.is_foreign);
        assert!(
            (refusal.reason).starts_with("Cannot open /home/app/gone.rs: "),
            "{refusal:?}"
        );
        let picture = read_source(&place, "/home/app/picture", false).unwrap();
        let refusal = picture.source.unwrap_err();
        assert!(refusal.is_foreign);
        assert_eq!(
            refusal.reason,
            "Cannot open /home/app/picture: it is not text"
        );
        // Text in another encoding can at least be looked at.
        let old = read_source(&place, "/home/app/old.txt", false).unwrap();
        assert!(matches!(
            old.source.unwrap().contents,
            Contents::View(view) if &*view.text == "café\n"
        ));
    }

    #[test]
    fn a_look_brings_the_text_only_when_it_is_another_one() {
        let place = place(&[("/home/app/main.rs", b"one")]);
        let known = Some(*document(&place, "/home/app/main.rs").digest());
        let look = || {
            let path = "/home/app/main.rs".into();
            LookAtSource { path, known }.answer(&place).unwrap()
        };
        assert!(matches!(look(), Disk::Same(_)));
        let files = place.files();
        files.write("/home/app/main.rs".as_ref(), b"two").unwrap();
        assert!(matches!(look(), Disk::Present(file) if &*file.text() == "two"));
        files.remove_file("/home/app/main.rs".as_ref()).unwrap();
        assert!(matches!(look(), Disk::Missing));
    }

    #[test]
    fn a_save_keeps_the_other_paths_that_still_lead_to_the_file() {
        let place = place(&[
            ("/home/app/main.rs", b"one"),
            ("/home/app/other.rs", b"other"),
        ]);
        let session = DocumentSession::new(document(&place, "/home/app/main.rs"));
        session.edit("two".into());
        let save = session.save().unwrap();
        let aliases = ["/home/link/main.rs", "/home/link/other.rs", "/home/gone.rs"];
        let saved = SaveSource {
            save: save.request(),
            aliases: aliases.map(PathBuf::from).into(),
        }
        .answer(&place);
        assert_eq!(saved.aliases, [Path::new("/home/link/main.rs")]);
        assert_eq!(text(&place, "/home/app/main.rs"), "two");
        save.finish(saved.result);
        assert!(!session.status().dirty);

        // A file that another program changed stays as that left it.
        session.edit("three".into());
        let save = session.save().unwrap();
        let files = place.files();
        files
            .write("/home/app/main.rs".as_ref(), b"theirs")
            .unwrap();
        let saved = SaveSource {
            save: save.request(),
            aliases: vec!["/home/link/main.rs".into()],
        }
        .answer(&place);
        assert!(saved.result.is_err() && saved.aliases.is_empty());
        assert_eq!(text(&place, "/home/app/main.rs"), "theirs");
    }

    #[test]
    fn a_hard_link_is_another_path_of_an_open_file_and_a_copy_is_not() {
        let place = place(&[("/home/app/main.rs", b"one"), ("/home/app/copy.rs", b"one")]);
        let file = document(&place, "/home/app/main.rs").file_identity();
        let is_among = |paths: &[&str]| {
            let paths = paths.iter().map(PathBuf::from).collect();
            FindAlias { file, paths }.answer(&place).unwrap()
        };
        assert!(is_among(&["/home/gone.rs", "/home/link/main.rs"]));
        assert!(!is_among(&["/home/app/copy.rs", "/home/app"]));
    }

    #[test]
    fn open_documents_move_with_their_folder() {
        let place = place(&[
            ("/home/app/src/main.rs", b"one"),
            ("/home/app/src/lib.rs", b"two"),
        ]);
        let open = ["/home/app/src/main.rs", "/home/app/src/lib.rs"]
            .map(|path| document(&place, path).baseline().clone());
        let question = |destination: &str| MoveFiles {
            source: "/home/app/src".into(),
            destination: destination.into(),
            open: open.to_vec(),
        };
        let moved = question("/home/app/code").answer(&place).unwrap();
        let paths: Vec<_> = moved.iter().map(Baseline::path).collect();
        assert_eq!(
            paths,
            [
                Path::new("/home/app/code/main.rs"),
                Path::new("/home/app/code/lib.rs")
            ]
        );
        assert_eq!(text(&place, "/home/app/code/lib.rs"), "two");
        assert!(question("/home/app/again").answer(&place).is_err());
    }

    #[test]
    fn files_are_checked_up_to_the_first_that_can_be_read() {
        let place = place(&[("/home/app/main.rs", b"one")]);
        let paths = ["/home/gone.rs", "/home/app", "/home/app/main.rs", "/home/x"];
        let checked = CheckFiles(paths.map(PathBuf::from).into()).answer(&place);
        let expected = [
            ("/home/gone.rs", "the file no longer exists"),
            ("/home/app", "it is not a regular file"),
        ];
        let expected = expected.map(|(path, reason)| (path.into(), reason.into()));
        assert_eq!(checked, Ok(BTreeMap::from(expected)));
    }
}
