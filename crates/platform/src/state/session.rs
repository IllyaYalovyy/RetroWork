//! What a window looks like and has open, for the next start.

use std::{collections::BTreeMap, io};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use super::{LoadOutcome, StateStore};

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
/// [`SavedTabs::documents`].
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

/// Tabs as saved: those of the whole window, or those that were closed together.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedTabs {
    #[serde(default)]
    /// The documents, in tab order.
    pub documents: Vec<PersistedDocument>,
    /// The front tab of the focused editor group.
    #[serde(default)]
    pub active_document: Option<usize>,
    /// The pinned tabs of each editor group, by position in `documents`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned: Vec<Vec<usize>>,
    /// The editor groups, when the window had two.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<PersistedSplit>,
    /// The groups of a split whose tabs all closed, also those that cannot be opened
    /// again, 0 for the first one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closed_groups: Vec<usize>,
}

/// Everything restored at the next start.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistedState {
    /// The schema version the file was written with.
    pub schema: u32,
    /// All tabs of the window.
    #[serde(flatten)]
    pub tabs: SavedTabs,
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
    /// The program begins again, so the next window restores unsaved texts without a
    /// question.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub begins_again: bool,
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

impl StateStore {
    /// Reads the state file. A file that cannot be understood is moved aside
    /// and reported; a file from a newer schema makes this store read-only.
    /// Errors are I/O failures other than a missing file.
    pub fn load(&mut self) -> io::Result<LoadOutcome<PersistedState>> {
        self.load_versioned(STATE_SCHEMA_VERSION, u64::MAX)
    }
}
