//! Assembles the debugger's output streams into bounded console lines.

use retrowork_host::codes::EscapeCodes;
use retrowork_platform::{TextLine, TextLog, Tone, dap::types::OutputEventCategory};
use serde_json::Value;

use super::{names::short, values::bounded};

const MAX_LINE_BYTES: usize = 2048;

/// The message of a breakpoint from the texts and values in turn that GDB sends
/// for it with the plugin's script.
pub(super) fn message(parts: &Value) -> Option<String> {
    let mut parts: Vec<String> = serde_json::from_value(parts.clone()).ok()?;
    for value in parts.iter_mut().skip(1).step_by(2) {
        *value = short(value);
    }
    Some(parts.concat().trim_end().to_owned())
}

/// Completed lines and one live line per output stream for the current session.
pub(super) struct Console {
    lines: TextLog,
    stdout: Stream,
    stderr: Stream,
    adapter: Stream,
    important: Stream,
}

/// Where one kind of output comes from.
struct Stream {
    tone: Tone,
    codes: EscapeCodes,
    /// What came since the last line break.
    text: String,
    truncated: bool,
}

impl Stream {
    fn new(tone: Tone) -> Self {
        Self {
            tone,
            codes: EscapeCodes::default(),
            text: String::new(),
            truncated: false,
        }
    }

    fn push(&mut self, text: &str) {
        if !self.truncated {
            let end = text.floor_char_boundary((MAX_LINE_BYTES - self.text.len()).min(text.len()));
            self.text.push_str(&text[..end]);
            self.truncated = end < text.len();
        }
    }

    /// The line so far, read with `codes`.
    fn line(&self, codes: &mut EscapeCodes) -> TextLine {
        let mut line = TextLine::from(codes.read(&self.text));
        if self.truncated {
            line.text.push('…');
        }
        line.tone = self.tone;
        line
    }

    /// Ends the line at a line break.
    fn finish(&mut self) -> TextLine {
        let mut codes = std::mem::take(&mut self.codes);
        let line = self.line(&mut codes);
        *self = Self {
            codes,
            ..Self::new(self.tone)
        };
        line
    }
}

impl Default for Console {
    fn default() -> Self {
        Self {
            lines: TextLog::default(),
            stdout: Stream::new(Tone::Normal),
            stderr: Stream::new(Tone::Error),
            adapter: Stream::new(Tone::Normal),
            important: Stream::new(Tone::Warning),
        }
    }
}

impl Console {
    /// Joins output until newline without mixing different output streams.
    pub(super) fn output(&mut self, category: Option<OutputEventCategory>, text: &str) {
        let stream = match category {
            Some(OutputEventCategory::Stdout) => &mut self.stdout,
            Some(OutputEventCategory::Stderr) => &mut self.stderr,
            Some(OutputEventCategory::Important) => &mut self.important,
            _ => &mut self.adapter,
        };
        for part in text.split_inclusive('\n') {
            if let Some(end) = part.strip_suffix('\n') {
                stream.push(end);
                self.lines.push(stream.finish());
            } else {
                stream.push(part);
            }
        }
    }

    /// Adds a line of its own, such as an evaluated expression or the message of
    /// a breakpoint, whatever the streams have not ended yet.
    pub(super) fn add_line(&mut self, text: &str, tone: Tone) {
        self.lines.push(TextLine::new(bounded(text), tone));
    }

    /// The completed lines.
    pub(super) fn lines(&self) -> TextLog {
        self.lines.clone()
    }

    /// The last line of each stream that has not ended it yet.
    pub(super) fn unfinished(&self) -> Vec<TextLine> {
        [&self.stdout, &self.stderr, &self.adapter, &self.important]
            .into_iter()
            .filter(|stream| !stream.text.is_empty())
            .map(|stream| stream.line(&mut stream.codes.clone()))
            .collect()
    }
}
