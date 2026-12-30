//! Write Tests: a bundled module that has a language model write tests for the
//! function at the caret.
//!
//! The user sees a test only after it ran. It runs in a trial of the project,
//! with the texts that the editors have: nothing of the project changes, the
//! rest of the disk is read-only, and there is no network. So the list tells
//! which tests pass, which fail, and which are no use because they do not
//! compile. The user reads them and puts those that are good into the file.
//!
//! A test that fails can be right, because the function has a mistake.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]
// The window uses more of what it shares with the works.
#![cfg_attr(not(feature = "window"), allow(dead_code))]

mod home;
mod test_code;
mod trying;
#[cfg(feature = "window")]
mod window;

use retrowork_host::work::Works;

#[cfg(feature = "window")]
pub use window::*;

/// Adds what this module does beside the files.
pub fn works(works: &mut Works) {
    works.add::<home::FindHome>().add::<trying::TryTests>();
}
