//! Language servers: a bundled module that runs language servers for open
//! source files and keeps them in sync with the text being edited.
//!
//! The module is independent of any language. An adapter module depends on
//! [`MODULE_ID`] and registers a [`ServerSpec`] with the [`LanguageServers`]
//! service; the spec says which files the server handles, how to start it,
//! which folder it analyses and what it is configured with.
//!
//! For each root folder one server process runs. It is started when the first
//! document it handles is open, receives the full text of each open document
//! with a growing version after every change, and is told when documents
//! close. Its messages travel through bounded queues on background threads,
//! so a slow or stuck server never blocks the user interface. A server that
//! crashes or fails to initialize stays stopped until the user restarts it.
//! An interactive timeout cancels the request and reports the reason. The
//! user can retry on the same connection or use **Tools > Restart Language
//! Servers**. The **Language Servers** view lists
//! every server with its folder, state and number of documents; **Restart
//! Language Server** in the context menu of a row restarts only that server.
//!
//! Diagnostics that a server publishes for an open document are put on the
//! document's editing session, where the editor underlines them and the
//! Problems view lists them. Diagnostics older than the ones shown, of a
//! stopped process, or for a document that moved or closed are dropped.
//!
//! The Editor module's **Go** menu asks about the cursor's definition,
//! declaration, type, implementations, calls and references, and lists the
//! document's symbols in **Navigation**. **Go to Symbol** (Ctrl+T) opens a list
//! that finds the items of the workspace while a name is typed. Results open
//! through the Editor module. The server advertises which commands are
//! available.
//!
//! **Documentation**, a pane on the right, explains the code at the caret: what
//! it is, what its documentation says and which parameter a call expects next.
//! It opens on request, follows the caret, and can be pinned. **Types**, a pane
//! beside it, lists the lines of the function at the caret with the types and
//! lifetimes that its code leaves out.
//!
//! The editor's context menu offers Definition, References, Document Symbols
//! and the Code commands after clipboard commands. Right-clicking moves the
//! cursor to the clicked place first.
//!
//! Other modules send requests with [`LanguageServers::request`] and withdraw
//! them with [`LanguageServers::cancel`]. Answers that arrive for withdrawn
//! requests, for an earlier process of a restarted server, or after the
//! document changed are never applied to the current text.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]
// The window uses more of what it shares with the works.
#![cfg_attr(not(feature = "window"), allow(dead_code))]

mod baseline;
mod connection;
mod deep_symbols;
mod edit_error;
mod places;
mod roots;
mod text;
#[cfg(feature = "window")]
mod window;

use retrowork_host::work::Works;

pub use roots::{ResolvedWorkspace, ServerRoots, WorkspaceRoot, share_roots};
pub use text::Encoding;
#[cfg(feature = "window")]
pub use window::*;

/// Adds what this module does beside the files.
pub fn works(works: &mut Works) {
    works
        .add::<connection::RunServer>()
        .add::<roots::FindFolders>()
        .add::<roots::ResolveWorkspace>()
        .add::<baseline::KeepBaseline>()
        .add::<places::ReadPlaces>();
}
