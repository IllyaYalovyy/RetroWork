//! Rust: a bundled module that runs rust-analyzer for the Rust sources of
//! Cargo projects, through the Language Servers module.
//!
//! Cargo resolves the nearest manifest to its workspace on a worker.
//! One rust-analyzer process serves all open Rust files in that workspace.
//!
//! Analysis follows the active build configuration at the workspace root:
//! its features, target triple and environment become
//! rust-analyzer's Cargo settings. Switching or editing that configuration
//! restarts the affected servers, which get the open documents again with
//! their unsaved text.
//!
//! Cargo build scripts, procedural macros and checks run code from the project.
//! They stay off until the user allows that in Projects or enables them for an
//! open Cargo project. Checks run when a project opens and after a save, and use
//! the Cargo module's compiler diagnostics.
//!
//! **Go to Test or Tested Code** (Ctrl+Shift+T) switches between the code at the
//! caret and a test in the same source that mentions it.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]
// The window uses more of what it shares with the works.
#![cfg_attr(not(feature = "window"), allow(dead_code))]

mod ask;
mod check;
mod formatter;
mod module_files;
mod processes;
mod reader;
mod rule;
mod test_code;
mod tested_code;
#[cfg(feature = "window")]
mod window;

use std::path::{Path, PathBuf};

use retrowork_cargo::{Toolchain, locate_workspace, workspace_root};
use retrowork_editor::share_formatter_settings;
use retrowork_host::{
    files::Files,
    place::Place,
    task::ProcessSpec,
    work::{Cancellation, Works},
};
use retrowork_language_server::{ResolvedWorkspace, ServerRoots, share_roots};
use retrowork_projects::{Language, share_language};

pub use reader::{is_test_code, module_file};
pub use test_code::is_test;
#[cfg(feature = "window")]
pub use window::*;

const ANALYZER: &str = "rust-analyzer";

const ANALYZER_ROOTS: ServerRoots = ServerRoots {
    folder: cargo_root,
    workspace: Some(resolve_analyzer),
};

const KNOWN: Language = Language {
    tested_code: tested_code::tested_code,
    test_files: reader::test_files,
    rule: rule::from_example,
    test_place: test_code::test_place,
    module_parts: module_files::parts,
};

/// The name that the language is registered with.
const LANGUAGE: &str = "rust";
const EXTENSIONS: &[&str] = &["rs"];

fn resolve_analyzer(
    place: &Place,
    folder: &Path,
    command: Option<ProcessSpec>,
    cancellation: &Cancellation,
) -> Result<ResolvedWorkspace, String> {
    let root = match command {
        Some(command) => locate_workspace(place, command, cancellation)?,
        None => workspace_root(place, folder, cancellation)?,
    };
    let process = Toolchain::probe(place, &root, cancellation).analyzer(&root);
    Ok(ResolvedWorkspace {
        root,
        process: Some(process),
    })
}

/// The nearest folder above `file` that has a `Cargo.toml`. Looks at file
/// metadata only.
pub fn cargo_root(files: &Files, file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .find(|folder| files.is_file(&folder.join("Cargo.toml")))
        .map(Path::to_path_buf)
}

/// Adds what this module does beside the files.
pub fn works(works: &mut Works) {
    for extension in EXTENSIONS {
        share_language(works, extension, KNOWN);
    }
    share_formatter_settings(works, formatter::RUSTFMT);
    share_roots(works, ANALYZER, ANALYZER_ROOTS);
    works
        .add::<ask::ReadModules>()
        .add::<check::CheckProject>()
        .add::<check::LintPackage>()
        .add::<processes::ListProcesses>()
        .add::<processes::FindProcess>();
}
