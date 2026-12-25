//! What a compiler printed about a problem, in the colours of a terminal.
//!
//! The text comes without colours. The parts that a compiler sets apart are
//! found by their shape: the severity a message starts with, the frame around
//! quoted code, and the marks under that code with their labels.

use super::*;
use gpui::{HighlightStyle, base::SelectableText};
use retrowork_platform::Tone;

/// How a part of a report looks: its colour and whether it is bold.
type Paint = (Range<usize>, Tone, bool);

/// The colour of the frame around quoted code and of the marks for places that
/// explain the problem.
const FRAME: Tone = Tone::Info;

impl Workbench {
    /// The report at the top of the text of the view `prefix`. It can be
    /// selected and copied.
    pub(super) fn report(&self, prefix: &str, report: &str, cx: &App) -> Div {
        let id = format!("{prefix}.report");
        let colors = paints(report).into_iter().map(|(range, tone, strong)| {
            let style = HighlightStyle {
                color: (tone != Tone::Normal).then(|| theme::tone(tone).into()),
                font_weight: strong.then_some(gpui::FontWeight::BOLD),
                ..Default::default()
            };
            (range, style)
        });
        div()
            .relative()
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(px(FONT_SIZE - 0.5))
            .child(SelectableText::new(eid(id.clone()), report.to_owned()).highlights(colors))
            .child(
                Probe::new(id, Role::Text, "Report")
                    .value(report)
                    .element(&self.frame),
            )
    }
}

/// The coloured parts of `report`, in order and without overlap.
fn paints(report: &str) -> Vec<Paint> {
    let mut painter = Painter {
        paints: Vec::new(),
        severity: Tone::Error,
        marks: Vec::new(),
    };
    let mut start = 0;
    for line in report.split_inclusive('\n') {
        painter.line(line.trim_end(), start);
        start += line.len();
    }
    painter.paints
}

struct Painter {
    paints: Vec<Paint>,
    /// What the marks `^^^` stand for: the severity of their message.
    severity: Tone,
    /// The columns where the marks under the last quoted line start. A label
    /// on a line of its own starts in the column of its mark.
    marks: Vec<(usize, Tone)>,
}

impl Painter {
    /// Colours `line`, which starts at the byte `at` of the report.
    fn line(&mut self, line: &str, at: usize) {
        let body = line.trim_start();
        let indent = line.len() - body.len();
        if indent == 0
            && let Some((label, tone)) = title(body)
        {
            // The message itself stands out from the notes about it.
            let message = matches!(tone, Tone::Error | Tone::Warning);
            self.severity = tone;
            self.paint(at..at + label, tone, true);
            self.paint(at + label..at + line.len(), Tone::Normal, message);
            return;
        }
        let at = at + indent;
        if body.starts_with("-->") || body.starts_with(":::") || body == "..." {
            self.paint(at..at + 3, FRAME, false);
        } else if let Some(note) = body.strip_prefix("= ") {
            self.paint(at..at + 1, FRAME, false);
            let label = title(note).map_or(0, |(label, _)| label);
            self.paint(at + 2..at + 2 + label, Tone::Normal, true);
        } else if let Some(rest) = body.strip_prefix('|') {
            self.paint(at..at + 1, FRAME, false);
            self.labels(rest, at + 1);
        } else {
            self.quoted(body, at);
        }
    }

    /// Colours a line of code with its number, as it is or as a suggestion.
    fn quoted(&mut self, body: &str, at: usize) {
        let code = body.trim_start_matches(|character: char| character.is_ascii_digit());
        let code = if code.len() == body.len() {
            // Suggestions can leave the number out.
            match body.strip_prefix("LL") {
                Some(code) => code,
                None => return,
            }
        } else {
            code
        };
        let sign = code.trim_start();
        let frame = at + body.len() - sign.len();
        let end = at + body.len();
        let tone = match sign.chars().next() {
            Some('|') => FRAME,
            Some('+' | '~') => Tone::Success,
            Some('-') => Tone::Error,
            _ => return,
        };
        self.marks.clear();
        if tone != FRAME {
            self.paint(at..frame, FRAME, false);
            self.paint(frame..end, tone, false);
            return;
        }
        self.paint(at..frame + 1, FRAME, false);
        // The side of a mark over several lines stands before the code.
        let mut side = sign[1..].chars();
        if side.next() == Some(' ')
            && matches!(side.next(), Some('/' | '|'))
            && side.next().is_none_or(|next| next == ' ')
        {
            self.paint(frame + 2..frame + 3, self.severity, false);
        }
    }

    /// Colours the marks in `text`, a line below quoted code, and what it says
    /// about them.
    fn labels(&mut self, text: &str, at: usize) {
        // Without marks of its own, the line belongs to the marks above it.
        let mut last = None;
        let mut column = 0;
        let mut rest = text;
        while let Some(first) = rest.chars().next() {
            let run = rest.len() - rest.trim_start_matches(first).len();
            let start = at + text.len() - rest.len();
            let after = rest[run..].chars().next();
            let ends = after.is_none_or(|next| " ^-_".contains(next));
            let above = |marks: &[(usize, Tone)]| {
                (marks.iter().find(|(place, _)| *place == column)).map(|(_, tone)| *tone)
            };
            let tone = match first {
                ' ' => None,
                '^' if ends => Some(self.severity),
                '-' if ends => Some(FRAME),
                '+' | '~' if ends => Some(Tone::Success),
                // Leads to the mark at its end.
                '_' if after == Some('^') => Some(self.severity),
                '_' if after == Some('-') => Some(FRAME),
                '|' if ends => Some(above(&self.marks).unwrap_or(self.severity)),
                _ => {
                    // The label takes the rest of the line.
                    let tone = last.or_else(|| above(&self.marks)).unwrap_or(FRAME);
                    self.paint(start..at + text.len(), tone, false);
                    return;
                }
            };
            if let Some(tone) = tone {
                self.paint(start..start + run, tone, false);
                if first != '|' {
                    last = Some(tone);
                    self.marks.push((column, tone));
                }
            }
            column += run;
            rest = &rest[run..];
        }
    }

    fn paint(&mut self, range: Range<usize>, tone: Tone, strong: bool) {
        if !range.is_empty() && (strong || tone != Tone::Normal) {
            self.paints.push((range, tone, strong));
        }
    }
}

/// The length of the severity that `line` starts with, including the code of
/// the problem, and its colour. `None` if it is no message.
fn title(line: &str) -> Option<(usize, Tone)> {
    let word = line.find([':', '['])?;
    let tone = match &line[..word] {
        "error" => Tone::Error,
        "warning" => Tone::Warning,
        "note" | "help" => Tone::Success,
        _ => return None,
    };
    let label = match line[word..].strip_prefix('[') {
        Some(code) => word + code.find("]:")? + 2,
        None => word,
    };
    Some((label, tone))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The coloured parts of `report` as text.
    fn painted(report: &str) -> Vec<(&str, Tone)> {
        (paints(report).into_iter())
            .map(|(range, tone, _)| (&report[range], tone))
            .collect()
    }

    #[test]
    fn the_parts_of_a_compiler_message_are_told_apart() {
        let report = "\
error[E0308]: mismatched types
  --> src/main.rs:12:5
   |
10 | fn answer(number: u8) -> i32 {
   |                          --- expected `i32` because of return type
11 |     // Not yet.
12 |     \"hello\"
   |     ^^^^^^^ expected `i32`, found `&str`
   |
   = note: expected type `i32`
note: function defined here
  --> src/lib.rs:3:8
help: try this
   |
12 -     \"hello\"
12 +     5
   |     ~
";
        assert_eq!(
            painted(report),
            [
                ("error[E0308]", Tone::Error),
                (": mismatched types", Tone::Normal),
                ("-->", FRAME),
                ("|", FRAME),
                ("10 |", FRAME),
                ("|", FRAME),
                ("---", FRAME),
                ("expected `i32` because of return type", FRAME),
                ("11 |", FRAME),
                ("12 |", FRAME),
                ("|", FRAME),
                ("^^^^^^^", Tone::Error),
                ("expected `i32`, found `&str`", Tone::Error),
                ("|", FRAME),
                ("=", FRAME),
                ("note", Tone::Normal),
                ("note", Tone::Success),
                ("-->", FRAME),
                ("help", Tone::Success),
                ("|", FRAME),
                ("12 ", FRAME),
                ("-     \"hello\"", Tone::Error),
                ("12 ", FRAME),
                ("+     5", Tone::Success),
                ("|", FRAME),
                ("~", Tone::Success),
            ]
        );
    }

    #[test]
    fn a_label_has_the_colour_of_the_mark_above_it() {
        let report = "\
warning: unused
  |
4 |     add(one, \"two\");
  |     --- ^^^ `u8`
  |     |
  |     arguments are wrong
7 | /     match it {
8 | |     }
  | |_____^ not covered
";
        assert_eq!(
            painted(report)[3..],
            [
                ("4 |", FRAME),
                ("|", FRAME),
                ("---", FRAME),
                ("^^^", Tone::Warning),
                ("`u8`", Tone::Warning),
                ("|", FRAME),
                ("|", FRAME),
                ("|", FRAME),
                ("arguments are wrong", FRAME),
                ("7 |", FRAME),
                ("/", Tone::Warning),
                ("8 |", FRAME),
                ("|", Tone::Warning),
                ("|", FRAME),
                ("|", Tone::Warning),
                ("_____", Tone::Warning),
                ("^", Tone::Warning),
                ("not covered", Tone::Warning),
            ]
        );
    }
}
