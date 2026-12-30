//! Reads projects, and tells when their files change.

pub(crate) mod boundaries;
pub(crate) mod read;
pub(crate) mod watch;

/// What has to be read again, as flags.
pub(crate) type Changes = u16;

/// The files and folders.
pub(crate) const TREE: Changes = 1;

/// What the build tool tells.
pub(crate) const DISCOVER: Changes = 2;

/// What others make of that, such as a language server.
pub(crate) const ANALYSIS: Changes = 4;

pub(crate) const FULL: Changes = TREE | DISCOVER | ANALYSIS;
