//! Comments: a bundled module for remarks on lines of code that are kept
//! outside the code.
//!
//! A comment is about one or more lines of a file. The editor tints them, and
//! the **Comments** pane shows what was said: by the user, or by programs such
//! as an AI assistant. A comment can have replies and can be resolved.
//!
//! # Where comments are kept
//!
//! Comments are not part of the repository and are never committed. They are
//! in a folder of the application's own, with one folder for each repository
//! and one JSON file for each comment. All branches and worktrees of a
//! repository share them. Several windows and other programs can use the files
//! at the same time: changes show up at once, and a change made here is applied
//! to the file as it is then.
//!
//! # How comments find their lines
//!
//! While a file is open, its comments follow every edit, also undo and lines
//! that are cut and pasted. When it is saved, a comment remembers its lines, a
//! few lines around them and the blocks they are in. It is found again by
//! these after another program changed the file, for example with a pull or a
//! switch to another branch. A comment whose lines are not in the file stays
//! listed, with its code, and can be attached to other lines.
//!
//! # Questions
//!
//! If the user chose an assistant, it can be asked in a comment. Its answer
//! becomes a reply there. It reads the project and changes nothing.
//!
//! It can also review the changes in front, or code that the user chooses: a
//! file, a module, a folder or the whole project. The user chooses the topics
//! that it looks for, too. What it finds becomes comments. Those on critical
//! mistakes stand out.
//!
//! The user also chooses how far down the list of topics it comments by itself, on
//! functions that they changed. The module of a language finds these and has them read.
//! This one keeps what is remarked, and knows which remarks the user has not seen and
//! which ones they dismissed.
//!
//! The view model of the pane is native. The module of the comments view draws
//! it.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]
// The window uses more of what it shares with the works.
#![cfg_attr(not(feature = "window"), allow(dead_code))]

mod anchor;
mod code;
mod find;
mod follow;
mod keep;
mod store;
mod thread;
mod topic;
#[cfg(feature = "window")]
mod window;

use retrowork_host::work::Works;

pub use thread::{Remark, ThreadId};
pub use topic::{Level, Topic};

#[cfg(feature = "window")]
pub use window::*;

/// Adds what this module does beside the files.
pub fn works(works: &mut Works) {
    works
        .add::<keep::KeepThreads>()
        .add::<find::FindHome>()
        .add::<find::FindMoved>()
        .add::<find::FindLines>()
        .add::<find::FindInFiles>()
        .add::<code::ListCode>()
        .add::<code::ReadCode>();
}
