//! Git state and actions for project worktrees and source files.

mod blame;
mod comparison;
mod history;
mod index;
mod marks;
mod merge;
mod mutation;
mod repository;
mod review;
mod upstream;
mod without;
mod workbench;

pub(super) use without::TryChanges;
pub(super) use workbench::{DELETED, Git, deleted_file, deleted_project};
