//! Files and folders that go away unless they are kept.

use std::{
    io,
    path::{Path, PathBuf},
};

use super::{File, Files, Open};

/// The letters and digits after the prefix of a temporary name.
pub const RANDOM_LETTERS: usize = 8;
/// How often a taken name is tried again with another one.
const ATTEMPTS: usize = 64;

/// Calls `make` with new names in `folder` until one is free.
fn in_folder<T>(
    folder: &Path,
    prefix: &str,
    make: impl Fn(&Path) -> io::Result<T>,
) -> io::Result<(PathBuf, T)> {
    for _ in 0..ATTEMPTS {
        let random: String = std::iter::repeat_with(fastrand::alphanumeric)
            .take(RANDOM_LETTERS)
            .collect();
        let path = folder.join(format!("{prefix}{random}"));
        match make(&path) {
            Ok(made) => return Ok((path, made)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free name for a temporary entry",
    ))
}

/// A new file. Dropping it removes it, unless it got its final name.
pub struct TemporaryFile {
    files: Files,
    /// `None` once the file is no longer temporary.
    path: Option<PathBuf>,
    file: File,
}

impl TemporaryFile {
    /// Makes an empty file in `folder` whose name starts with `prefix`. Only this
    /// user may use it.
    pub fn new(files: &Files, folder: &Path, prefix: &str) -> io::Result<Self> {
        Self::opened(files, folder, prefix, Open::new_file().with_mode(0o600))
    }

    /// The same with the rights that any new file of this user gets.
    pub fn with_usual_rights(files: &Files, folder: &Path, prefix: &str) -> io::Result<Self> {
        Self::opened(files, folder, prefix, Open::new_file())
    }

    fn opened(files: &Files, folder: &Path, prefix: &str, how: Open) -> io::Result<Self> {
        let (path, file) = in_folder(folder, prefix, |path| files.open_with(path, how))?;
        Ok(Self {
            files: Files::clone(files),
            path: Some(path),
            file,
        })
    }

    /// Where the file is now.
    pub fn path(&self) -> &Path {
        self.path.as_deref().expect("only its end takes the path")
    }

    /// The open file.
    pub fn file(&self) -> &File {
        &self.file
    }

    /// The open file, for writing to it.
    pub fn file_mut(&mut self) -> &mut File {
        &mut self.file
    }

    /// Leaves the file where it is.
    pub fn keep(mut self) -> (PathBuf, File) {
        let path = self.path.take().expect("only its end takes the path");
        (path, self.file.clone())
    }

    /// Gives the file its final name, and replaces a file that has it. On an
    /// error it is removed.
    pub fn replace(self, path: &Path) -> io::Result<File> {
        self.files.rename(self.path(), path)?;
        Ok(self.keep().1)
    }

    /// Gives the file its final name, and fails when it is taken. On an error it
    /// is removed.
    pub fn publish(self, path: &Path) -> io::Result<File> {
        self.files.rename_new(self.path(), path)?;
        Ok(self.keep().1)
    }
}

impl std::fmt::Debug for TemporaryFile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("TemporaryFile")
            .field(&self.path)
            .finish()
    }
}

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = self.files.remove_file(path);
        }
    }
}

/// A new folder that only this user may use. Dropping it removes it with
/// everything in it, unless it is kept.
pub struct TemporaryFolder {
    files: Files,
    /// `None` once the folder is no longer temporary.
    path: Option<PathBuf>,
}

impl TemporaryFolder {
    /// Makes an empty folder in `parent` whose name starts with `prefix`.
    pub fn new(files: &Files, parent: &Path, prefix: &str) -> io::Result<Self> {
        in_folder(parent, prefix, |path| Self::at(files, path)).map(|(_, folder)| folder)
    }

    /// Makes an empty folder at `path`, for code that has to find it after a crash.
    pub fn at(files: &Files, path: &Path) -> io::Result<Self> {
        files.create_dir_with(path, 0o700)?;
        Ok(Self {
            files: Files::clone(files),
            path: Some(path.to_owned()),
        })
    }

    /// Where the folder is.
    pub fn path(&self) -> &Path {
        self.path.as_deref().expect("only its end takes the path")
    }

    /// Leaves the folder where it is.
    pub fn keep(mut self) -> PathBuf {
        self.path.take().expect("only its end takes the path")
    }
}

impl std::fmt::Debug for TemporaryFolder {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("TemporaryFolder")
            .field(&self.path)
            .finish()
    }
}

impl Drop for TemporaryFolder {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = self.files.remove_dir_all(path);
        }
    }
}
