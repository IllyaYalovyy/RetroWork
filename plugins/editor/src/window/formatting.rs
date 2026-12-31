//! Optional formatting before the editor writes a source snapshot.

use retrowork_platform::{
    CommandContext, DocumentId, Registry, TextPoint, document_session::DocumentSession,
};
use ropey::Rope;
use std::rc::Rc;

/// Replacement text and its cursor, no edits, or the reason formatting failed.
pub type FormatResult = Result<Option<(Rope, TextPoint)>, String>;

/// Completes formatting on the UI thread.
pub type FormatReply = Box<dyn FnOnce(FormatResult, &mut CommandContext<'_>)>;

/// Module-owned formatters registered with the editor.
pub type SaveFormatters = Registry<Rc<dyn SaveFormatter>>;

/// The editor's optional service for formatting an ordinary save.
pub trait SaveFormatter {
    /// Whether formatting on save is enabled for this document.
    fn enabled(&self, session: &DocumentSession) -> bool;

    /// Formats the current document. Calls `reply` once, including when the
    /// request fails to start, as long as the service remains loaded.
    fn format(&self, document: DocumentId, reply: FormatReply, cx: &mut CommandContext<'_>);
}
