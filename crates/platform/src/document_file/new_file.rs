//! Makes new files for a window, which looks at each path before it is used.

use std::{io::ErrorKind, path::PathBuf};

use retrowork_host::{
    place::Place,
    work::{Lost, Question},
};
use serde::{Deserialize, Serialize};

use super::{FileError, create, create_new_file, new_path, resolve};

/// Finds the path of a file that does not exist yet, without links.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FindNewPath(pub PathBuf);

impl Question for FindNewPath {
    const NAME: &'static str = "find a new path";
    /// Fails when something is there, or when its folder is missing.
    type Answer = Result<PathBuf, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let path = new_path(place.files(), &self.0).map_err(|error| error.to_string())?;
        if path.to_str().is_none() {
            return Err("its resolved path is not valid UTF-8".into());
        }
        Ok(path)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Writes a file at the path that [`FindNewPath`] has found, unless something is there
/// by now. A failed write can leave a part of the file.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateFile {
    /// The path without links.
    pub path: PathBuf,
    /// What the file is to hold.
    pub text: String,
}

impl Question for CreateFile {
    const NAME: &'static str = "create a file";
    type Answer = Result<(), String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let files = place.files();
        let create = || {
            if resolve(files, &self.path)? != self.path {
                return Err(FileError::Conflict);
            }
            create_new_file(files, &self.path, &self.text).map(drop)
        };
        create().map_err(|error| error.to_string())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Makes a file with this text, and its folder, unless there is one already.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnsureFile {
    /// The path, which may lead over links.
    pub path: PathBuf,
    /// What a new file is to hold.
    pub text: String,
}

impl Question for EnsureFile {
    const NAME: &'static str = "ensure a file";
    type Answer = Result<(), String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let files = place.files();
        let make = || {
            if let Some(folder) = self.path.parent() {
                files.create_dir_all(folder)?;
            }
            create(files, &self.path, &self.text)
        };
        match make() {
            Err(FileError::Io(error)) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
            made => made.map_err(|error| error.to_string()),
        }
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}
