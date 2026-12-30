//! Where the user is in the text, and since when.

use std::time::{Duration, Instant};

use retrowork_platform::{DocumentId, document_session::DocumentSession};

/// Which text has the caret where.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) document: DocumentId,
    pub(crate) revision: u64,
    pub(crate) offset: usize,
}

/// Follows the caret.
#[derive(Default)]
pub(crate) struct Caret(Option<(Place, Instant)>);

impl Caret {
    /// The place of the caret and how long it has been there. `None` while the
    /// editor takes in a new text: it tells then where the caret is.
    pub(crate) fn follow(
        &mut self,
        document: DocumentId,
        session: &DocumentSession,
    ) -> Option<(Place, Duration)> {
        let place = session.selection().map(|selection| Place {
            document,
            revision: session.revision(),
            offset: selection.end,
        });
        let known = self.0.take().filter(|(known, _)| Some(*known) == place);
        let since = known.map_or_else(Instant::now, |(_, since)| since);
        self.0 = place.map(|place| (place, since));
        Some((place?, since.elapsed()))
    }
}
