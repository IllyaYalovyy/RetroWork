//! What tools found wrong in an open text. The problems stay with the text
//! they are about while it is edited.

use std::{cell::OnceCell, ops::Range, ptr, rc::Rc};

use ropey::{Rope, RopeSlice};

use crate::{
    TextPoint,
    document_session::{Diagnostic, DiagnosticDetails, Fix},
    gutter::{Alignment, LINE_ENDING, Splice, changed_lines, line_start, line_text, row_at},
};

/// The problems in the text of one editing session.
#[derive(Debug, Default)]
pub(crate) struct Diagnostics {
    /// What an analysis of the edited text found. It looks again after each
    /// edit.
    live: Rc<[Diagnostic]>,
    /// The saved file that tools read, and what they found in it.
    read: (Rope, Rc<[Diagnostic]>),
    /// The same problems at their places in the edited text.
    saved: Rc<[Diagnostic]>,
    /// What became of each of the saved ones since.
    since: Vec<Since>,
    /// What editors mark: all but the edited ones, by place.
    shown: OnceCell<Rc<[Diagnostic]>>,
}

/// What edits did to a problem.
#[derive(Debug)]
struct Since {
    /// Whether its text was edited, which may have dealt with it.
    edited: bool,
    /// The fixes that still fit, at their places in the edited text.
    fixes: Vec<Fix>,
}

impl Diagnostics {
    pub(crate) fn live(&self) -> Rc<[Diagnostic]> {
        Rc::clone(&self.live)
    }

    pub(crate) fn saved(&self) -> Rc<[Diagnostic]> {
        Rc::clone(&self.saved)
    }

    pub(crate) fn shown(&self) -> Rc<[Diagnostic]> {
        let shown = self.shown.get_or_init(|| {
            let saved = self.saved.iter().zip(&self.since);
            let saved = saved
                .filter(|(_, since)| !since.edited)
                .map(|(item, _)| item);
            let mut shown: Vec<_> = self.live.iter().chain(saved).cloned().collect();
            shown.sort_by_key(|diagnostic| (diagnostic.start, diagnostic.end));
            shown.into()
        });
        Rc::clone(shown)
    }

    /// The fixes that still fit for the saved one with these `details`.
    pub(crate) fn fixes(&self, details: &DiagnosticDetails) -> Vec<Fix> {
        let mut saved = self.saved.iter().zip(&self.since);
        saved
            .find(|(diagnostic, _)| ptr::eq(&*diagnostic.details, details))
            .map_or_else(Vec::new, |(_, since)| since.fixes.clone())
    }

    pub(crate) fn set_live(&mut self, found: Vec<Diagnostic>) {
        self.live = found.into();
        self.shown.take();
    }

    /// Takes what tools found in the text `file`, which was edited to `text`
    /// since. Fixes for an older text of the file are left out.
    pub(crate) fn set_saved(&mut self, found: Vec<Diagnostic>, file: &Rope, text: &Rope) {
        self.read = (file.clone(), found.into());
        self.restore();
        if !self.saved.is_empty() && file != text {
            self.move_saved(&Change::new(file, text, None));
        }
    }

    /// Puts the saved ones where the tools found them.
    fn restore(&mut self) {
        let (file, found) = &self.read;
        self.since = (found.iter())
            .map(|diagnostic| {
                let fixes = diagnostic.details.fixes.iter();
                Since {
                    edited: false,
                    fixes: fixes.filter(|fix| fits(fix, file)).cloned().collect(),
                }
            })
            .collect();
        self.saved = Rc::clone(found);
        self.shown.take();
    }

    /// Moves the problems along with an edit of `old` to `new`: the bytes that
    /// it replaced and the end of their replacement, or `None` if the whole
    /// text was replaced. A text that is again the one that tools read has all
    /// that they found.
    pub(crate) fn follow(&mut self, old: &Rope, new: &Rope, edit: Option<(Range<usize>, usize)>) {
        if self.live.is_empty() && self.saved.is_empty() {
            return;
        }
        let by_tool = edit.is_none();
        let change = Change::new(old, new, edit);
        if !self.saved.is_empty() && *new == self.read.0 {
            self.restore();
        } else {
            for since in self.since.iter_mut().filter(|_| by_tool) {
                since.edited |= since.fixes.iter().any(|fix| fixed(old, fix) == *new);
            }
            self.move_saved(&change);
        }
        // The analysis is about to look again. Until then only what lost its
        // text goes away.
        let mut live = self.live.to_vec();
        live.retain_mut(|diagnostic| {
            let edited = change.moves(&mut diagnostic.start, &mut diagnostic.end);
            !edited || diagnostic.start < diagnostic.end
        });
        self.live = live.into();
        self.shown.take();
    }

    fn move_saved(&mut self, change: &Change<'_>) {
        let saved = Rc::make_mut(&mut self.saved);
        for (diagnostic, since) in saved.iter_mut().zip(&mut self.since) {
            since.edited |= change.moves(&mut diagnostic.start, &mut diagnostic.end);
            since.fixes.retain_mut(|fix| {
                let mut parts = fix.parts.iter_mut();
                !since.edited && !parts.any(|part| change.moves(&mut part.start, &mut part.end))
            });
        }
    }
}

/// How a text changed.
enum Change<'a> {
    Edit(Edit),
    /// Several lines at once, as when they are formatted or moved. The lines
    /// are compared.
    Lines(Alignment<'a>),
}

/// Text at one place that was replaced by other text.
struct Edit {
    start: TextPoint,
    old_end: TextPoint,
    new_end: TextPoint,
    /// Whether the new text goes on with a name that ends where it starts, and
    /// with one that starts where it ends.
    joins: [bool; 2],
}

impl<'a> Change<'a> {
    fn new(old: &'a Rope, new: &'a Rope, edit: Option<(Range<usize>, usize)>) -> Self {
        let edit = edit.and_then(|(before, end)| Splice::from_edit(old, new, before, end));
        let Some(Splice { before, after }) = edit else {
            let (before, after) = changed_lines(old, new);
            return Self::Lines(Alignment::new(old, new, before, after));
        };
        let rows = |text, bytes: &Range<usize>| row_at(text, bytes.start)..row_at(text, bytes.end);
        let (old_rows, new_rows) = (rows(old, &before), rows(new, &after));
        if !old_rows.is_empty() && !new_rows.is_empty() {
            let (old_rows, new_rows) = (
                old_rows.start..old_rows.end + 1,
                new_rows.start..new_rows.end + 1,
            );
            return Self::Lines(Alignment::new(old, new, old_rows, new_rows));
        }
        let (head, tail) = common(old.slice(before.clone()), new.slice(after.clone()));
        let after = after.start + head..after.end - tail;
        Self::Edit(Edit {
            start: point_at(old, before.start + head),
            old_end: point_at(old, before.end - tail),
            new_end: point_at(new, after.end),
            joins: joins(new.slice(after)),
        })
    }

    /// Moves `start` and `end` to where the text between them is now. Returns
    /// whether that text was edited.
    fn moves(&self, start: &mut TextPoint, end: &mut TextPoint) -> bool {
        let ((new_start, new_end), edited) = match self {
            Self::Edit(edit) => (
                (edit.moved(*start, true), edit.moved(*end, false)),
                edit.touches(*start, *end),
            ),
            Self::Lines(lines) => match (line_of(lines, *start), line_of(lines, *end)) {
                (Ok((start, first)), Ok((end, last))) => (
                    (first.moved(start, true), last.moved(end, false)),
                    first.touches(start, end) || last.touches(start, end),
                ),
                (first, last) => {
                    let place = |line: Result<(TextPoint, Edit), TextPoint>| {
                        line.map_or_else(|place| place, |(point, _)| point)
                    };
                    ((place(first), place(last)), true)
                }
            },
        };
        (*start, *end) = (new_start, new_end.max(new_start));
        edited
    }
}

impl Edit {
    /// Where `point` is after the edit. Text that is put in there comes before
    /// it when it `starts` something, and after it otherwise.
    fn moved(&self, point: TextPoint, starts: bool) -> TextPoint {
        let inserts = self.start == self.old_end;
        if point < self.start || (point == self.start && !(inserts && starts)) {
            return point;
        }
        if point < self.old_end {
            return if starts { self.new_end } else { self.start };
        }
        let line = self.new_end.line + (point.line - self.old_end.line);
        if point.line == self.old_end.line {
            TextPoint::new(
                line,
                self.new_end.column + (point.column - self.old_end.column),
            )
        } else {
            TextPoint::new(line, point.column)
        }
    }

    /// Whether the edit is in the text from `start` to `end` or adds to a name
    /// at one of its ends. A place without text is about what is missing there.
    fn touches(&self, start: TextPoint, end: TextPoint) -> bool {
        if self.start == self.old_end && self.start == self.new_end {
            return false;
        }
        if start == end {
            return self.start <= start && start <= self.old_end;
        }
        let [joins_before, joins_after] = self.joins;
        (self.start < end && start < self.old_end)
            || (self.start == end && joins_before)
            || (self.old_end == start && joins_after)
    }
}

/// `point` on the line that took the place of its line, and the edit that is
/// left there. For a line that is gone, only the place where it was.
fn line_of(lines: &Alignment<'_>, point: TextPoint) -> Result<(TextPoint, Edit), TextPoint> {
    let last = lines.old.len_lines(LINE_ENDING) - 1;
    let row = point.line.saturating_sub(1).min(last);
    let target =
        (lines.row(row)).map_err(|(byte, _)| TextPoint::new(row_at(lines.new, byte) + 1, 1))?;
    let old = line_text(lines.old.line(row, LINE_ENDING));
    let new = line_text(lines.new.line(target, LINE_ENDING));
    let (head, tail) = common(old, new);
    let at = |line: RopeSlice<'_>, byte| {
        TextPoint::new(target + 1, line.slice(..byte).chars().count() + 1)
    };
    let edit = Edit {
        start: at(old, head),
        old_end: at(old, old.len() - tail),
        new_end: at(new, new.len() - tail),
        joins: joins(new.slice(head..new.len() - tail)),
    };
    Ok((TextPoint::new(target + 1, point.column), edit))
}

/// How many bytes `old` and `new` share at the start, and then at the end.
fn common(old: RopeSlice<'_>, new: RopeSlice<'_>) -> (usize, usize) {
    let same = (old.chars().zip(new.chars())).take_while(|(old, new)| old == new);
    let head = same.map(|(sign, _)| sign.len_utf8()).sum();
    let left = old.len().min(new.len()) - head;
    let (mut old, mut new) = (old.chars_at(old.len()), new.chars_at(new.len()));
    let mut tail = 0;
    while let (Some(sign), Some(other)) = (old.prev(), new.prev())
        && sign == other
        && tail + sign.len_utf8() <= left
    {
        tail += sign.len_utf8();
    }
    (head, tail)
}

/// Whether text that is put in starts and ends with a sign of a name.
fn joins(text: RopeSlice<'_>) -> [bool; 2] {
    [text.chars().next(), text.chars_at(text.len()).prev()]
        .map(|sign| sign.is_some_and(|sign| sign == '_' || sign.is_alphanumeric()))
}

/// Whether `text` has the lines that the tool read when it suggested `fix`.
fn fits(fix: &Fix, text: &Rope) -> bool {
    fix.parts.iter().all(|part| {
        let rows = part.start.line.saturating_sub(1)..part.end.line;
        let same = |(row, line): (usize, &String)| {
            (line_text(text.line(row, LINE_ENDING)).chars()).eq(line.chars())
        };
        rows.len() == part.lines.len()
            && rows.end <= text.len_lines(LINE_ENDING)
            && rows.zip(&part.lines).all(same)
    })
}

/// `text` with the changes of `fix`.
pub(crate) fn fixed(text: &Rope, fix: &Fix) -> Rope {
    let mut text = text.clone();
    // The last one is first, so that the places of the others stay right.
    for part in fix.parts.iter().rev() {
        let start = byte_at(&text, part.start);
        text.remove(start..byte_at(&text, part.end));
        text.insert(start, &part.text);
    }
    text
}

/// Where the text at `point` of `old` is in `new`.
pub(crate) fn moved(old: &Rope, new: &Rope, point: TextPoint) -> TextPoint {
    let (mut start, mut end) = (point, point);
    Change::new(old, new, None).moves(&mut start, &mut end);
    start
}

/// The byte of `text` at `point`, or the nearest one on its line.
fn byte_at(text: &Rope, point: TextPoint) -> usize {
    let last = text.len_lines(LINE_ENDING) - 1;
    let row = point.line.saturating_sub(1).min(last);
    let line = line_text(text.line(row, LINE_ENDING));
    let before = line.chars().take(point.column.saturating_sub(1));
    line_start(text, row) + before.map(char::len_utf8).sum::<usize>()
}

/// The place of a byte of `text`.
pub(crate) fn point_at(text: &Rope, byte: usize) -> TextPoint {
    let row = row_at(text, byte);
    let before = text.slice(line_start(text, row)..byte);
    TextPoint::new(row + 1, before.chars().count() + 1)
}
