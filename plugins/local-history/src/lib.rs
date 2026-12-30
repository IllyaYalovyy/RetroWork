//! Bundled RetroWork module that keeps the texts that files had.
//!
//! Each time a file that is open is saved, or another program changes it, the text it
//! had and the one it has now are kept in a folder of the application's own, outside of
//! the project. `local-history.days` says for how long.
//!
//! The texts of files are kept too that the application changes without opening them.
//!
//! **Local History** shows a file beside one of these texts, as a review of one file:
//! it can be edited there, and single changes can be undone. **Older Version** and
//! **Newer Version** go from one text to the next, and **Restore This Version** gives
//! the file all of the text again.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]
// The window uses more of what it shares with the works.
#![cfg_attr(not(feature = "window"), allow(dead_code))]

mod keep;
mod store;
#[cfg(feature = "window")]
mod window;

use retrowork_host::work::Works;

#[cfg(feature = "window")]
pub use window::*;

/// Adds what this module does beside the files.
pub fn works(works: &mut Works) {
    works.add::<keep::KeepVersions>().add::<keep::ReadPresent>();
}
