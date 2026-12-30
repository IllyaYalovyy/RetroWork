//! The small text files that people configure RetroWork with.
//!
//! A work beside the files tells their texts, now and after each change, and writes
//! them. So the window has them at hand at any time. What it changes counts at once,
//! and is on the disk soon after.

#[cfg(feature = "window")]
mod files;
mod keep;

#[cfg(feature = "window")]
pub use files::ConfigFiles;
pub(crate) use keep::KeepTexts;
pub use keep::{MAX_CONFIG_BYTES, TextsAt};

/// The text of a file, or why it cannot be read.
pub type Text = Result<String, String>;
