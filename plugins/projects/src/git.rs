//! Read-only Git state for project roots and source files.

mod index;
mod repository;
mod review;
mod workbench;

pub(super) use workbench::{Git, deleted_project};
