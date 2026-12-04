//! Git state and actions for project worktrees and source files.

mod index;
mod mutation;
mod repository;
mod review;
mod workbench;

pub(super) use workbench::{Git, deleted_project};
