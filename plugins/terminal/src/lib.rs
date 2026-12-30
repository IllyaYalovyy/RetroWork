//! Terminal: a bundled module that runs the user's shell in a view.
//!
//! The **Terminal** view has one or more terminals. A terminal starts in the
//! folder of the active project, or in one chosen in a tree, with the tools of
//! that project. A click on a file with a line, as compilers print it, opens
//! the file there.
//!
//! Programs in a terminal get nearly all keys. What the application keeps for
//! its shortcuts is told by [`KeyPress::meaning`].
//!
//! The view model of the view is native. The module of the terminal view draws
//! it.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod device;
#[cfg(feature = "window")]
mod window;

use retrowork_host::work::Works;

#[cfg(feature = "window")]
pub use window::*;

/// Adds what this module does beside the files.
pub fn works(works: &mut Works) {
    works.add::<device::RunInTerminal>();
}
