//! Editor: a bundled module that opens files as editable source documents.
//!
//! It contributes
//!
//! - the [`DOCUMENT_SOURCE`] document kind, whose resource is a file path.
//!   Writable files open with an editing session; read-only files are shown
//!   without one. Every alias of a file opens the same document;
//! - **Save**, **Save As…**, **Save All** and **Reload from Disk** in the File
//!   menu, bound to Ctrl+S, Ctrl+Shift+S and Ctrl+Alt+S for the first three.
//!   Save As asks before it replaces an existing file, writes nothing if that
//!   file changes while asking, and refuses symlinks, directories, read-only
//!   files and files open in another document. Save As replaces only the
//!   selected hard-link entry. Ordinary Save refuses to break hard links;
//! - **Find**, **Replace** and **Go to Line** in an Edit menu, bound to Ctrl+F,
//!   Ctrl+H and Ctrl+G. They ask the front end for the bar above the editor,
//!   which searches the text and changes it as the user's own edits. Find and
//!   Go to Line also serve read-only sources; Replace does not;
//! - **Back** and **Forward** in the Go menu, bound to Alt+Left and Alt+Right.
//!   Opening a file or jumping more than ten lines within one, through
//!   [`open_source`], [`open_source_file`] or Go to Line, remembers the cursor
//!   left behind. Each direction keeps the latest 50 places, for the session
//!   only. A closed file is opened again; a place whose file is gone is
//!   skipped with a message; a place past the end of the text or of a line
//!   moves the cursor to that end. Places are kept as line and column, so
//!   they do not follow later edits;
//! - the line commands of the Edit menu: **Toggle Comment**, **Indent**,
//!   **Outdent**, **Duplicate Line**, **Move Line Up**, **Move Line Down** and
//!   **Delete Line**, with the shortcuts of NetBeans. Each acts on the cursor
//!   line or on every selected line, as one edit that one undo reverts, and
//!   only on a source that accepts edits. Toggle Comment also needs a
//!   language that contributes a line-comment token;
//! - **Cut**, **Copy** and **Paste** in the editor's context menu. They ask
//!   the front end to do what Ctrl+X, Ctrl+C and Ctrl+V do. Copy also serves
//!   read-only sources, Cut and Paste do not;
//! - detection of changes made to open files by other programs: clean documents
//!   follow the file, and edited ones keep their text and show the conflict;
//! - restoration of unsaved text that the platform recovered after an
//!   interrupted session;
//! - **Source Text** and **Code Folds** in the View menu and **Add Caret** in the
//!   Edit menu: the size of the letters, soft wrapping, marks for spaces and
//!   indentation, folding, and several carets. **Scroll Line Up** and **Scroll
//!   Line Down** have only shortcuts;
//! - the settings `editor.font-family`, `editor.font-size`,
//!   `editor.tab-width`, `editor.insert-spaces`, `editor.soft-wrap`,
//!   `editor.show-whitespace`, `editor.indent-guides`, `editor.breadcrumbs`
//!   and `editor.continue-comments`. What they say about a source reaches the front
//!   end in its [`SourceStyle`](retrowork_platform::SourceStyle);
//! - clean ends of lines in a file that is saved, with `editor.trim-line-ends` and
//!   `editor.final-line-break`. An `.editorconfig` value for the file takes precedence
//!   over these settings and those for the indentation, and what the formatter of its
//!   language does with the indentation comes before both. The files with that are read
//!   when a document loads and when one of them is saved in the editor, not when
//!   another program changes them.
//!
//! Files are read, watched and written beside them, by works that the documents ask
//! for. The window never waits for one, so a document appears before its text does.
//!
//! Other modules need only [`open_source`] and a dependency on [`MODULE_ID`].
//! One that must load a file before it knows the place calls
//! [`open_source_file`] and then [`reveal_source`].
//! Language adapters describe their language once with [`SourceLanguages`], for the
//! editor, the language servers and the brackets, and share how to read the settings of
//! its formatter with [`share_formatter_settings`].

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod file_config;
mod found_line;
#[cfg(feature = "window")]
mod window;
mod works;

#[cfg(feature = "window")]
pub use window::*;

pub use file_config::{FormatterIndentation, FormatterSettings, share_formatter_settings};
pub use found_line::FoundLine;
use retrowork_host::work::Works;

/// Largest file opened or saved, in bytes.
pub const MAX_SOURCE_BYTES: u64 = 4 * 1024 * 1024;

/// The largest file that is shown at all. One over [`MAX_SOURCE_BYTES`] can only be
/// read, and is plain text.
pub const MAX_VIEW_BYTES: u64 = 64 * 1024 * 1024;

/// Adds what this module does beside the files.
pub fn works(works: &mut Works) {
    works::add_to(works);
}
