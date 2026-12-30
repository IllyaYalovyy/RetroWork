//! A line of a file in which something was found.

use retrowork_platform::CodeMark;
use serde::{Deserialize, Serialize};

/// How many characters of a line are listed.
pub(crate) const LINE_CHARACTERS: usize = 240;

/// How many of them are before the first thing found in a longer line.
const CHARACTERS_BEFORE: usize = 40;

/// A line of a file in which something was found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundLine {
    /// The number of the line, counted from 0.
    pub(crate) row: usize,
    /// The line without the blank around it, and of a long one only the part
    /// around the first mark.
    pub(crate) text: String,
    /// What was found, as parts of `text`.
    pub(crate) marks: Vec<CodeMark>,
    /// Where the first mark starts in the line, in characters from 1.
    pub(crate) column: usize,
    /// Whether the line has more before `text` and behind it.
    pub(crate) cut: (bool, bool),
    pub(crate) detail: Option<String>,
}

impl FoundLine {
    /// The `line` with the number `row`, counted from 0, in which something was
    /// found at the bytes of `marks`. These are in order and do not overlap.
    pub fn new(row: usize, line: &str, marks: Vec<CodeMark>) -> Self {
        let line = line.trim_end();
        let first = marks.first().map_or(0, |mark| mark.range.start);
        let first = line.floor_char_boundary(first);
        let indentation = line.len() - line.trim_start().len();
        let is_long = line[indentation..].chars().nth(LINE_CHARACTERS).is_some();
        let start = if is_long {
            let mut before = line[..first].char_indices().rev();
            before.nth(CHARACTERS_BEFORE).map_or(0, |(start, _)| start)
        } else {
            0
        };
        let start = start.max(indentation);
        let rest = &line[start..];
        let text = match rest.char_indices().nth(LINE_CHARACTERS) {
            Some((end, _)) => &rest[..end],
            None => rest,
        };
        let marks = (marks.into_iter())
            .map(|mark| CodeMark {
                range: text.floor_char_boundary(mark.range.start.saturating_sub(start))
                    ..text.floor_char_boundary(mark.range.end.saturating_sub(start)),
                ..mark
            })
            .take_while(|mark| mark.range.start < text.len() || text.is_empty())
            .collect();
        Self {
            row,
            marks,
            column: line[..first].chars().count() + 1,
            cut: (start > indentation, text.len() < rest.len()),
            text: text.to_owned(),
            detail: None,
        }
    }

    /// Says more about the line, such as the function that it is in.
    #[must_use]
    pub fn with_detail(self, detail: impl Into<String>) -> Self {
        Self {
            detail: Some(detail.into()),
            ..self
        }
    }

    /// The number of the line, counted from 0.
    pub fn row(&self) -> usize {
        self.row
    }

    /// The line as far as it is listed.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// What was found in [`Self::text`].
    pub fn marks(&self) -> &[CodeMark] {
        &self.marks
    }
}
