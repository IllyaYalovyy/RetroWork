//! Git state and actions for project worktrees and source files.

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
mod without;
mod workbench;

use retrowork_host::work::Works;

pub(super) use workbench::{DELETED, Git, deleted_file, deleted_project};

/// Adds all that a place has to know for Git.
pub(super) fn add_to(works: &mut Works) {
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
