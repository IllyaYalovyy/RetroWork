//! Looks at the files that an edit is going to change.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use retrowork_host::{
    files::Files,
    place::Place,
    work::{Lost, Question},
};
use serde::{Deserialize, Serialize};

use super::{EditError, FileImage};
use crate::document_file::{
    Baseline, DocumentFile, FileError, FileIdentity, Properties, checked_parent, new_path,
};

/// What is at a path, as far as an edit has to know it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Found {
    /// `None` at a path where nothing is.
    pub file: Option<Baseline>,
    /// Which folder it is in. `None` as long as that is missing.
    pub folder: Option<FileIdentity>,
}

/// Looks at files for the edit that is to change them.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CaptureFiles {
    /// Absolute paths in canonical folders.
    pub paths: Vec<PathBuf>,
    /// The bytes that a text may have.
    pub limit: u64,
}

impl Question for CaptureFiles {
    const NAME: &'static str = "capture files";
    type Answer = Result<Vec<Captured>, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let capture = |path| Captured::read(place.files(), path, self.limit);
        Ok(self.paths.into_iter().map(capture).collect())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// What was at a path before an edit, for [`Target::new`](super::Target::new).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Captured {
    pub(super) path: PathBuf,
    pub(super) limit: u64,
    pub(super) found: Result<(Found, Option<FileImage>), EditError>,
}

impl Captured {
    /// Looks at an absolute `path` in a canonical folder. A file must be regular and
    /// UTF-8. The folder may be missing, as an edit makes it with the file.
    pub fn read(files: &Files, path: PathBuf, limit: u64) -> Self {
        let found = look(files, &path, limit).map_err(|error| EditError::at(&path, error));
        Self { path, limit, found }
    }

    /// What is known about the file that was there, and what it was. There is none if
    /// nothing was there, or if it is no file for an edit.
    pub fn file(&self) -> Option<(&Baseline, &FileImage)> {
        let (found, image) = self.found.as_ref().ok()?;
        found.file.as_ref().zip(image.as_ref())
    }
}

fn look(files: &Files, path: &Path, limit: u64) -> Result<(Found, Option<FileImage>), FileError> {
    let folder = (has_folder(files, path))
        .then(|| checked_parent(files, path))
        .transpose()?;
    match DocumentFile::workspace_snapshot(files, path, limit) {
        Ok((file, properties)) => {
            let image = FileImage {
                text: file.text(),
                properties: Some(properties),
            };
            let file = Some(file.into_baseline());
            Ok((Found { file, folder }, Some(image)))
        }
        Err(FileError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            check_vacant(files, path)?;
            Ok((Found { file: None, folder }, None))
        }
        Err(error) => Err(error),
    }
}

/// A closed file as a search for its replacement has read it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScannedFile {
    pub(super) file: DocumentFile,
    pub(super) properties: Properties,
    pub(super) folder: FileIdentity,
}

impl ScannedFile {
    /// Reads the UTF-8 text and what it takes to replace it.
    pub fn read(files: &Files, path: &Path, limit: u64) -> Result<Self, FileError> {
        let folder = checked_parent(files, path)?;
        let (file, properties) = DocumentFile::replacement_snapshot(files, path, limit)?;
        Ok(Self {
            file,
            properties,
            folder,
        })
    }

    /// Returns the text read by the search.
    pub fn text(&self) -> Arc<str> {
        self.file.text()
    }
}

/// Checks that nothing is at `path`, or that not even its folder exists.
pub(super) fn check_vacant(files: &Files, path: &Path) -> Result<(), FileError> {
    let folders = path.ancestors().skip(1);
    let missing = folders.take_while(|folder| !files.exists(folder)).last();
    let path = missing.unwrap_or(path);
    if new_path(files, path)? == path {
        Ok(())
    } else {
        Err(FileError::Conflict)
    }
}

pub(super) fn has_folder(files: &Files, path: &Path) -> bool {
    path.parent().is_some_and(|folder| files.exists(folder))
}
