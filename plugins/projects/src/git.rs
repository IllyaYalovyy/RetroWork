//! Git state and actions for project worktrees and source files.

pub(crate) mod blame;
pub(crate) mod commit;
pub(crate) mod comparison;
pub(crate) mod fresh;
pub(crate) mod history;
pub(crate) mod index;
pub(crate) mod lines;
pub(crate) mod marks;
pub(crate) mod merge;
pub(crate) mod mutation;
pub(crate) mod refs;
pub(crate) mod repository;
pub(crate) mod review;
pub(crate) mod reviewed;
pub(crate) mod rule;
pub(crate) mod sync;
pub(crate) mod upstream;
pub(crate) mod watch;
pub(crate) mod without;

use retrowork_host::work::Works;

/// Adds all that a place has to know for Git.
pub(crate) fn add_to(works: &mut Works) {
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
