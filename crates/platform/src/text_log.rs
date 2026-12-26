//! Lines of text that a view shows, such as the output of a program.

use std::{
    collections::VecDeque,
    ops::{Deref, Range},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

use anstream::adapter::WinconBytes;
use anstyle::Style;

use crate::model::Tone;

/// A line of text that a view shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextLine {
    /// The line's text without a line break.
    pub text: String,
    /// Emphasis of the line.
    pub tone: Tone,
    /// The bytes of the text that the program which printed them gave a look
    /// of their own, in order and without overlap.
    pub styles: Vec<(Range<usize>, Style)>,
}

impl TextLine {
    /// A line that looks the same from its start to its end.
    pub fn new(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
            styles: Vec::new(),
        }
    }

    /// The lines of `text`, in which a program put escape codes for colours.
    pub fn styled(text: &str) -> Vec<Self> {
        let mut codes = EscapeCodes::default();
        text.lines().map(|line| codes.read(line)).collect()
    }

    /// Keeps only the bytes `kept` of the text.
    pub fn crop(&mut self, kept: Range<usize>) {
        self.text.truncate(kept.end);
        self.text.drain(..kept.start);
        self.styles.retain_mut(|(part, _)| {
            let (start, end) = (part.start.max(kept.start), part.end.min(kept.end));
            *part = start - kept.start..end.max(start) - kept.start;
            part.start < part.end
        });
    }
}

/// Takes the escape codes of a terminal out of what a program prints. A colour
/// lasts until the program changes it, also over line breaks.
#[derive(Clone, Debug, Default)]
pub struct EscapeCodes(WinconBytes);

impl EscapeCodes {
    /// The next line that the program printed, as a terminal shows it.
    pub fn read(&mut self, printed: &str) -> TextLine {
        let mut line = TextLine::default();
        // The byte after the line ends a code that the line leaves open.
        for bytes in [printed.as_bytes(), b"\x18"] {
            for (style, part) in self.0.extract_next(bytes) {
                let start = line.text.len();
                line.text.push_str(&part);
                if !style.is_plain() {
                    line.styles.push((start..line.text.len(), style));
                }
            }
        }
        // After a carriage return the program prints over the line so far.
        let end = line.text.trim_end_matches('\r').len();
        let start = line.text[..end].rfind('\r').map_or(0, |at| at + 1);
        if start > 0 || end < line.text.len() {
            line.crop(start..end);
        }
        line
    }
}

/// Lines that are added at the end, such as the output of a program. Only the
/// newest are kept, [`Self::MAX_LINES`] unless it was made for fewer.
///
/// A clone is cheap and keeps the lines that it was made with. While there is
/// one, the next change of the log copies all its lines.
#[derive(Clone, Debug)]
pub struct TextLog {
    id: u64,
    lines: Rc<VecDeque<TextLine>>,
    dropped: usize,
    limit: usize,
}

impl TextLog {
    /// Most lines kept; older lines are dropped first.
    pub const MAX_LINES: usize = 10_000;

    /// A log that keeps no more than `limit` lines.
    pub fn with_limit(limit: usize) -> Self {
        Self {
            limit,
            ..Self::default()
        }
    }

    /// Adds a line at the end.
    pub fn push(&mut self, line: TextLine) {
        self.extend([line]);
    }

    /// Adds lines at the end. A text with line breaks becomes several lines.
    pub fn extend(&mut self, added: impl IntoIterator<Item = TextLine>) {
        let lines = Rc::make_mut(&mut self.lines);
        for line in added {
            if line.text.contains('\n') {
                let parts = line.text.lines();
                lines.extend(parts.map(|text| TextLine::new(text, line.tone)));
            } else {
                lines.push_back(line);
            }
            let excess = lines.len().saturating_sub(self.limit);
            lines.drain(..excess);
            self.dropped += excess;
        }
    }

    /// Starts again without lines.
    pub fn clear(&mut self) {
        *self = Self::with_limit(self.limit);
    }

    /// Tells this log from others, and from itself before it was cleared. Two
    /// logs with the same id differ only in lines that were added or dropped.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// How many lines are no longer kept.
    pub fn dropped(&self) -> usize {
        self.dropped
    }
}

impl Default for TextLog {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            lines: Rc::default(),
            dropped: 0,
            limit: Self::MAX_LINES,
        }
    }
}

impl Deref for TextLog {
    type Target = VecDeque<TextLine>;

    fn deref(&self) -> &Self::Target {
        &self.lines
    }
}

impl FromIterator<TextLine> for TextLog {
    fn from_iter<T: IntoIterator<Item = TextLine>>(lines: T) -> Self {
        let mut log = Self::default();
        log.extend(lines);
        log
    }
}

/// Logs are equal when they have the same lines.
impl PartialEq for TextLog {
    fn eq(&self, other: &Self) -> bool {
        (self.dropped, &self.lines) == (other.dropped, &other.lines)
    }
}

impl Eq for TextLog {}

#[cfg(test)]
mod tests {
    use super::*;
    use anstyle::AnsiColor;

    /// The text of `line` and what is styled in it.
    fn parts(line: &TextLine) -> (&str, Vec<(&str, Style)>) {
        let styled = (line.styles.iter())
            .map(|(part, style)| (&line.text[part.clone()], *style))
            .collect();
        (&line.text, styled)
    }

    #[test]
    fn colours_are_read_from_escape_codes_and_last_until_they_change() {
        let red = AnsiColor::BrightRed.on_default();
        let lines = TextLine::styled(
            "\x1b[1m\x1b[91merror\x1b[0m: no\u{e9}l\n\x1b[38;5;9mfirst\nsecond\x1b[0m third",
        );
        let shown: Vec<_> = lines.iter().map(parts).collect();
        let indexed = Style::new().fg_color(Some(anstyle::Ansi256Color(9).into()));
        assert_eq!(
            shown,
            [
                ("error: no\u{e9}l", vec![("error", red.bold())]),
                ("first", vec![("first", indexed)]),
                ("second third", vec![("second", indexed)]),
            ]
        );
    }

    #[test]
    fn a_line_shows_what_was_printed_last_over_it() {
        let mut codes = EscapeCodes::default();
        let green = AnsiColor::Green.on_default();
        let line = codes.read("10%\r\x1b[32m100%\x1b[0m done\r");
        assert_eq!(parts(&line), ("100% done", vec![("100%", green)]));
        // A code that was cut off or never ended takes nothing of the next line.
        for open in ["cut \x1b[3", "title \x1b]0;name"] {
            let shown = codes.read(open);
            assert_eq!(shown.text, open.split('\x1b').next().unwrap());
            assert_eq!(codes.read("Hello").text, "Hello");
        }
    }

    #[test]
    fn a_log_drops_its_oldest_lines_and_clones_keep_theirs() {
        let mut log = TextLog::default();
        log.push(TextLine::new("one\ntwo", Tone::Error));
        let (id, before) = (log.id(), log.clone());
        assert_eq!(log[1], TextLine::new("two", Tone::Error));

        log.extend((0..TextLog::MAX_LINES).map(|n| TextLine::new(n.to_string(), Tone::Normal)));
        assert_eq!((log.len(), log.dropped()), (TextLog::MAX_LINES, 2));
        assert_eq!((log[0].text.as_str(), log.id()), ("0", id));
        assert_eq!(before.len(), 2, "the clone is unaffected");

        log.clear();
        assert!(log.is_empty() && log.dropped() == 0 && log.id() != id);

        let mut short = TextLog::with_limit(2);
        for _ in 0..2 {
            short.extend(["a", "b", "c"].map(|text| TextLine::new(text, Tone::Normal)));
            assert_eq!((short[0].text.as_str(), short.len()), ("b", 2));
            assert_eq!(short.dropped(), 1);
            short.clear();
        }
    }
}
