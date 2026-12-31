//! Git: a bundled module for the worktrees of open projects and their source files.
//!
//! It contributes
//!
//! - **Git Changes** (left dock), where check boxes choose what the next commit
//!   contains, and the review of all changed files of a worktree, in which they
//!   are edited, staged, discarded and marked as reviewed;
//! - marks on the rows of the Files and Projects trees and in the gutter of the
//!   editor for what changed, and the branch in the status bar;
//! - commits, with amending and undoing the last one, and the resolution of
//!   conflicts;
//! - the history of a worktree, a file or lines, and the blame of a file;
//! - branches, and fetching, pulling and pushing with the remotes;
//! - commands that run the tests of the changed code, and that find the changes
//!   that no test notices.
//!
//! What Git says is read beside the files, and what the user asks for is done
//! there. This module depends on Projects, which says where the open projects
//! are and runs their tests.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]
// The window uses more of what it shares with the works.
#![cfg_attr(not(feature = "window"), allow(dead_code))]

mod blame;
mod commit;
mod comparison;
mod fresh;
mod history;
mod index;
mod lines;
mod marks;
mod merge;
mod mutation;
mod refs;
mod repository;
mod review;
mod reviewed;
mod rule;
mod sync;
mod upstream;
mod watch;
#[cfg(feature = "window")]
mod window;
mod without;

use retrowork_host::work::Works;

#[cfg(feature = "window")]
pub use window::*;

/// Adds what this module does beside the files.
pub fn works(works: &mut Works) {
    works
        .add::<watch::WatchGit>()
        .add::<lines::CompareLines>()
        .add::<marks::KeepMarks>()
        .add::<marks::FindBranches>()
        .add::<reviewed::FindLeft>()
        .add::<mutation::FindInGit>()
        .add::<mutation::WriteIndex>()
        .add::<mutation::WriteFile>()
        .add::<commit::MakeCommit>()
        .add::<commit::ReadLastCommit>()
        .add::<commit::UndoCommit>()
        .add::<sync::DoTask>()
        .add::<history::ListCommits>()
        .add::<history::ReadCommit>()
        .add::<blame::FindOrigin>()
        .share(blame::Turn::default())
        .add::<refs::ListBranches>()
        .add::<refs::FindBranch>()
        .add::<refs::ListRevisions>()
        .add::<refs::FindRevision>()
        .add::<rule::FindRule>()
        .add::<without::TryChanges>();
}
