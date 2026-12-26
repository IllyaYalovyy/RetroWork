//! Crash-safe storage of versioned JSON files: workbench state and
//! crash-recovery snapshots.
//!
//! Rules this module enforces:
//! - Readers never see a partly written file: a save writes a uniquely named
//!   temporary file in the same directory, fsyncs it and renames it over the
//!   target. A failure before the rename leaves the previous file intact.
//!   After the rename the directory is fsynced (on Unix) to make the
//!   replacement durable; if only that step fails, the new state is already
//!   in place and the error says so.
//! - Concurrent saves to one path never corrupt it: each uses its own
//!   temporary file and the last rename wins. Writers are not otherwise
//!   coordinated; one application instance per state directory is assumed.
//! - A file that cannot be understood is never overwritten or deleted. It is
//!   moved aside under a new name and reported, and the session starts fresh.
//! - A file written by a newer schema is left exactly as it is, and the
//!   session does not save over it.
//! - New files are readable and writable only by their owner on Unix.

use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

/// Version of [`PersistedState`]'s layout. Bump on incompatible change and
/// add a migration in [`StateStore::load`].
pub const STATE_SCHEMA_VERSION: u32 = 1;

/// An open document as saved: what opens it again, and its own state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PersistedDocument {
    /// The kind of resource, which selects the plugin that opens it.
    pub kind: String,
    /// What the plugin opens, such as a path.
    pub resource: String,
    /// Candidate aliases remembered for the canonical resource.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opened_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// The document's own saved state; `None` when it has none.
    pub state: Option<Value>,
}

/// Two editor groups as saved. Documents are named by their position in
/// [`PersistedState::documents`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PersistedSplit {
    /// Which way the groups are arranged.
    pub axis: crate::SplitAxis,
    /// The share of the document area that the first group takes.
    pub share: f32,
    /// The tabs of the first and the second group, in tab order.
    pub tabs: [Vec<usize>; 2],
    /// The front tab of the first and the second group.
    pub active: [Option<usize>; 2],
    /// Whether the second group has the keyboard focus.
    pub second_focused: bool,
}

/// How large the application's window is, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowSize {
    /// Its width while it is not maximized.
    pub width: f32,
    /// Its height while it is not maximized.
    pub height: f32,
    /// Whether it fills the screen.
    pub maximized: bool,
}

/// Everything restored at the next start.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistedState {
    /// The schema version the file was written with.
    pub schema: u32,
    #[serde(default)]
    /// The open documents, in tab order.
    pub documents: Vec<PersistedDocument>,
    /// The front tab of the focused editor group.
    #[serde(default)]
    pub active_document: Option<usize>,
    /// The pinned tabs of each editor group, by position in `documents`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned: Vec<Vec<usize>>,
    /// The editor groups, when the documents were shown in two.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<PersistedSplit>,
    /// Active view id per dock location, as [`crate::ViewLocation::as_str`] names it.
    #[serde(default)]
    pub active_views: BTreeMap<String, String>,
    /// The dock layout as [`crate::DockLayout`] serializes it. Kept loose so
    /// that a layout that cannot be used does not cost the session its
    /// documents. A missing field is a session saved before layouts existed;
    /// any value that is present, `null` included, must be a usable layout.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub layout: Option<Value>,
    /// How large the window was. Something that is not a size counts as missing.
    #[serde(
        default,
        deserialize_with = "readable",
        skip_serializing_if = "Option::is_none"
    )]
    pub window: Option<WindowSize>,
    /// The profile in use, which `active_views` and `layout` belong to, and how
    /// the others were left. A session saved before there were profiles has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profiles: Option<crate::profiles::SavedProfiles>,
    /// The session of each module that keeps one, by module id. A module
    /// that is not loaded keeps its entry until it is loaded again.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub modules: BTreeMap<String, Value>,
}

/// Reads a field that is present as `Some`, even when its value is `null`.
fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// Reads a field that is not worth losing the others for.
fn readable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: DeserializeOwned,
{
    Ok(serde_json::from_value(Value::deserialize(deserializer)?).ok())
}

/// What [`StateStore::load`] found.
#[derive(Debug, PartialEq)]
pub enum LoadOutcome<T = PersistedState> {
    /// No state file exists yet.
    Fresh,
    /// The saved state was read.
    Loaded(T),
    /// The file was unreadable as state; it now lives at `moved_to`.
    Quarantined {
        /// Where the unreadable file was moved to.
        moved_to: PathBuf,
        /// What was wrong with it.
        reason: String,
    },
    /// The file belongs to a newer version and was left untouched. Saving is
    /// disabled for this store.
    NewerSchema {
        /// The version the file was written with.
        found: u32,
    },
}

/// Reads and atomically replaces one versioned JSON file.
pub struct StateStore {
    path: PathBuf,
    read_only: bool,
    before_save: Option<Box<dyn Fn() + Send>>,
}

impl StateStore {
    /// A store backed by `path`. Nothing is read or created yet.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            read_only: false,
            before_save: None,
        }
    }

    /// Runs `hook` on the saving thread ahead of every save, so that a test
    /// can hold a save as a stalled disk would.
    pub fn before_save(mut self, hook: impl Fn() + Send + 'static) -> Self {
        self.before_save = Some(Box::new(hook));
        self
    }

    /// The file this store reads and replaces.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether saving is disabled because the file is from a newer version.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Reads the state file. A file that cannot be understood is moved aside
    /// and reported; a file from a newer schema makes this store read-only.
    /// Errors are I/O failures other than a missing file.
    pub fn load(&mut self) -> io::Result<LoadOutcome> {
        self.load_versioned(STATE_SCHEMA_VERSION, u64::MAX)
    }

    /// Reads a file of layout `T` whose numeric `schema` field must equal
    /// `version`, following the same rules as [`Self::load`]. Reads at most
    /// `limit` bytes; a larger file is quarantined.
    pub(crate) fn load_versioned<T: DeserializeOwned>(
        &mut self,
        version: u32,
        limit: u64,
    ) -> io::Result<LoadOutcome<T>> {
        let mut bytes = Vec::new();
        match File::open(&self.path) {
            Ok(file) => file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(LoadOutcome::Fresh);
            }
            Err(error) => return Err(error),
        };
        if bytes.len() as u64 > limit {
            return self.quarantine(format!("larger than the {limit} byte limit"));
        }
        // Read the schema number first: a newer file may not deserialize as
        // today's layout, and that must not be mistaken for corruption.
        let schema = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| value.get("schema").and_then(Value::as_u64));
        match schema {
            Some(found) if found > u64::from(version) => {
                self.read_only = true;
                Ok(LoadOutcome::NewerSchema {
                    found: u32::try_from(found).unwrap_or(u32::MAX),
                })
            }
            Some(found) if found == u64::from(version) => {
                match serde_json::from_slice::<T>(&bytes) {
                    Ok(state) => Ok(LoadOutcome::Loaded(state)),
                    Err(error) => self.quarantine(error.to_string()),
                }
            }
            Some(found) => self.quarantine(format!("unsupported schema version {found}")),
            None => self.quarantine("no numeric `schema` field".to_owned()),
        }
    }

    /// Moves the file aside under an unused `.corrupt-<n>` name.
    pub(crate) fn quarantine<T>(&self, reason: String) -> io::Result<LoadOutcome<T>> {
        let moved_to = (1u32..)
            .map(|n| {
                let mut name = self.path.as_os_str().to_owned();
                name.push(format!(".corrupt-{n}"));
                PathBuf::from(name)
            })
            .find(|candidate| !candidate.exists())
            .expect("an unused quarantine name exists");
        fs::rename(&self.path, &moved_to)?;
        Ok(LoadOutcome::Quarantined { moved_to, reason })
    }

    /// Atomically replaces the stored file. Returns `Ok(false)` without
    /// writing when the store is read-only.
    ///
    /// On `Err` the outcome depends on where it failed, and the error message
    /// says which: a failure before the rename leaves the previous file
    /// exactly as it was; a failure syncing the directory after the rename
    /// means the new state is in place but may not survive a power loss.
    pub fn save(&self, state: &impl Serialize) -> io::Result<bool> {
        self.save_observed(state, || {})
    }

    /// Calls `published` after replacement and before syncing the directory.
    pub(crate) fn save_observed(
        &self,
        state: &impl Serialize,
        published: impl FnOnce(),
    ) -> io::Result<bool> {
        if self.read_only {
            return Ok(false);
        }
        if let Some(hook) = &self.before_save {
            hook();
        }
        let directory = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(directory)?;
        let mut bytes = serde_json::to_vec_pretty(state).map_err(io::Error::other)?;
        bytes.push(b'\n');

        // Unique per save, so two stores or threads writing the same path
        // never share a temporary file; `create_new` turns any remaining
        // collision into an error instead of an overwrite.
        static SAVE_COUNTER: AtomicU64 = AtomicU64::new(0);
        let mut temporary = self.path.as_os_str().to_owned();
        temporary.push(format!(
            ".tmp-{}-{}",
            std::process::id(),
            SAVE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let temporary = PathBuf::from(temporary);

        let replaced = (|| {
            let mut file = owner_only().write(true).create_new(true).open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, &self.path)
        })();
        if let Err(error) = replaced {
            // The previous state file was not touched.
            let _ = fs::remove_file(&temporary);
            return Err(io::Error::new(
                error.kind(),
                format!("state was not saved, the previous file is unchanged: {error}"),
            ));
        }
        published();
        sync_directory(directory).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("state was saved but the directory could not be synced: {error}"),
            )
        })?;
        Ok(true)
    }
}

/// Options that create files readable and writable only by their owner on
/// Unix, whatever the process's umask, because files may hold unsaved text.
pub(crate) fn owner_only() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

/// Makes the rename durable. Directories cannot be opened for syncing on
/// Windows, where the rename is journalled by the file system instead.
pub(crate) fn sync_directory(directory: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(directory)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_save_hook_runs_before_each_save() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.json");
        let (seen, saves) = std::sync::mpsc::channel();
        let watched = path.clone();
        let store =
            StateStore::new(&path).before_save(move || seen.send(watched.exists()).unwrap());
        store.save(&sample()).unwrap();
        store.save(&sample()).unwrap();
        // Before the first save there is no file yet, before the second there is.
        assert_eq!(saves.try_iter().collect::<Vec<_>>(), [false, true]);
    }

    fn sample() -> PersistedState {
        PersistedState {
            schema: STATE_SCHEMA_VERSION,
            documents: vec![PersistedDocument {
                kind: "logs.source".into(),
                resource: "sample.auth".into(),
                opened_paths: vec![],
                state: Some(serde_json::json!({ "filter": "level:error" })),
            }],
            active_document: Some(0),
            split: Some(PersistedSplit {
                axis: crate::SplitAxis::Down,
                share: 0.4,
                tabs: [vec![0], vec![0]],
                active: [Some(0), Some(0)],
                second_focused: true,
            }),
            pinned: vec![vec![0]],
            active_views: BTreeMap::from([("bottom".into(), "output".into())]),
            layout: Some(serde_json::json!({ "version": 1 })),
            profiles: Some(crate::profiles::SavedProfiles {
                current: "debug".into(),
                toolbar: BTreeMap::from([("git".into(), true)]),
                left: BTreeMap::from([("editing".into(), serde_json::json!({ "layout": {} }))]),
            }),
            window: Some(WindowSize {
                width: 1400.,
                height: 900.,
                maximized: true,
            }),
            modules: BTreeMap::from([(
                "sample.projects".into(),
                serde_json::json!({ "open": ["/work/app"] }),
            )]),
        }
    }

    fn entries(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_null_layout_is_present_and_a_missing_one_is_not() {
        let read = |text: &str| serde_json::from_str::<PersistedState>(text).unwrap();
        assert_eq!(
            read(r#"{"schema":1,"layout":null}"#).layout,
            Some(Value::Null)
        );
        assert_eq!(read(r#"{"schema":1}"#).layout, None);
        let none = PersistedState {
            schema: 1,
            ..PersistedState::default()
        };
        assert!(!serde_json::to_string(&none).unwrap().contains("layout"));
    }

    #[test]
    fn a_window_size_that_cannot_be_read_costs_nothing_else() {
        let saved = r#"{"schema":1,"window":{"width":"wide"},"active_document":3}"#;
        let state: PersistedState = serde_json::from_str(saved).unwrap();
        assert_eq!((state.window, state.active_document), (None, Some(3)));
    }

    #[test]
    fn missing_file_is_a_fresh_start() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = StateStore::new(directory.path().join("state.json"));
        assert_eq!(store.load().unwrap(), LoadOutcome::Fresh);
    }

    #[test]
    fn save_then_load_round_trips_and_leaves_no_temporary_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested/dir/state.json");
        let mut store = StateStore::new(&path);
        assert!(store.save(&sample()).unwrap());
        assert_eq!(store.load().unwrap(), LoadOutcome::Loaded(sample()));
        assert_eq!(entries(path.parent().unwrap()), ["state.json"]);

        let mut changed = sample();
        changed.active_document = None;
        assert!(store.save(&changed).unwrap());
        assert_eq!(store.load().unwrap(), LoadOutcome::Loaded(changed));
    }

    #[test]
    fn corrupt_file_is_moved_aside_with_its_bytes_intact() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.json");
        for (n, garbage) in [
            &b"{ truncated"[..],
            b"[]",
            b"{\"schema\": 1, \"documents\": 7}",
        ]
        .into_iter()
        .enumerate()
        {
            fs::write(&path, garbage).unwrap();
            let mut store = StateStore::new(&path);
            let LoadOutcome::Quarantined { moved_to, reason } = store.load().unwrap() else {
                panic!("expected quarantine for {garbage:?}");
            };
            assert_eq!(
                moved_to,
                directory
                    .path()
                    .join(format!("state.json.corrupt-{}", n + 1))
            );
            assert!(!reason.is_empty());
            assert_eq!(fs::read(&moved_to).unwrap(), garbage);
            assert!(!path.exists());
            // The session can save normally afterwards.
            assert!(store.save(&sample()).unwrap());
            assert_eq!(store.load().unwrap(), LoadOutcome::Loaded(sample()));
        }
    }

    #[test]
    fn state_larger_than_sixteen_mebibytes_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.json");
        let mut large = sample();
        large.documents[0].state = Some(serde_json::json!({ "filter": "f".repeat(17 << 20) }));
        let mut store = StateStore::new(&path);
        assert!(store.save(&large).unwrap());
        assert!(fs::metadata(&path).unwrap().len() > 17 << 20);
        assert!(store.load().unwrap() == LoadOutcome::Loaded(large.clone()));
        large.active_document = None;
        assert!(store.save(&large).unwrap());
        assert!(StateStore::new(&path).load().unwrap() == LoadOutcome::Loaded(large));
        assert_eq!(entries(directory.path()), ["state.json"]);
    }

    #[test]
    fn a_file_over_the_read_limit_is_quarantined_whole() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.json");
        let large = format!("{{\"schema\": 1, \"pad\": \"{}\"}}", "x".repeat(64));
        fs::write(&path, &large).unwrap();
        let mut store = StateStore::new(&path);
        let LoadOutcome::Quarantined { moved_to, reason } = store
            .load_versioned::<PersistedState>(STATE_SCHEMA_VERSION, 32)
            .unwrap()
        else {
            panic!("expected quarantine");
        };
        assert!(reason.contains("32 byte limit"), "{reason}");
        assert_eq!(fs::read_to_string(moved_to).unwrap(), large);
    }

    #[test]
    fn older_unknown_schema_is_quarantined_not_guessed_at() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.json");
        fs::write(&path, b"{\"schema\": 0}").unwrap();
        let mut store = StateStore::new(&path);
        assert!(matches!(
            store.load().unwrap(),
            LoadOutcome::Quarantined { reason, .. } if reason.contains("version 0")
        ));
    }

    #[test]
    fn newer_schema_is_left_untouched_and_never_overwritten() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.json");
        let newer = br#"{"schema": 2, "documents": "a layout this version cannot read"}"#;
        fs::write(&path, newer).unwrap();

        let mut store = StateStore::new(&path);
        assert_eq!(store.load().unwrap(), LoadOutcome::NewerSchema { found: 2 });
        assert!(store.is_read_only());
        assert!(!store.save(&sample()).unwrap(), "save must be skipped");
        assert_eq!(fs::read(&path).unwrap(), newer);
        assert_eq!(entries(directory.path()), ["state.json"]);
    }

    #[cfg(unix)]
    #[test]
    fn failed_save_keeps_the_previous_state() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.json");
        let mut store = StateStore::new(&path);
        store.save(&sample()).unwrap();

        // A directory that cannot be written to: the temporary file cannot be
        // created, so the save fails before the rename.
        use std::os::unix::fs::PermissionsExt as _;
        let writable = fs::metadata(directory.path()).unwrap().permissions();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o555)).unwrap();
        let mut changed = sample();
        changed.documents.clear();
        let error = store.save(&changed).unwrap_err();
        fs::set_permissions(directory.path(), writable).unwrap();

        assert!(
            error.to_string().contains("previous file is unchanged"),
            "{error}"
        );
        assert_eq!(store.load().unwrap(), LoadOutcome::Loaded(sample()));
        assert_eq!(entries(directory.path()), ["state.json"]);
    }

    #[test]
    fn concurrent_saves_never_leave_a_torn_or_temporary_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.json");
        let variants: Vec<PersistedState> = (0..8)
            .map(|n| {
                let mut state = sample();
                state.documents[0].resource = format!("resource-{n}");
                state
            })
            .collect();
        std::thread::scope(|scope| {
            for state in &variants {
                let path = path.clone();
                scope.spawn(move || {
                    let store = StateStore::new(path);
                    for _ in 0..25 {
                        store.save(state).unwrap();
                    }
                });
            }
        });
        let LoadOutcome::Loaded(loaded) = StateStore::new(&path).load().unwrap() else {
            panic!("state file is not readable after concurrent saves");
        };
        assert!(variants.contains(&loaded), "file holds one complete save");
        assert_eq!(entries(directory.path()), ["state.json"]);
    }
}
