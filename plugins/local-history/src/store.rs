//! The texts that files had, in a folder of the application's own. Each file has a
//! folder there, which holds its path and one file for each text.

use std::{
    fs, io,
    io::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use retrowork_platform::document_file::moved_path;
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
#[derive(Clone, Debug, PartialEq, Eq)]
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
struct Entry {
    path: PathBuf,
    time: SystemTime,
    is_replaced: bool,
    bytes: u64,
}

impl Entry {
    fn read(file: &fs::DirEntry) -> Option<Self> {
        let name = file.file_name();
        let (micros, kind) = name.to_str()?.split_once('-')?;
        let is_replaced = match kind {
            SAVED => false,
            REPLACED => true,
            _ => return None,
        };
        Some(Self {
            path: file.path(),
            time: UNIX_EPOCH + Duration::from_micros(micros.parse().ok()?),
            is_replaced,
            bytes: file.metadata().ok()?.len(),
        })
    }
}

/// Where the texts are kept.
pub(crate) struct Store(pub(crate) PathBuf);

impl Store {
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
        let entries = entries(&folder)?;
        if let Some(last) = entries.first()
            && fs::read_to_string(&last.path).is_ok_and(|last| last == text)
        {
            return Ok(());
        }
        if entries.is_empty() {
            create_private(&folder)?;
            fs::write(folder.join(PATH), file.to_string_lossy().as_bytes())?;
        }
        let mut written = tempfile::NamedTempFile::new_in(&folder)?;
        written.write_all(text.as_bytes())?;
        written.persist(folder.join(name(time, is_replaced)))?;
        let mut bytes = text.len() as u64;
        for (count, entry) in (2..).zip(&entries) {
            bytes += entry.bytes;
            if count > MAX_VERSIONS || bytes > MAX_FILE_BYTES {
                fs::remove_file(&entry.path)?;
            }
        }
        Ok(())
    }

    /// The texts of `file` that were kept, the newest first.
    pub(crate) fn versions(&self, file: &Path) -> io::Result<Vec<Version>> {
        let versions = entries(&self.folder(file))?.into_iter().map(|entry| {
            Ok(Version {
                time: entry.time,
                is_replaced: entry.is_replaced,
                text: fs::read_to_string(&entry.path)?.into(),
            })
        });
        versions.collect()
    }

    /// Lets the texts go along with a file or folder that has moved.
    pub(crate) fn moved(&self, from: &Path, to: &Path) -> io::Result<()> {
        for folder in self.folders()? {
            let Ok(file) = fs::read_to_string(folder.join(PATH)) else {
                continue;
            };
            let Some(file) = moved_path(Path::new(&file), from, to) else {
                continue;
            };
            let target = self.folder(&file);
            create_private(&target)?;
            for entry in entries(&folder)? {
                let name = entry.path.file_name().unwrap_or_default();
                fs::rename(&entry.path, target.join(name))?;
            }
            fs::write(target.join(PATH), file.to_string_lossy().as_bytes())?;
            fs::remove_dir_all(&folder)?;
        }
        Ok(())
    }

    /// Deletes what is older than `oldest`, and the oldest texts beyond the limit for
    /// all of them.
    pub(crate) fn clean(&self, oldest: SystemTime) -> io::Result<()> {
        let folders = self.folders()?;
        let mut all = Vec::new();
        for folder in &folders {
            all.extend(entries(folder)?);
        }
        all.sort_by_key(|entry| std::cmp::Reverse(entry.time));
        let mut bytes = 0;
        for entry in all {
            bytes += entry.bytes;
            if entry.time < oldest || bytes > MAX_BYTES {
                fs::remove_file(&entry.path)?;
            }
        }
        for folder in folders {
            if entries(&folder)?.is_empty() {
                fs::remove_dir_all(&folder)?;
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
        self.0.join(format!("{name}-{digest}"))
    }

    fn folders(&self) -> io::Result<Vec<PathBuf>> {
        let folders = match fs::read_dir(&self.0) {
            Ok(folders) => folders,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let folders: Vec<_> =
            (folders.map(|folder| Ok(folder?.path()))).collect::<io::Result<_>>()?;
        Ok(folders
            .into_iter()
            .filter(|folder| folder.is_dir())
            .collect())
    }
}

/// The versions in the folder of a file, the newest first.
fn entries(folder: &Path) -> io::Result<Vec<Entry>> {
    let files = match fs::read_dir(folder) {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut entries = Vec::new();
    for file in files {
        entries.extend(Entry::read(&file?));
    }
    entries.sort_by_key(|entry| std::cmp::Reverse((entry.time, !entry.is_replaced)));
    Ok(entries)
}

/// Creates a folder that only the user can read, because the texts may hold secrets.
fn create_private(folder: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn a_file_keeps_its_last_texts_and_takes_them_along() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store(folder.path().join("history"));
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
