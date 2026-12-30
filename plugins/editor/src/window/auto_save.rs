//! Saves files on their own when the user leaves them.

use std::cell::Cell;

use retrowork_platform::{CommandContext, DocumentId, DocumentObserver, Setting, Tone};
use serde::{Deserialize, Serialize};

use crate::window::commands::save_sources;

/// When a changed file is saved although nobody asked for it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AutoSave {
    /// Never.
    #[default]
    Never,
    /// Once the user goes to another file or to another window.
    Leaving,
}

/// Saves the files that the user leaves, if the setting says so.
pub(crate) struct Saver {
    when: Setting<AutoSave>,
    /// The file where the user was at the last turn, unless they were in another
    /// window.
    was_at: Cell<Option<DocumentId>>,
}

impl Saver {
    pub(crate) fn new(when: Setting<AutoSave>) -> Self {
        let was_at = Cell::new(None);
        Self { when, was_at }
    }
}

impl DocumentObserver for Saver {
    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        let is_here = cx.shell.is_window_active();
        let active = cx.shell.active_document().filter(|_| is_here);
        let active = active.map(|document| document.id);
        if self.was_at.replace(active) == active || self.when.get() == AutoSave::Never {
            return;
        }
        // A conflict or a failure needs the user first.
        let problems = save_sources(cx, |document, status| {
            Some(document) != active && status.external.is_none() && status.error.is_none()
        });
        for problem in problems {
            cx.shell.output().append(problem, Tone::Error);
        }
    }
}
