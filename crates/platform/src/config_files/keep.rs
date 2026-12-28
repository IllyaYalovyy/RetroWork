//! The part that runs beside the files.

use std::{
    collections::BTreeMap,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

use crossbeam_channel::{Receiver, Sender, after, bounded, never, select};
use notify::RecursiveMode;
use retrowork_host::{
    files::{Files, Watcher},
    place::Place,
    work::{Link, Lost, Told, Work},
};
use serde::{Deserialize, Serialize};

use super::Text;
use crate::{
    document_file::{self, DocumentFile, FileError},
    watch::{PATIENCE, QUIET, RECOVERY_PAUSE},
};

/// The bytes that a configuration file may have. A larger one is not read.
pub const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
/// The most files of one folder that are read, the first ones by name.
const MAX_FILES: usize = 64;
/// The name that stands for every file of a folder among the watched ones.
const ANY_FILE: &str = "*";

/// Where configuration texts are. Nothing there needs to exist.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextsAt {
    /// One file.
    File(PathBuf),
    /// The files in a folder whose names have this extension.
    Folder {
        /// The folder.
        path: PathBuf,
        /// The extension without its dot.
        extension: String,
    },
}

impl TextsAt {
    /// Whether the text of the file at `path` is wanted.
    pub(super) fn has(&self, path: &Path) -> bool {
        match self {
            Self::File(file) => file == path,
            Self::Folder {
                path: folder,
                extension,
            } => {
                path.parent() == Some(folder)
                    && path.extension().is_some_and(|it| it == extension.as_str())
            }
        }
    }
}

/// Tells the texts of files as soon as they are others than before, and writes them.
/// Goes on until the window ends it, and writes first what it was given until then.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct KeepTexts {
    pub wanted: Vec<TextsAt>,
    /// What the window has read already.
    pub known: BTreeMap<PathBuf, Text>,
}

/// What [`KeepTexts`] is asked for.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Keep {
    Rewrite(Rewrite),
    /// Follows one more file. The window has read this text, or found no file.
    Follow(PathBuf, Option<String>),
    /// Follows this file no more.
    Forget(PathBuf),
    /// Reads all files again and answers with [`Kept::Looked`].
    Look,
}

/// Replaces the text of a file, unless it is another than `from` by now. Without
/// `from`, the file and its folder are made.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Rewrite {
    pub path: PathBuf,
    pub from: Option<String>,
    pub text: String,
}

/// What [`KeepTexts`] tells.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Kept {
    /// New texts, and `None` for files that are gone.
    Texts(BTreeMap<PathBuf, Option<Text>>),
    /// All texts were told that the files had after a [`Keep::Look`].
    Looked,
    /// What became of a [`Rewrite`]. Its text is not told once more.
    Rewritten(PathBuf, Result<(), NotWritten>),
}

/// Why a text was not written.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum NotWritten {
    /// The file has another text, which was told before this.
    Changed,
    Failed(String),
}

impl NotWritten {
    /// The reason in words.
    pub(super) fn reason(&self) -> String {
        match self {
            Self::Changed => "another program has just changed it".into(),
            Self::Failed(reason) => reason.clone(),
        }
    }
}

/// Tells the user that a file keeps its text.
pub(super) fn unwritten(path: &Path, reason: &str) -> String {
    format!("Cannot change {}: {reason}", path.display())
}

impl Work for KeepTexts {
    const NAME: &'static str = "keep texts";
    type Request = Keep;
    type Event = Kept;
    /// Why the texts are not kept any more.
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Keep, Kept>) -> Self::Answer {
        let files = place.files();
        let Self {
            mut wanted,
            mut known,
        } = self;
        let (send, changes) = bounded(1);
        let mut watch = Watch::new(files, send);
        loop {
            // Watching before reading means that a change made meanwhile is either
            // read here or noticed afterwards.
            let is_watched = watch.follow(&wanted);
            tell_new(files, &wanted, &mut known, link);
            // The system can have no watch left, or refuse one. Then the files are read
            // again from time to time.
            let pause = match is_watched {
                true => never(),
                false => after(RECOVERY_PAUSE),
            };
            select! {
                recv(link.requests()) -> request => match request {
                    Ok(Keep::Rewrite(rewrite)) => {
                        let written = rewrite.write(files);
                        let Rewrite { path, from, text } = rewrite;
                        let result = written.map_err(|error| {
                            tell_new(files, &wanted, &mut known, link);
                            let now = known.get(&path).and_then(|text| text.as_ref().ok());
                            if now == from.as_ref() {
                                NotWritten::Failed(error.to_string())
                            } else {
                                NotWritten::Changed
                            }
                        });
                        if result.is_ok() {
                            known.insert(path.clone(), Ok(text));
                        }
                        link.tell(Kept::Rewritten(path, result));
                    }
                    Ok(Keep::Follow(path, text)) => {
                        known.extend(text.map(|text| (path.clone(), Ok(text))));
                        wanted.push(TextsAt::File(path));
                    }
                    Ok(Keep::Forget(path)) => {
                        known.remove(&path);
                        wanted.retain(|it| *it != TextsAt::File(path.clone()));
                    }
                    Ok(Keep::Look) => {
                        tell_new(files, &wanted, &mut known, link);
                        link.tell(Kept::Looked);
                    }
                    Err(_) => return Ok(()),
                },
                recv(changes) -> _ => wait_until_quiet(&changes),
                recv(pause) -> _ => {}
            }
        }
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }

    fn unheard(told: Told<&Kept, &Self::Answer>) -> Option<String> {
        match told {
            Told::Event(Kept::Rewritten(path, Err(problem))) => {
                Some(unwritten(path, &problem.reason()))
            }
            Told::Ended(Err(reason)) => Some(format!(
                "The last changes of settings can be lost: {reason}"
            )),
            _ => None,
        }
    }
}

/// Lets a program that empties a file before it writes it come to its end.
fn wait_until_quiet(changes: &Receiver<()>) {
    let start = Instant::now();
    while start.elapsed() < PATIENCE && changes.recv_timeout(QUIET).is_ok() {}
}

/// Tells what is not `known` yet.
fn tell_new(
    files: &Files,
    wanted: &[TextsAt],
    known: &mut BTreeMap<PathBuf, Text>,
    link: &Link<Keep, Kept>,
) {
    let now = read_all(files, wanted);
    let gone = known.keys().filter(|path| !now.contains_key(*path));
    let mut news: BTreeMap<_, _> = gone.map(|path| (path.clone(), None)).collect();
    let new = (now.iter()).filter(|(path, text)| known.get(*path) != Some(text));
    news.extend(new.map(|(path, text)| (path.clone(), Some(text.clone()))));
    if !news.is_empty() {
        link.tell(Kept::Texts(news));
        *known = now;
    }
}

/// The texts of all files that exist.
pub(super) fn read_all(files: &Files, wanted: &[TextsAt]) -> BTreeMap<PathBuf, Text> {
    let mut texts = BTreeMap::new();
    for wanted in wanted {
        let paths = match wanted {
            TextsAt::File(path) => vec![path.clone()],
            TextsAt::Folder { path, extension } => {
                let entries = files.read_dir(path).into_iter().flatten().flatten();
                let paths = entries.map(|entry| path.join(entry.name));
                let mut paths: Vec<_> = paths
                    .filter(|path| path.extension().is_some_and(|it| it == extension.as_str()))
                    .collect();
                paths.sort();
                paths.truncate(MAX_FILES);
                paths
            }
        };
        texts.extend((paths.into_iter()).filter_map(|path| {
            let text = read(files, &path)?;
            Some((path, text))
        }));
    }
    texts
}

/// Reads a file. `None` when there is none.
fn read(files: &Files, path: &Path) -> Option<Text> {
    let text = files.read_to_string_up_to(path, MAX_CONFIG_BYTES);
    let reason = match text {
        Ok(text) => return Some(Ok(text)),
        Err(error) => match error.kind() {
            ErrorKind::NotFound => return None,
            ErrorKind::FileTooLarge => format!("is larger than {} KiB", MAX_CONFIG_BYTES / 1024),
            _ => format!("cannot be read: {error}"),
        },
    };
    Some(Err(reason))
}

impl Rewrite {
    /// Writes the text, unless the file has another one than expected.
    fn write(&self, files: &Files) -> Result<(), FileError> {
        let Some(from) = &self.from else {
            if let Some(folder) = self.path.parent() {
                files.create_dir_all(folder)?;
            }
            return document_file::create(files, &self.path, &self.text);
        };
        let file = DocumentFile::open(files, &self.path, MAX_CONFIG_BYTES)?;
        if *file.text() != **from {
            return Err(FileError::Conflict);
        }
        file.into_baseline().save(files, &self.text)
    }
}

/// Watches the folders that hold the files, or their nearest existing ancestors while
/// they are missing. Any number of events between two looks count as one.
struct Watch<'a> {
    files: &'a Files,
    changed: Sender<()>,
    /// What an event has to touch.
    entries: Arc<Mutex<Vec<PathBuf>>>,
    folders: Vec<PathBuf>,
    watcher: Option<Box<dyn Watcher>>,
}

impl<'a> Watch<'a> {
    fn new(files: &'a Files, changed: Sender<()>) -> Self {
        Self {
            files,
            changed,
            entries: Arc::default(),
            folders: Vec::new(),
            watcher: None,
        }
    }

    /// Watches the files where they are now. Returns whether that is possible for all.
    fn follow(&mut self, wanted: &[TextsAt]) -> bool {
        let entries = watched_entries(self.files, wanted);
        let is_watched = self.place(entries.clone());
        // A link could have changed before its folder was first watched. The watch that
        // was just placed notices any later replacement.
        let current = watched_entries(self.files, wanted);
        if current == entries {
            is_watched
        } else {
            self.place(current)
        }
    }

    /// Watches the nearest folder above each entry, then stops watching those that are
    /// needed no more, also farther ones that a nearer one has replaced. So no change
    /// is missed in between. Every needed folder is watched again, because one that was
    /// removed and made again has lost its earlier watch.
    fn place(&mut self, entries: Vec<PathBuf>) -> bool {
        (self.entries.lock().unwrap_or_else(PoisonError::into_inner)).clone_from(&entries);
        if entries.is_empty() {
            // Each user can only have few watchers.
            self.watcher = None;
            self.folders.clear();
            return true;
        }
        let watcher = match &mut self.watcher {
            Some(watcher) => watcher,
            None => match start(self.files, &self.entries, &self.changed) {
                Ok(watcher) => self.watcher.insert(watcher),
                Err(_) => return false,
            },
        };
        let files = self.files;
        let Placement {
            folders,
            superseded,
            errors,
        } = place(files, &entries, |folder| {
            // A folder can become a link after the paths were resolved. Then its parent
            // is watched until they are resolved again.
            if files.canonicalize(folder).as_deref().ok() != Some(folder) {
                return Err(notify::Error::path_not_found().add_path(folder.to_owned()));
            }
            watcher.watch(folder, RecursiveMode::NonRecursive)
        });
        let mut unneeded: Vec<&PathBuf> = (self.folders.iter().chain(&superseded))
            .filter(|folder| !folders.contains(folder))
            .collect();
        unneeded.sort();
        unneeded.dedup();
        for folder in unneeded {
            let _ = watcher.unwatch(folder);
        }
        self.folders = folders;
        errors.is_empty()
    }
}

/// Starts a watcher that tells of changes at the entries.
fn start(
    files: &Files,
    entries: &Arc<Mutex<Vec<PathBuf>>>,
    changed: &Sender<()>,
) -> notify::Result<Box<dyn Watcher>> {
    let (entries, changed) = (Arc::clone(entries), changed.clone());
    files.watcher(Box::new(move |event: notify::Result<notify::Event>| {
        // An error may mean lost events, so it is treated as a change.
        let is_meant = event.map_or(true, |event| {
            let entries = entries.lock().unwrap_or_else(PoisonError::into_inner);
            event.need_rescan() || touches(&event, &entries)
        });
        if is_meant {
            // One that waits already stands for this one as well.
            let _ = changed.try_send(());
        }
    }))
}

/// Whether `event` names one of the entries or a folder above one.
fn touches(event: &notify::Event, entries: &[PathBuf]) -> bool {
    let is_meant = |path: &PathBuf, entry: &PathBuf| {
        entry.starts_with(path) || (entry.ends_with(ANY_FILE) && entry.parent() == path.parent())
    };
    (event.paths.iter()).any(|path| entries.iter().any(|entry| is_meant(path, entry)))
}

/// The files, and the links on the way to them, under their real folders.
fn watched_entries(files: &Files, wanted: &[TextsAt]) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    for wanted in wanted {
        let path = match wanted {
            TextsAt::File(path) => path.clone(),
            TextsAt::Folder { path, .. } => path.join(ANY_FILE),
        };
        add_entries(files, path, &mut entries);
    }
    entries.sort();
    entries.dedup();
    entries
}

/// Adds the links on the way to `path` and what is at its end. If a part of the path
/// is missing, that part is added, so that its creation is noticed. Gives up in a
/// circle of links.
fn add_entries(files: &Files, mut path: PathBuf, entries: &mut Vec<PathBuf>) {
    'links: for _ in 0..=40 {
        let mut resolved = PathBuf::new();
        let mut components = path.components();
        while let Some(component) = components.next() {
            match component {
                Component::ParentDir => {
                    resolved.pop();
                    continue;
                }
                Component::Normal(_) => resolved.push(component),
                _ => {
                    resolved.push(component);
                    continue;
                }
            }
            let Ok(metadata) = files.symlink_metadata(&resolved) else {
                break;
            };
            if metadata.is_symlink() {
                entries.push(resolved.clone());
                let Ok(target) = files.read_link(&resolved) else {
                    return;
                };
                resolved.pop();
                path = resolved.join(target).join(components.as_path());
                continue 'links;
            }
            if !metadata.is_dir() {
                break;
            }
        }
        entries.push(resolved);
        return;
    }
}

/// Where the watches ended up.
#[derive(Debug, Default)]
struct Placement {
    /// The folders that stay watched, sorted and without repeats.
    folders: Vec<PathBuf>,
    /// Folders watched on the way that a nearer folder replaced.
    superseded: Vec<PathBuf>,
    /// One error for each entry none of whose folders could be watched.
    errors: Vec<notify::Error>,
}

/// Watches, for each entry, the nearest folder above it that exists and that `watch`
/// accepts. A folder that vanished or refuses a watch passes to its parent.
fn place(
    files: &Files,
    entries: &[PathBuf],
    mut watch: impl FnMut(&Path) -> notify::Result<()>,
) -> Placement {
    let mut placement = Placement::default();
    for entry in entries {
        match watch_nearest(files, entry, &mut watch, &mut placement.superseded) {
            Ok(folder) => placement.folders.push(folder),
            Err(error) => placement.errors.push(error),
        }
    }
    placement.folders.sort();
    placement.folders.dedup();
    placement
}

/// Watches the nearest existing folder above `entry` that `watch` accepts.
///
/// A folder made below the watched one before its watch began would bring no event,
/// and changes inside it none either. So after each watch this looks again and watches
/// a nearer folder that has appeared, recording the farther one in `superseded`. Each
/// look tries again every existing folder nearer than the watched one, including any
/// whose watch failed, as it may have been made again. A round goes on only when it
/// watched a nearer folder, so there are at most as many rounds as folders above the
/// entry, and each folder is tried at most once per round.
fn watch_nearest(
    files: &Files,
    entry: &Path,
    watch: &mut impl FnMut(&Path) -> notify::Result<()>,
    superseded: &mut Vec<PathBuf>,
) -> notify::Result<PathBuf> {
    let mut failure = notify::Error::path_not_found().add_path(entry.to_owned());
    let mut watched: Option<&Path> = None;
    loop {
        let candidates: Vec<&Path> = entry
            .ancestors()
            .skip(1)
            .take_while(|folder| Some(*folder) != watched)
            .filter(|folder| files.is_dir(folder))
            .collect();
        let mut nearer = None;
        for folder in candidates {
            match watch(folder) {
                Ok(()) => {
                    nearer = Some(folder);
                    break;
                }
                Err(error) => failure = error,
            }
        }
        let Some(folder) = nearer else { break };
        superseded.extend(watched.map(Path::to_path_buf));
        watched = Some(folder);
    }
    watched.map(Path::to_path_buf).ok_or(failure)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use retrowork_host::files::Disk;

    use super::*;

    fn disk() -> Files {
        Arc::new(Disk)
    }

    #[test]
    fn a_refused_or_vanished_folder_passes_to_its_parent() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        fs::create_dir_all(root.join("refused")).unwrap();
        fs::create_dir_all(root.join("vanished")).unwrap();
        let files = [
            root.join("refused/settings.toml"),
            root.join("vanished/settings.toml"),
        ];
        let mut tried = Vec::new();
        let Placement {
            folders,
            superseded,
            errors,
        } = place(&disk(), &files, |folder| {
            tried.push(folder.to_path_buf());
            if folder.ends_with("refused") {
                Err(notify::Error::generic("refused"))
            } else if folder.ends_with("vanished") {
                Err(notify::Error::path_not_found())
            } else {
                Ok(())
            }
        });
        assert!(errors.is_empty(), "{errors:?}");
        assert!(superseded.is_empty(), "{superseded:?}");
        assert_eq!(folders, [root.to_path_buf()]);
        // Each refusing folder is tried again once after its parent is
        // watched; refusing again ends the placement of that file.
        assert_eq!(
            tried,
            [
                root.join("refused"),
                root.to_path_buf(),
                root.join("refused"),
                root.join("vanished"),
                root.to_path_buf(),
                root.join("vanished"),
            ]
        );
    }

    #[test]
    fn a_folder_recreated_after_its_watch_failed_is_watched_again() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let folder = root.join(".retrowork");
        fs::create_dir(&folder).unwrap();
        let files = [folder.join("settings.toml")];
        let mut tried = Vec::new();
        let Placement {
            folders,
            superseded,
            errors,
        } = place(&disk(), &files, |asked| {
            tried.push(asked.to_path_buf());
            if asked == folder && tried.len() == 1 {
                fs::remove_dir(&folder).unwrap();
                return Err(notify::Error::path_not_found());
            }
            if asked == root {
                fs::create_dir(&folder).unwrap();
            }
            Ok(())
        });
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(tried, [folder.clone(), root.to_path_buf(), folder.clone()]);
        assert_eq!(folders, std::slice::from_ref(&folder));
        assert_eq!(superseded, [root.to_path_buf()]);
    }

    #[test]
    fn a_file_without_a_watchable_folder_does_not_stop_the_others() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        fs::create_dir_all(root.join("one")).unwrap();
        fs::create_dir_all(root.join("two")).unwrap();
        let files = [
            root.join("one/settings.toml"),
            root.join("two/settings.toml"),
        ];
        let accepted = root.join("two");
        let Placement {
            folders, errors, ..
        } = place(&disk(), &files, |folder| {
            if folder == accepted {
                Ok(())
            } else {
                Err(notify::Error::generic("refused"))
            }
        });
        assert_eq!(folders, std::slice::from_ref(&accepted));
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].to_string(), "refused");
    }

    #[test]
    fn a_folder_that_appears_while_its_parent_is_watched_is_watched_too() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let files = [root.join(".retrowork/settings.toml")];
        let mut tried = Vec::new();
        let Placement {
            folders,
            superseded,
            errors,
        } = place(&disk(), &files, |folder| {
            tried.push(folder.to_path_buf());
            if folder == root {
                fs::create_dir(root.join(".retrowork")).unwrap();
            }
            Ok(())
        });
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(tried, [root.to_path_buf(), root.join(".retrowork")]);
        assert_eq!(folders, [root.join(".retrowork")]);
        assert_eq!(superseded, [root.to_path_buf()]);
    }

    #[test]
    fn a_save_in_a_folder_created_during_placement_is_notified() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let file = root.join(".retrowork/settings.toml");
        let (sender, receiver) = std::sync::mpsc::channel();
        let mut watcher = notify::recommended_watcher(sender).unwrap();
        let mut created = false;
        let placement = place(&disk(), std::slice::from_ref(&file), |folder| {
            let watched = watcher.watch(folder, RecursiveMode::NonRecursive);
            if !created {
                created = true;
                fs::create_dir(root.join(".retrowork")).unwrap();
            }
            watched
        });
        assert_eq!(placement.folders, [root.join(".retrowork")]);
        expect_event_for(&file, &receiver);
    }

    #[test]
    fn a_save_in_a_folder_recreated_during_placement_is_notified() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let folder = root.join(".retrowork");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("settings.toml");
        let (sender, receiver) = std::sync::mpsc::channel();
        let mut watcher = notify::recommended_watcher(sender).unwrap();
        let mut failed = false;
        let placement = place(&disk(), std::slice::from_ref(&file), |asked| {
            if asked == folder && !failed {
                failed = true;
                fs::remove_dir(&folder).unwrap();
            } else if asked == root {
                // Recreated before the parent's watch begins, so the parent
                // sees no event for it.
                fs::create_dir(&folder).unwrap();
            }
            watcher.watch(asked, RecursiveMode::NonRecursive)
        });
        assert!(failed);
        assert_eq!(placement.folders, std::slice::from_ref(&folder));
        expect_event_for(&file, &receiver);
    }

    /// Saves `file` and waits, at most ten seconds, for an event that names it.
    fn expect_event_for(
        file: &Path,
        receiver: &std::sync::mpsc::Receiver<notify::Result<notify::Event>>,
    ) {
        fs::write(file, "[sample]\nlimit = 1\n").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let event = receiver
                .recv_timeout(left)
                .expect("an event for the saved file")
                .unwrap();
            if event.paths.iter().any(|path| path == file) {
                break;
            }
        }
    }
}
