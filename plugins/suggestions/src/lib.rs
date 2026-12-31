//! Suggestions: a bundled module with a pane that helps with code that the user
//! writes by hand.
//!
//! Nothing appears in the text by itself. The pane never opens on its own and
//! never takes the keyboard. It follows the caret while it is on screen.
//!
//! # What is missing
//!
//! The pane lists what the code at the caret still lacks, as the language server
//! knows it: the fields of a value, the arms of a `match`, or the items of an
//! `impl`. Where a struct is defined, it lists the fields that other code uses
//! already although the struct has none of the name. A key puts the selected one
//! into the text.
//!
//! If the user chose a language model, it proposes fields for a definition, and
//! values that fit the code for the fields of a value. It is asked once for
//! each struct, when the user pauses.
//!
//! # What is there already
//!
//! While the user begins a function, the pane lists those of the project that
//! are most like it. A model tells whether one of them does the same, or one of
//! the standard library.
//!
//! # Comments that come by themselves
//!
//! If the user wants that, a model reads each function that they changed, once it is
//! saved and they have left it. What it notices goes to a second model, together with
//! what the compiler and the linter found. What that one confirms becomes a comment,
//! one for a function at a time. The pane has no part in this.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]
// The window uses more of what it shares with the works.
#![cfg_attr(not(feature = "window"), allow(dead_code))]

mod functions;
mod known;
#[cfg(feature = "window")]
mod window;

use retrowork_host::work::Works;

#[cfg(feature = "window")]
pub use window::*;

/// Adds what this module does beside the files.
pub fn works(works: &mut Works) {
    works.add::<known::FindAlike>();
}
