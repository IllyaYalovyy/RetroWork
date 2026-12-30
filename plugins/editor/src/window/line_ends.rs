//! The ends of the lines of a file that is saved: without blanks there, and with
//! a line break after the last one, if the file is to have them so. New lines end
//! like the others.

use retrowork_platform::{LineBreak, changes::line_changes};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// The lines that lose the blanks at their ends when a file is saved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Trimmed {
    #[default]
    None,
    /// Those that differ from the file on disk.
    Edited,
    All,
}

/// What a file is to look like at the ends of its lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LineEnds {
    pub(crate) trimmed: Trimmed,
    /// Whether the last line ends with a line break too.
    pub(crate) final_break: bool,
    /// The line break of all lines. Without one only the lines that differ from the
    /// file on disk end like the first line.
    pub(crate) line_break: Option<LineBreak>,
}

impl LineEnds {
    /// `text` as it is to be saved in the place of `saved`, or `None` if it is
    /// like that already.
    pub(crate) fn clean(self, saved: &str, text: &str) -> Option<String> {
        let line_break = self.line_break.unwrap_or_else(|| LineBreak::of(text));
        let ends_well = matches!(line_break.apply(text), Cow::Borrowed(_));
        let edited = if self.trimmed == Trimmed::Edited || !ends_well {
            line_changes(saved, text)
        } else {
            Vec::new()
        };
        let mut edited = edited.iter().map(|change| &change.new).peekable();
        let mut cleaned = String::with_capacity(text.len() + 1);
        for (number, line) in text.split_inclusive('\n').enumerate() {
            while edited.next_if(|lines| lines.end <= number).is_some() {}
            let is_edited = edited.peek().is_some_and(|lines| lines.contains(&number));
            let content = line.strip_suffix('\n').unwrap_or(line);
            let content = content.strip_suffix('\r').unwrap_or(content);
            let is_trimmed = match self.trimmed {
                Trimmed::None => false,
                Trimmed::Edited => is_edited,
                Trimmed::All => true,
            };
            cleaned.push_str(if is_trimmed {
                content.trim_end_matches([' ', '\t'])
            } else {
                content
            });
            if line.ends_with('\n') && (is_edited || self.line_break.is_some()) {
                cleaned.push_str(line_break.as_str());
            } else {
                cleaned.push_str(&line[content.len()..]);
            }
        }
        if self.final_break && !cleaned.is_empty() && !cleaned.ends_with('\n') {
            cleaned.push_str(line_break.as_str());
        }
        (cleaned != text).then_some(cleaned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_lines_that_are_asked_for_lose_their_blanks() {
        let saved = "a  \nb\nc \n";
        let text = "a  \nb \n \t\nc \nd\t";
        let clean = |trimmed, final_break| {
            let ends = LineEnds {
                trimmed,
                final_break,
                line_break: None,
            };
            ends.clean(saved, text)
        };
        assert_eq!(clean(Trimmed::None, false), None);
        assert_eq!(clean(Trimmed::None, true).unwrap(), format!("{text}\n"));
        assert_eq!(clean(Trimmed::Edited, false).unwrap(), "a  \nb\n\nc \nd");
        assert_eq!(clean(Trimmed::All, true).unwrap(), "a\nb\n\nc\nd\n");
        let all = LineEnds {
            trimmed: Trimmed::All,
            final_break: true,
            line_break: None,
        };
        assert_eq!(all.clean("", "a \r\nb").unwrap(), "a\r\nb\r\n");
        assert_eq!(all.clean("", ""), None);
        assert_eq!(all.clean("", "a\r\n"), None);
    }

    #[test]
    fn new_lines_end_like_the_first_one() {
        let ends = LineEnds::default();
        let saved = "a\r\nb\nc\r\n";
        // The line that ended otherwise before stays as it is.
        let text = "a\r\nb\nc\nd\r\n";
        assert_eq!(ends.clean(saved, text).unwrap(), "a\r\nb\nc\r\nd\r\n");
        assert_eq!(ends.clean(saved, saved), None);
        assert_eq!(ends.clean("a\n", "a\nb\r\n").unwrap(), "a\nb\n");
        let unix = LineEnds {
            line_break: Some(LineBreak::Unix),
            ..ends
        };
        assert_eq!(unix.clean(saved, saved).unwrap(), "a\nb\nc\n");
    }
}
