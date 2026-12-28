//! The texts that files had, in a folder of the application's own. Each file has a
//! folder there, which holds its path and one file for each text.

use std::{
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use retrowork_host::files::{Entry, Files, TemporaryFile};
use retrowork_platform::document_file::moved_path;
use serde::{Deserialize, Serialize};
use sha2::Digest as _;

/// The most texts that are kept of one file.
const MAX_VERSIONS: usize = 100;
/// The most bytes that the texts of one file have together.
const MAX_FILE_BYTES: u64 = 16 << 20;
/// The most bytes that all texts have together.
const MAX_BYTES: u64 = 256 << 20;
/// The file with the path of the file that a folder is about.
const PATH: &str = "path";
const SAVED: &str = "saved";
/// Sorts before [`SAVED`]: what was replaced is older than what replaced it.
const REPLACED: &str = "replaced";

/// A text that a file had.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Version {
    /// When the file got the text or, for a replaced one, when it lost it.
    pub(crate) time: SystemTime,
    /// Whether something replaced the text of which nobody saw how it came.
    pub(crate) is_replaced: bool,
    pub(crate) text: Arc<str>,
}

impl Version {
    /// Names it among the versions of its file.
    pub(crate) fn id(&self) -> String {
        name(self.time, self.is_replaced)
    }
}

/// The name of the file for a version.
fn name(time: SystemTime, is_replaced: bool) -> String {
    let micros = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros();
    let kind = if is_replaced { REPLACED } else { SAVED };
    format!("{micros}-{kind}")
}

/// The file that holds a version.
struct Stored {
    path: PathBuf,
    time: SystemTime,
    is_replaced: bool,
    bytes: u64,
}

/// Where the texts are kept.
pub(crate) struct Store<'a> {
    files: &'a Files,
    folder: PathBuf,
}

impl<'a> Store<'a> {
    pub(crate) fn new(files: &'a Files, folder: PathBuf) -> Self {
        Self { files, folder }
    }

    /// Keeps a text that `file` got at `time` or, if it `is_replaced`, lost then.
    /// Nothing happens if it is the text that was kept last.
    pub(crate) fn keep(
        &self,
        file: &Path,
        time: SystemTime,
        is_replaced: bool,
        text: &str,
    ) -> io::Result<()> {
        let folder = self.folder(file);
        let stored = self.stored(&folder)?;
        if let Some(last) = stored.first()
            && (self.files.read_to_string(&last.path)).is_ok_and(|last| last == text)
        {
            return Ok(());
        }
        if stored.is_empty() {
            self.create(&folder, file)?;
        }
        let mut written = TemporaryFile::new(self.files, &folder, ".new-")?;
        written.file_mut().write_all(text.as_bytes())?;
        written.replace(&folder.join(name(time, is_replaced)))?;
        let mut bytes = text.len() as u64;
        for (count, version) in (2..).zip(&stored) {
            bytes += version.bytes;
            if count > MAX_VERSIONS || bytes > MAX_FILE_BYTES {
                self.files.remove_file(&version.path)?;
            }
        }
        Ok(())
    }

    /// The texts of `file` that were kept, the newest first.
    pub(crate) fn versions(&self, file: &Path) -> io::Result<Vec<Version>> {
        let versions = (self.stored(&self.folder(file))?.into_iter()).map(|version| {
            Ok(Version {
                time: version.time,
                is_replaced: version.is_replaced,
                text: self.files.read_to_string(&version.path)?.into(),
            })
        });
        versions.collect()
    }

    /// Lets the texts go along with a file or folder that has moved.
    pub(crate) fn moved(&self, from: &Path, to: &Path) -> io::Result<()> {
        for folder in self.folders()? {
            let Ok(file) = self.files.read_to_string(&folder.join(PATH)) else {
                continue;
            };
            let Some(file) = moved_path(Path::new(&file), from, to) else {
                continue;
            };
            let target = self.folder(&file);
            self.create(&target, &file)?;
            for version in self.stored(&folder)? {
                let name = version.path.file_name().unwrap_or_default();
                self.files.rename(&version.path, &target.join(name))?;
            }
            self.files.remove_dir_all(&folder)?;
        }
        Ok(())
    }

    /// Deletes what is older than `oldest`, and the oldest texts beyond the limit for
    /// all of them.
    pub(crate) fn clean(&self, oldest: SystemTime) -> io::Result<()> {
        let folders = self.folders()?;
        let mut all = Vec::new();
        for folder in &folders {
            all.extend(self.stored(folder)?);
        }
        all.sort_by_key(|version| std::cmp::Reverse(version.time));
        let mut bytes = 0;
        for version in all {
            bytes += version.bytes;
            if version.time < oldest || bytes > MAX_BYTES {
                self.files.remove_file(&version.path)?;
            }
        }
        for folder in folders {
            if self.stored(&folder)?.is_empty() {
                self.files.remove_dir_all(&folder)?;
            }
        }
        Ok(())
    }

    /// The folder for the texts of `file`. Its name begins as that of the file does, for
    /// people who look into it.
    fn folder(&self, file: &Path) -> PathBuf {
        let digest = sha2::Sha256::digest(file.as_os_str().as_encoded_bytes());
        let digest: String = (digest.iter().take(8))
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let name: String = name.chars().take(40).collect();
        self.folder.join(format!("{name}-{digest}"))
    }

    /// Makes the folder for the texts of `file`. Only the user can read it, because the
    /// texts may hold secrets.
    fn create(&self, folder: &Path, file: &Path) -> io::Result<()> {
        self.files.create_dir_all_with(folder, 0o700)?;
        (self.files).write(&folder.join(PATH), file.to_string_lossy().as_bytes())
    }

    fn folders(&self) -> io::Result<Vec<PathBuf>> {
        let entries = self.entries(&self.folder)?.into_iter();
        Ok(entries
            .map(|entry| self.folder.join(entry.name))
            .filter(|folder| self.files.is_dir(folder))
            .collect())
    }

    /// The versions in the folder of a file, the newest first.
    fn stored(&self, folder: &Path) -> io::Result<Vec<Stored>> {
        let entries = self.entries(folder)?.into_iter();
        let mut stored: Vec<_> = entries
            .filter_map(|entry| self.version(folder.join(entry.name)))
            .collect();
        stored.sort_by_key(|version| std::cmp::Reverse((version.time, !version.is_replaced)));
        Ok(stored)
    }

    /// The version in the file at `path`, if it is one.
    fn version(&self, path: PathBuf) -> Option<Stored> {
        let (micros, kind) = path.file_name()?.to_str()?.split_once('-')?;
        let is_replaced = match kind {
            SAVED => false,
            REPLACED => true,
            _ => return None,
        };
        let time = UNIX_EPOCH + Duration::from_micros(micros.parse().ok()?);
        Some(Stored {
            bytes: self.files.metadata(&path).ok()?.size,
            path,
            time,
            is_replaced,
        })
    }

    /// What is in `folder`, which need not be there.
    fn entries(&self, folder: &Path) -> io::Result<Vec<Entry>> {
        match self.files.read_dir(folder) {
            Ok(entries) => entries.collect(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use retrowork_host::files::Memory;

    use super::*;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn a_file_keeps_its_last_texts_and_takes_them_along() {
        let files: Files = Arc::new(Memory::new());
        let store = Store::new(&files, "/home/user/history".into());
        let texts = |file: &str| -> Vec<String> {
            let versions = store.versions(Path::new(file)).unwrap();
            (versions.iter())
                .map(|version| version.text.to_string())
                .collect()
        };
        let cart = Path::new("/shop/src/cart.rs");
        assert!(store.versions(cart).unwrap().is_empty());
        store.keep(cart, at(10), true, "one").unwrap();
        store.keep(cart, at(10), false, "two").unwrap();
        store.keep(cart, at(20), false, "two").unwrap();
        let version = |is_replaced, text: &str| Version {
            time: at(10),
            is_replaced,
            text: text.into(),
        };
        let kept = [version(false, "two"), version(true, "one")];
        assert_eq!(store.versions(cart).unwrap(), kept);
        for folder in [&store.folder, &store.folder(cart)] {
            let mode = files.metadata(folder).unwrap().mode;
            assert_eq!(mode & 0o777, 0o700, "{}", folder.display());
        }

        for second in 0..MAX_VERSIONS as u64 {
            let text = format!("text {second}");
            store.keep(cart, at(100 + second), false, &text).unwrap();
        }
        assert_eq!(texts("/shop/src/cart.rs").len(), MAX_VERSIONS);
        assert_eq!(texts("/shop/src/cart.rs")[MAX_VERSIONS - 1], "text 0");

        let other = Path::new("/shop/srcs.rs");
        store.keep(other, at(150), false, "other").unwrap();
        (store.moved(Path::new("/shop/src"), Path::new("/shop/lib"))).unwrap();
        assert!(texts("/shop/src/cart.rs").is_empty());
        assert_eq!(texts("/shop/lib/cart.rs").len(), MAX_VERSIONS);
        assert_eq!(texts("/shop/srcs.rs"), ["other"]);

        store.clean(at(198)).unwrap();
        assert_eq!(texts("/shop/lib/cart.rs"), ["text 99", "text 98"]);
        assert_eq!(store.folders().unwrap().len(), 1);
    }
}
