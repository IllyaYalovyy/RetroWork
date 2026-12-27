//! The ends of the lines of a file that is saved: without blanks there, and with
//! a line break after the last one, if the file is to have them so.

use retrowork_platform::changes::line_changes;
use serde::{Deserialize, Serialize};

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
}

impl LineEnds {
    /// `text` as it is to be saved in the place of `saved`, or `None` if it is
    /// like that already.
    pub(crate) fn clean(self, saved: &str, text: &str) -> Option<String> {
        let changed = match self.trimmed {
            Trimmed::None => Vec::new(),
            Trimmed::Edited => (line_changes(saved, text).into_iter())
                .map(|change| change.new)
                .collect(),
            Trimmed::All => std::iter::once(0..usize::MAX).collect(),
        };
        let mut changed = changed.iter().peekable();
        let mut cleaned = String::with_capacity(text.len() + 1);
        for (number, line) in text.split_inclusive('\n').enumerate() {
            while changed.next_if(|lines| lines.end <= number).is_some() {}
            let content = line.trim_end_matches(['\r', '\n']);
            if changed.peek().is_some_and(|lines| lines.contains(&number)) {
                cleaned.push_str(content.trim_end_matches([' ', '\t']));
            } else {
                cleaned.push_str(content);
            }
            cleaned.push_str(&line[content.len()..]);
        }
        if self.final_break && !cleaned.is_empty() && !cleaned.ends_with('\n') {
            let windows = text.contains("\r\n");
            cleaned.push_str(if windows { "\r\n" } else { "\n" });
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
            };
            ends.clean(saved, text)
        };
        assert_eq!(clean(Trimmed::None, false), None);
        assert_eq!(clean(Trimmed::None, true).unwrap(), format!("{text}\n"));
        assert_eq!(clean(Trimmed::Edited, false).unwrap(), "a  \nb\n\nc \nd");
        assert_eq!(clean(Trimmed::All, true).unwrap(), "a\nb\n\nc\nd\n");
        let windows = LineEnds {
            trimmed: Trimmed::All,
            final_break: true,
        };
        assert_eq!(windows.clean("", "a \r\nb").unwrap(), "a\r\nb\r\n");
        assert_eq!(windows.clean("", ""), None);
        assert_eq!(windows.clean("", "a\r\n"), None);
    }
}
