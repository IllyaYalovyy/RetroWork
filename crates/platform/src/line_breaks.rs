//! What ends the lines of a text: `\n` or, as on Windows, `\r\n`.

use std::borrow::Cow;

use ropey::{LineType, Rope};
use serde::{Deserialize, Serialize};

/// The menu with the commands that change the line breaks of a text. The status bar
/// opens it, too.
pub const MENU_LINE_BREAKS: &str = "line-breaks";

/// What ends a line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineBreak {
    /// `\n`, also called LF.
    #[default]
    Unix,
    /// `\r\n`, also called CRLF.
    Windows,
}

impl LineBreak {
    /// The first one in `text`. Those that are added to the text are to be like it.
    pub fn of(text: &str) -> Self {
        match text.find('\n') {
            Some(at) if text[..at].ends_with('\r') => Self::Windows,
            _ => Self::Unix,
        }
    }

    /// The first one in `text`, like [`Self::of`].
    pub fn of_rope(text: &Rope) -> Self {
        let first = text.line(0, LineType::LF);
        let mut end = first.bytes_at(first.len());
        match (end.prev(), end.prev()) {
            (Some(b'\n'), Some(b'\r')) => Self::Windows,
            _ => Self::Unix,
        }
    }

    /// The characters of the break.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unix => "\n",
            Self::Windows => "\r\n",
        }
    }

    /// Its short name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Unix => "LF",
            Self::Windows => "CRLF",
        }
    }

    /// `text` with this break after each of its lines.
    pub fn apply(self, text: &str) -> Cow<'_, str> {
        let is_like_it = (text.match_indices('\n'))
            .all(|(at, _)| text[..at].ends_with('\r') == (self == Self::Windows));
        if is_like_it {
            return Cow::Borrowed(text);
        }
        let unix = text.replace("\r\n", "\n");
        Cow::Owned(match self {
            Self::Unix => unix,
            Self::Windows => unix.replace('\n', "\r\n"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_goes_by_its_first_line_break() {
        for (text, expected) in [
            ("", LineBreak::Unix),
            ("one", LineBreak::Unix),
            ("one\r", LineBreak::Unix),
            ("\n", LineBreak::Unix),
            ("\r\n", LineBreak::Windows),
            ("one\r\ntwo\n", LineBreak::Windows),
            ("one\ntwo\r\n", LineBreak::Unix),
        ] {
            assert_eq!(LineBreak::of(text), expected, "{text:?}");
            assert_eq!(LineBreak::of_rope(&text.into()), expected, "{text:?}");
        }
        let mixed = "one\r\n\ntwo\r";
        assert_eq!(LineBreak::Windows.apply(mixed), "one\r\n\r\ntwo\r");
        assert_eq!(LineBreak::Unix.apply(mixed), "one\n\ntwo\r");
        for same in ["one\r\ntwo", "one"] {
            assert!(matches!(LineBreak::Windows.apply(same), Cow::Borrowed(_)));
        }
    }
}
