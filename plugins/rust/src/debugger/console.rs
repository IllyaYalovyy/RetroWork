//! Assembles the debugger's output streams into bounded console lines.

use std::{cell::RefCell, rc::Rc};

use retrowork_platform::{OutputLog, TextLine, Tone, dap::types::OutputEventCategory};

use super::inspection::bounded;

const MAX_LINE_BYTES: usize = 2048;

/// Completed lines and one live line per output stream for the current session.
#[derive(Default)]
pub(super) struct Console {
    log: OutputLog,
    stdout: PartialLine,
    stderr: PartialLine,
    adapter: PartialLine,
    important: PartialLine,
    snapshot: RefCell<Option<Rc<Vec<TextLine>>>>,
}

#[derive(Default)]
struct PartialLine {
    text: String,
    truncated: bool,
}

impl PartialLine {
    fn push(&mut self, text: &str) {
        if !self.truncated {
            let end = text.floor_char_boundary((MAX_LINE_BYTES - self.text.len()).min(text.len()));
            self.text.push_str(&text[..end]);
            self.truncated = end < text.len();
        }
    }

    fn display(&self, tone: Tone) -> TextLine {
        let mut text = self.text.trim_end_matches('\r').to_owned();
        if self.truncated {
            text.push('…');
        }
        TextLine { text, tone }
    }
}

impl Console {
    /// Joins output until newline without mixing different output streams.
    pub(super) fn output(&mut self, category: Option<OutputEventCategory>, text: &str) {
        let (pending, tone) = match category {
            Some(OutputEventCategory::Stdout) => (&mut self.stdout, Tone::Normal),
            Some(OutputEventCategory::Stderr) => (&mut self.stderr, Tone::Error),
            Some(OutputEventCategory::Important) => (&mut self.important, Tone::Warning),
            _ => (&mut self.adapter, Tone::Normal),
        };
        // A single large event need only assemble the lines that can be retained.
        let text = if let Some((end, _)) = text.rmatch_indices('\n').nth(OutputLog::MAX_LINES) {
            *pending = PartialLine::default();
            &text[end + 1..]
        } else {
            text
        };
        let mut complete = Vec::new();
        for fragment in text.split_inclusive('\n') {
            if let Some(line) = fragment.strip_suffix('\n') {
                pending.push(line);
                complete.push(pending.display(tone));
                *pending = PartialLine::default();
            } else {
                pending.push(fragment);
            }
        }
        if !complete.is_empty() {
            self.log.extend(complete);
        }
        self.snapshot.get_mut().take();
    }

    /// Records an evaluation prompt, result or error independently of output fragments.
    pub(super) fn evaluation(&mut self, text: &str, tone: Tone) {
        self.log
            .extend(bounded(text).split_terminator('\n').map(|line| TextLine {
                text: line.trim_end_matches('\r').into(),
                tone,
            }));
        self.snapshot.get_mut().take();
    }

    /// Returns recent completed lines followed by visible unfinished lines.
    pub(super) fn lines(&self) -> Rc<Vec<TextLine>> {
        let mut snapshot = self.snapshot.borrow_mut();
        snapshot
            .get_or_insert_with(|| {
                let pending = [
                    (&self.stdout, Tone::Normal),
                    (&self.stderr, Tone::Error),
                    (&self.adapter, Tone::Normal),
                    (&self.important, Tone::Warning),
                ]
                .into_iter()
                .filter(|(line, _)| !line.text.is_empty() || line.truncated)
                .collect::<Vec<_>>();
                let complete = self.log.lines();
                if pending.is_empty() {
                    return complete;
                }
                let skip = (complete.len() + pending.len()).saturating_sub(OutputLog::MAX_LINES);
                Rc::new(
                    complete[skip..]
                        .iter()
                        .cloned()
                        .chain(pending.into_iter().map(|(line, tone)| line.display(tone)))
                        .collect(),
                )
            })
            .clone()
    }
}
