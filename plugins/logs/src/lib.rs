//! Log Explorer: a bundled module contributing
//!
//! - the **Sources** tree (left dock), filled through the `logs.sources`
//!   extension point,
//! - the **log document** (centre): a records table with a filter,
//! - the **Record** detail view (bottom dock),
//! - commands to focus, set and clear the filter and to reload a log,
//! - the [`LogWorkspace`] service other modules use to read the active log.
//!
//! Everything here is toolkit-independent; the workbench draws the models.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod log;
pub mod record;
#[cfg(feature = "window")]
mod window;

use retrowork_host::work::Works;

pub use log::MAX_LOG_BYTES;
#[cfg(feature = "window")]
pub use window::*;

/// Adds what this module does beside the files.
pub fn works(works: &mut Works) {
    works.add::<log::ReadLog>();
}
