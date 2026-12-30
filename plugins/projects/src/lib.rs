//! Projects: a bundled module that opens build-tool projects and runs their
//! standard actions, independent of the build tool.
//!
//! It contributes
//!
//! - the **Files** tree (left dock), browsing each project's disk layout;
//! - the **Projects** tree (left dock), showing packages, targets and modules;
//! - commands that create, rename, delete and find files, with buttons, keys
//!   and context menu items in both trees;
//! - a question above both trees, asked once for each project, whether its code may run
//!   to analyse it, and a status bar item that names what is off;
//! - **Git Changes** (left dock), where check boxes choose what the next commit
//!   contains, and the review of all changed files of a worktree;
//! - **Build**, **Run**, **Test** and **Stop** (Run menu, toolbar, F11, F6,
//!   Alt+F6, Ctrl+F2) on the selected scope, or for Run and Test, on what
//!   their active configuration names;
//! - named build, run and test configurations: toolbar selectors and Run menu items
//!   choose the active ones, and **Edit Configurations…** (Run menu,
//!   Alt+Shift+F10) opens a dialog that creates, duplicates, renames, edits
//!   and deletes them. Every action takes its build settings and environment
//!   from the active build configuration;
//! - **Build Output** (bottom dock): the running task's output, bounded, with
//!   its state on top;
//! - **Problems** (bottom dock): diagnostics from the last task and those
//!   that tools such as language servers report for open documents, beside
//!   everything the tool printed about the chosen one; selecting one opens its
//!   file at the reported line and column in the editor. **Next Problem**,
//!   **Previous Problem** and **Show Problem at Caret** (Go menu, Ctrl+.,
//!   Ctrl+Shift+., Ctrl+F1) go through them from the editor;
//! - **Test Results** (bottom dock): each test of the last test run with its
//!   result, captured output and reported source location, and **Rerun
//!   Tests** and **Rerun Failed Tests** (Run menu), which repeat that run's
//!   project scope and options for the chosen tests. **Save as Configuration…** gives the
//!   run a name. **Rerun Last** (Run menu,
//!   toolbar) repeats the last build, run or test as it was;
//! - context menus: **Open** (the selected file or target source), **Build**,
//!   **Run**, **Test** and **Close Project** on nodes of the project trees, and
//!   **Rerun Tests** and **Rerun Failed Tests** on Test Results nodes. The
//!   workbench selects the node under the pointer first, so they act on it;
//! - the [`ProjectRegistry`] service that build-tool plugins register a
//!   [`ProjectProvider`] with.
//!
//! One task runs at a time. Discovery and tasks run off the UI thread; their
//! results arrive through the platform inbox. Files open through the Editor
//! module, which this module depends on.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]
// The window uses more of what it shares with the works.
#![cfg_attr(not(feature = "window"), allow(dead_code))]

pub mod config;
pub mod configurations;
mod coverage;
mod covering;
mod dep_info;
mod dependencies;
mod discovery;
mod files;
mod git;
mod languages;
mod links;
pub mod model;
mod module_tests;
mod navigation;
mod refresh;
mod run;
mod source_trees;
mod terminal;
pub mod trial;
mod verification;
#[cfg(feature = "window")]
mod window;
mod works;

use std::{path::Path, time::Duration};

use retrowork_host::work::Works;
use retrowork_platform::trial::TrialSpace;

pub use configurations::{RunConfiguration, TestConfiguration};
pub use coverage::{CoverageCounts, CoverageFile, CoverageRead, CoverageReport};
pub use covering::{CoveringNews, CoveringTest, FindCoveringTests, SourceLines};
pub use dep_info::{CompilerInputs, DependencyFiles};
pub use languages::{Language, ModuleParts, ReadSource, share_language};
pub use model::{
    ActionDefinition, ActionId, BuildConfiguration, Diagnostic, DiagnosticDetails, Fix, FixPart,
    Interpretation, Location, OpenProject, Project, ProjectProvider, RelatedInformation, Request,
    STANDARD_ACTIONS, Scope, SettingField, SettingKind, Severity, SourceRunnable, Target,
    TargetKind, TestCounts, TestEvent, TestOutcome, Tools, Unit,
};
pub use source_trees::SourceTreeTarget;
pub use terminal::{FindTerminalCommand, ShellPlace, TerminalCommand};
pub use verification::{CargoOutput, VerificationOutcome};
#[cfg(feature = "window")]
pub use window::*;
pub use works::share_provider;

/// Largest discovery output accepted, in bytes.
pub const MAX_DISCOVERY_BYTES: usize = 32 * 1024 * 1024;

/// Longest a discovery may take.
pub const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(60);

/// Adds what this module does beside the files. What only counts on that computer is kept
/// in the folder `local_state`.
pub fn works(local_state: Option<&Path>, works: &mut Works) {
    works::add_to(works);
    if let Some(folder) = local_state {
        works.share(TrialSpace(folder.join("trials")));
    }
}
