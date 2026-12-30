//! File Finder: a bundled module that finds files by fuzzy name or path
//! across every open project.
//!
//! **Find File** (Ctrl+P) opens a list over the window. Typing narrows it, and
//! Enter or a click opens a file in the Editor. Text such as `main.rs:12` also
//! names the line to go to. While nothing is typed, the list holds the files
//! that were used last, so that Ctrl+P and Enter lead back to the previous one.
//! If there is more than one project, each file is shown with its own.
//!
//! Which files are listed:
//!
//! - Ignore files (`.gitignore`, `.ignore`) are honoured. `.git`,
//!   `.retrowork` and `target` directories are never listed.
//! - Files a project declares as generated are hidden until **Include
//!   Generated Sources** is on. They are marked and dimmed.
//! - File contents are never read.
//!
//! The list follows the Projects module: it covers the projects that are open
//! now, and a file of a project that was closed cannot be opened. The folders are
//! read and the names are matched beside the files; a project is read once, and
//! later file changes update only the paths that changed. Where changes are not
//! noticed, the projects are read again with each new search. All of it is
//! bounded: a walk visits at most 100,000 entries, the index holds at most that
//! many files and 32 MiB of relative paths, and at most 200 matches are shown. When
//! a bound is reached or changes may have been missed, the line below the list says
//! so, and Refresh reads everything again.
//!
//! **Find in Projects** (Ctrl+Shift+F) and **Replace in Projects** (Ctrl+Shift+H)
//! look for a text in the files; see [`project_search`].

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod catalog;
mod finder;
mod scan;
#[cfg(feature = "window")]
mod window;

use retrowork_host::work::Works;

#[cfg(feature = "window")]
pub use window::*;

/// Adds what this module does beside the files.
pub fn works(works: &mut Works) {
    (works.add::<finder::FindFiles>())
        .add::<catalog::FindListed>()
        .add::<scan::SearchTexts>();
}
