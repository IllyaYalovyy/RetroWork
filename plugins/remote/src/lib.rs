//! Projects on other computers and in containers.
//!
//! The window stays on the user's computer. A small helper runs where the project is and
//! does all that has to be done beside its files. This plugin brings the helper there,
//! connects with it again when the network was gone, and tells the user how that goes.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]
// The window uses more of what it shares with the works.
#![cfg_attr(not(feature = "window"), allow(dead_code))]

mod agent;
mod carry;
#[cfg(feature = "window")]
mod window;

use retrowork_host::work::Works;

#[cfg(feature = "window")]
pub use window::*;

/// Adds what a helper does for this plugin where the projects are.
pub fn works_there(works: &mut Works) {
    agent::works_there(works);
}
