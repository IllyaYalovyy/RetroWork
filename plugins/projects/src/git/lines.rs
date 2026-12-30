//! Finds the lines of a text in an editor that Git does not have as they are.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_host::{
    place::Place,
    work::{Link, Lost, Work},
};
use retrowork_platform::{EditorText, MAX_GUTTER_MARKS};
use serde::{Deserialize, Serialize};

use super::repository::{Baseline, Kind};

/// How long texts are collected. A user who types makes many.
const DEBOUNCE: Duration = Duration::from_millis(120);

/// Compares the texts that it is sent with what Git has of them, on the computer of the
/// user. Only the newest one counts.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct CompareLines;

/// A text to compare.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Edited {
    /// Tells it from the texts before it.
    pub(crate) number: u64,
    pub(crate) text: EditorText,
    pub(crate) baseline: Arc<Baseline>,
}

/// The lines of a text that differ.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ChangedLines {
    /// The number of the text.
    pub(crate) number: u64,
    pub(crate) lines: Vec<(usize, Kind)>,
}

impl Work for CompareLines {
    const NAME: &'static str = "compare lines with Git";
    type Request = Edited;
    type Event = ChangedLines;
    /// Why no text is compared any more.
    type Answer = Result<(), String>;

    fn run(self, _: &Place, link: &Link<Edited, ChangedLines>) -> Self::Answer {
        while let Ok(mut newest) = link.requests().recv() {
            let end = Instant::now() + DEBOUNCE;
            while let Ok(next) = link.requests().recv_deadline(end) {
                newest = next;
            }
            let Edited {
                number,
                text,
                baseline,
            } = newest;
            let lines = baseline.marks(&text.to_string(), MAX_GUTTER_MARKS);
            link.tell(ChangedLines { number, lines });
        }
        Ok(())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}
