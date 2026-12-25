//! The changed lines between two texts, and how two editors show them.
//!
//! [`line_changes`] finds the runs of lines that differ, as Git does.
//! [`ChangeLayout`] places both texts on common rows, so that lines which
//! belong together stay level, and stands one row in for each long run of
//! unchanged lines. [`take_changes`] moves chosen changes from one text into
//! another, which is what staging and unstaging a part of a file come down to,
//! and [`undo_changes`] tells the edit that undoes some. [`Reviewed`] tells
//! which changes the user has seen, although the texts went on changing.
//!
//! Lines are counted from zero, as an editor shows them: a text that ends with
//! a line break has an empty last line.

mod reviewed;

use std::ops::Range;

use gix_imara_diff::{Algorithm, Diff, InternedInput, sources};

pub use reviewed::Reviewed;

/// Unchanged lines that stay visible on each side of a change.
pub const CONTEXT_LINES: usize = 3;

/// The fewest unchanged lines worth hiding behind a row of their own.
const MIN_HIDDEN_LINES: usize = 4;

/// The most text in which the changed words of one change are looked for.
const MAX_WORD_DIFF_BYTES: usize = 32 * 1024;

/// One run of changed lines. The lines `new` took the place of the lines
/// `old`; either may be empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineChange {
    /// The lines of the old text.
    pub old: Range<usize>,
    /// The lines of the new text.
    pub new: Range<usize>,
}

impl LineChange {
    /// Whether the change made one of `lines` of the new text. Without lines,
    /// or for a change that only removed some, meeting there is enough.
    pub fn touches(&self, lines: &Range<usize>) -> bool {
        touches(&self.new, lines)
    }

    /// The part of this change that made `lines` of the new text, together with
    /// the old lines that stand level with them. The last new line also stands
    /// for the old lines below it. A change that only removed lines has no
    /// parts and stays whole.
    pub fn part(&self, lines: &Range<usize>) -> Self {
        let start = lines.start.clamp(self.new.start, self.new.end);
        let end = lines.end.clamp(start, self.new.end);
        if self.new.is_empty() || (start..end) == self.new {
            return self.clone();
        }
        let level = |line: usize| (self.old.start + line - self.new.start).min(self.old.end);
        let old_end = if end == self.new.end {
            self.old.end
        } else {
            level(end)
        };
        Self {
            old: level(start)..old_end,
            new: start..end,
        }
    }
}

/// Finds the runs of lines that differ between two texts, in order, with
/// Git's Histogram algorithm and its rules for placing ambiguous changes.
pub fn line_changes(old: &str, new: &str) -> Vec<LineChange> {
    let input = InternedInput::new(sources::lines(old), sources::lines(new));
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    diff.hunks()
        .map(|hunk| LineChange {
            old: hunk.before.start as usize..hunk.before.end as usize,
            new: hunk.after.start as usize..hunk.after.end as usize,
        })
        .collect()
}

/// How many lines an editor shows for `text`.
pub fn editor_lines(text: &str) -> usize {
    text.bytes().filter(|byte| *byte == b'\n').count() + 1
}

/// The byte offset where each line of `text` starts, and the end of the text.
fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(
        text.bytes()
            .enumerate()
            .filter(|(_, byte)| *byte == b'\n')
            .map(|(at, _)| at + 1),
    );
    starts.push(text.len());
    starts
}

/// The bytes of `lines` in the text whose lines start at `starts`.
fn bytes_of(starts: &[usize], lines: &Range<usize>) -> Range<usize> {
    let at = |line: usize| starts[line.min(starts.len() - 1)];
    at(lines.start)..at(lines.end)
}

/// The words that differ within one change, as byte ranges of the old and of
/// the new text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WordChanges {
    /// Bytes of the old text that are gone.
    pub old: Vec<Range<usize>>,
    /// Bytes of the new text that were not there.
    pub new: Vec<Range<usize>>,
}

/// Finds the words that differ within each of `changes`. A change that has
/// lines on one side only, is very large, or keeps too little of its text
/// gets no marks: there the whole lines tell enough.
pub fn word_changes(old: &str, new: &str, changes: &[LineChange]) -> WordChanges {
    let (old_starts, new_starts) = (line_starts(old), line_starts(new));
    let mut words = WordChanges::default();
    for change in changes {
        let before = bytes_of(&old_starts, &change.old);
        let after = bytes_of(&new_starts, &change.new);
        if before.is_empty() || after.is_empty() || before.len() + after.len() > MAX_WORD_DIFF_BYTES
        {
            continue;
        }
        let (old_text, new_text) = (&old[before.clone()], &new[after.clone()]);
        let input = InternedInput::new(sources::words(old_text), sources::words(new_text));
        let mut diff = Diff::compute(Algorithm::Histogram, &input);
        diff.postprocess_no_heuristic(&input);
        let (old_offsets, new_offsets) = (word_starts(old_text), word_starts(new_text));
        let mut found = WordChanges::default();
        for hunk in diff.hunks() {
            let old =
                old_offsets[hunk.before.start as usize]..old_offsets[hunk.before.end as usize];
            let new = new_offsets[hunk.after.start as usize]..new_offsets[hunk.after.end as usize];
            add_words(&mut found.old, old, old_text);
            add_words(&mut found.new, new, new_text);
        }
        let marked = |ranges: &[Range<usize>]| ranges.iter().map(Range::len).sum::<usize>();
        // Two unrelated texts share a few words by chance.
        if marked(&found.old) * 4 > old_text.len() * 3
            && marked(&found.new) * 4 > new_text.len() * 3
        {
            continue;
        }
        let shifted = |range: Range<usize>, by: usize| range.start + by..range.end + by;
        words.old.extend(
            found
                .old
                .into_iter()
                .map(|range| shifted(range, before.start)),
        );
        words.new.extend(
            found
                .new
                .into_iter()
                .map(|range| shifted(range, after.start)),
        );
    }
    words
}

fn word_starts(text: &str) -> Vec<usize> {
    let mut at = 0;
    std::iter::once(0)
        .chain(sources::words(text).map(|word| {
            at += word.len();
            at
        }))
        .collect()
}

/// Adds a changed range, joining it with the one before when only a few
/// characters that are not part of a word lie between them.
fn add_words(ranges: &mut Vec<Range<usize>>, range: Range<usize>, text: &str) {
    // The line break at the end of a changed line is not a word.
    let trimmed = text[range.clone()].trim_end_matches(['\n', '\r']).len();
    let range = range.start..range.start + trimmed;
    if range.is_empty() {
        return;
    }
    if let Some(last) = ranges.last_mut() {
        let between = &text[last.end..range.start];
        if between.len() <= 2 && !between.contains(|c: char| c.is_alphanumeric() || c == '\n') {
            last.end = range.end;
            return;
        }
    }
    ranges.push(range);
}

/// Which part of a file a row or a run of rows shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// `lines` lines that both texts have, from `old` and from `new`.
    Same {
        /// First line in the old text.
        old: usize,
        /// First line in the new text.
        new: usize,
        /// How many lines there are.
        lines: usize,
    },
    /// Unchanged lines that are hidden. One row stands for them.
    Hidden {
        /// First hidden line in the old text.
        old: usize,
        /// First hidden line in the new text.
        new: usize,
        /// How many lines are hidden.
        lines: usize,
    },
    /// A change, by its position among the changes of the layout.
    Change(usize),
}

/// A block and the rows it takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlacedBlock {
    /// The first row.
    pub row: usize,
    /// How many rows there are.
    pub rows: usize,
    /// What they show.
    pub block: Block,
}

/// How the two texts share the rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sides {
    /// The old text on the left of the new one. A change takes as many rows as
    /// its longer side.
    #[default]
    Split,
    /// The new text only, with the old lines of a change above its new ones.
    Unified,
}

/// Blank rows beside a line of an editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlankRows {
    /// The line they stand beside.
    pub line: usize,
    /// Whether they are above it, not below.
    pub above: bool,
    /// How many there are.
    pub rows: usize,
}

/// The lines that an editor leaves out: those after `first` and before `last`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HiddenLines {
    /// The line before the hidden ones.
    pub first: usize,
    /// The line after them.
    pub last: usize,
}

/// What one editor has to do for its lines to stand on the rows of a layout.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SideLayout {
    /// Blank rows, in line order.
    pub blanks: Vec<BlankRows>,
    /// Folded lines, in line order.
    pub hidden: Vec<HiddenLines>,
    /// Rows of the editor before the first row of the layout. An editor cannot
    /// fold its first line, so it is scrolled out of view.
    pub skipped: usize,
}

/// The unchanged lines that are hidden, as lines of the old text. Lines leave
/// this set when something makes them visible and do not come back by
/// themselves, so nothing disappears while the user works on the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HiddenSet(Vec<Range<usize>>);

impl Default for HiddenSet {
    /// Hides every unchanged line that is not near a change.
    fn default() -> Self {
        let every_line = 0..usize::MAX;
        Self(Vec::from([every_line]))
    }
}

impl HiddenSet {
    /// Hides nothing.
    pub fn none() -> Self {
        Self(Vec::new())
    }

    /// Makes `lines` of the old text visible.
    pub fn show(&mut self, lines: Range<usize>) {
        if lines.is_empty() {
            return;
        }
        self.0 = (self.0.iter())
            .flat_map(|hidden| {
                [
                    hidden.start..hidden.end.min(lines.start),
                    hidden.start.max(lines.end)..hidden.end,
                ]
            })
            .filter(|part| !part.is_empty())
            .collect();
    }

    /// The parts of `lines` that are hidden.
    fn within(&self, lines: Range<usize>) -> impl Iterator<Item = Range<usize>> + '_ {
        (self.0.iter())
            .map(move |hidden| hidden.start.max(lines.start)..hidden.end.min(lines.end))
            .filter(|part| part.start < part.end)
    }
}

/// Both texts of a file on common rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeLayout {
    /// The changes, in order.
    pub changes: Vec<LineChange>,
    /// Every row, from the first to the last.
    pub blocks: Vec<PlacedBlock>,
    /// How the texts share the rows.
    pub sides: Sides,
    old_lines: usize,
    new_lines: usize,
}

impl ChangeLayout {
    /// Places two texts of `old_lines` and `new_lines` lines that differ in
    /// `changes`. `hidden` says which unchanged lines may be left out; the
    /// lines that turn out to be visible are removed from it.
    pub fn new(
        changes: Vec<LineChange>,
        (old_lines, new_lines): (usize, usize),
        hidden: &mut HiddenSet,
        sides: Sides,
    ) -> Self {
        let mut layout = Self {
            changes: Vec::new(),
            blocks: Vec::new(),
            sides,
            old_lines,
            new_lines,
        };
        let mut still_hidden = Vec::new();
        let (mut old, mut new) = (0, 0);
        for (index, change) in changes.iter().enumerate() {
            let same = change.old.start - old;
            layout.place_same(old, new, same, (index > 0, true), hidden, &mut still_hidden);
            let rows = match sides {
                Sides::Split => change.old.len().max(change.new.len()),
                Sides::Unified => change.old.len() + change.new.len(),
            };
            layout.place(rows, Block::Change(index));
            (old, new) = (change.old.end, change.new.end);
        }
        // Only one of the texts has an empty last line when the other lacks
        // the final line break.
        let (old_rest, new_rest) = (old_lines - old, new_lines - new);
        let same = old_rest.min(new_rest);
        let before = !changes.is_empty();
        layout.place_same(old, new, same, (before, false), hidden, &mut still_hidden);
        let uneven = match sides {
            Sides::Split => old_rest.max(new_rest) - same,
            Sides::Unified => new_rest - same,
        };
        if uneven > 0 {
            layout.place(
                uneven,
                Block::Same {
                    old: old + same,
                    new: new + same,
                    lines: uneven,
                },
            );
        }
        layout.changes = changes;
        hidden.0 = still_hidden;
        layout
    }

    fn place(&mut self, rows: usize, block: Block) {
        self.blocks.push(PlacedBlock {
            row: self.rows(),
            rows,
            block,
        });
    }

    /// Places a run of `lines` unchanged lines. Those near a change before or
    /// after the run stay visible, as `near` tells.
    fn place_same(
        &mut self,
        old: usize,
        new: usize,
        lines: usize,
        near: (bool, bool),
        hidden: &HiddenSet,
        still_hidden: &mut Vec<Range<usize>>,
    ) {
        let context = |near: bool| if near { CONTEXT_LINES } else { 0 };
        let far = old + context(near.0)..(old + lines).saturating_sub(context(near.1));
        let mut at = old;
        let shift = |line: usize| line - old + new;
        let far = if far.start < far.end { far } else { old..old };
        for part in hidden.within(far) {
            if part.len() < MIN_HIDDEN_LINES {
                continue;
            }
            if part.start > at {
                let block = Block::Same {
                    old: at,
                    new: shift(at),
                    lines: part.start - at,
                };
                self.place(part.start - at, block);
            }
            let block = Block::Hidden {
                old: part.start,
                new: shift(part.start),
                lines: part.len(),
            };
            self.place(1, block);
            at = part.end;
            still_hidden.push(part);
        }
        let rest = old + lines - at;
        if rest > 0 {
            let block = Block::Same {
                old: at,
                new: shift(at),
                lines: rest,
            };
            self.place(rest, block);
        }
    }

    /// How many rows there are.
    pub fn rows(&self) -> usize {
        self.blocks.last().map_or(0, |last| last.row + last.rows)
    }

    /// The rows of the change at `index`.
    pub fn change_rows(&self, index: usize) -> Option<Range<usize>> {
        (self.blocks.iter())
            .find(|placed| placed.block == Block::Change(index))
            .map(|placed| placed.row..placed.row + placed.rows)
    }

    /// What the editor of the old text has to do. Nothing else shows that text
    /// in a unified layout.
    pub fn old_side(&self) -> SideLayout {
        self.side(self.old_lines, |block| match *block {
            Block::Same { old, lines, .. } | Block::Hidden { old, lines, .. } => old..old + lines,
            Block::Change(index) => self.changes[index].old.clone(),
        })
    }

    /// What the editor of the new text has to do.
    pub fn new_side(&self) -> SideLayout {
        self.side(self.new_lines, |block| match *block {
            Block::Same { new, lines, .. } | Block::Hidden { new, lines, .. } => new..new + lines,
            Block::Change(index) => self.changes[index].new.clone(),
        })
    }

    fn side(&self, count: usize, lines: impl Fn(&Block) -> Range<usize>) -> SideLayout {
        let mut side = SideLayout::default();
        for placed in &self.blocks {
            let lines = lines(&placed.block);
            let lines = lines.start.min(count)..lines.end.min(count);
            match placed.block {
                Block::Hidden { .. } => {
                    // The editor keeps the lines around a fold, so at either end of
                    // the text one of the hidden lines is left; it is out of view.
                    let first = lines.start.saturating_sub(1);
                    let last = lines.end.min(count - 1);
                    if last > first + 1 {
                        side.hidden.push(HiddenLines { first, last });
                    }
                    if lines.start == 0 {
                        side.skipped = 1;
                    }
                    side.blanks.push(BlankRows {
                        line: first,
                        above: false,
                        rows: 1,
                    });
                }
                Block::Same { .. } | Block::Change(_) => {
                    let missing = placed.rows - lines.len();
                    if missing == 0 {
                        continue;
                    }
                    let unified = self.sides == Sides::Unified;
                    // Old lines stand above the new ones they belong to.
                    let blank = if unified && lines.start < count {
                        BlankRows {
                            line: lines.start,
                            above: true,
                            rows: missing,
                        }
                    } else if lines.end == 0 {
                        BlankRows {
                            line: 0,
                            above: true,
                            rows: missing,
                        }
                    } else {
                        BlankRows {
                            line: lines.end - 1,
                            above: false,
                            rows: missing,
                        }
                    };
                    side.blanks.push(blank);
                }
            }
        }
        side
    }

    /// The row that shows `line` of the new text, and whether it is hidden; the
    /// row of a hidden line is the one that stands for it.
    pub fn row_of_new(&self, line: usize) -> (usize, bool) {
        // New lines come after the old ones of a unified change.
        let below = self.sides == Sides::Unified;
        self.row_of(line, below, |block| match *block {
            Block::Same { new, lines, .. } | Block::Hidden { new, lines, .. } => new..new + lines,
            Block::Change(index) => self.changes[index].new.clone(),
        })
    }

    /// The row that shows `line` of the old text, and whether it is hidden.
    pub fn row_of_old(&self, line: usize) -> (usize, bool) {
        self.row_of(line, false, |block| match *block {
            Block::Same { old, lines, .. } | Block::Hidden { old, lines, .. } => old..old + lines,
            Block::Change(index) => self.changes[index].old.clone(),
        })
    }

    /// The row of `line`, which is one of the lines that `lines` gives for a
    /// block. They are at the end of the rows of a change when `below`.
    fn row_of(
        &self,
        line: usize,
        below: bool,
        lines: impl Fn(&Block) -> Range<usize>,
    ) -> (usize, bool) {
        let mut shown = (0, false);
        for placed in &self.blocks {
            let lines = lines(&placed.block);
            if lines.start > line {
                break;
            }
            if !lines.contains(&line) {
                continue;
            }
            let hidden = matches!(placed.block, Block::Hidden { .. });
            let first = match placed.block {
                Block::Change(_) if below => placed.row + placed.rows - lines.len(),
                _ => placed.row,
            };
            shown = if hidden {
                (placed.row, true)
            } else {
                (first + line - lines.start, false)
            };
        }
        shown
    }

    /// The line of the old text at `row`, or the last one before it when only
    /// the new text has a line there.
    pub fn old_line_at(&self, row: usize) -> Option<usize> {
        let placed = (self.blocks.iter()).rfind(|placed| placed.row <= row)?;
        let at = row - placed.row;
        match placed.block {
            Block::Same { old, .. } => Some(old + at),
            Block::Hidden { old, .. } => Some(old),
            Block::Change(index) => {
                let old = &self.changes[index].old;
                Some((old.start + at).min(old.end.checked_sub(1)?))
            }
        }
    }

    /// The change that `line` of the new text belongs to: one that contains it,
    /// or one that only removed lines right before or after it.
    pub fn change_at_new(&self, line: usize) -> Option<usize> {
        (self.changes.iter())
            .position(|change| change.new.contains(&line))
            .or_else(|| {
                (self.changes.iter()).position(|change| {
                    change.new.is_empty()
                        && (change.new.start == line || change.new.start == line + 1)
                })
            })
    }

    /// Lines added and lines removed.
    pub fn counts(&self) -> (usize, usize) {
        (self.changes.iter()).fold((0, 0), |(added, removed), change| {
            (added + change.new.len(), removed + change.old.len())
        })
    }
}

/// How much of a change is checked: in the index, or reviewed by the user.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Staged {
    /// None of it.
    #[default]
    No,
    /// Some of it, or something else in its place.
    Partly,
    /// All of it.
    Yes,
}

/// Whether two runs of lines share a line or meet where one of them is empty.
fn touches(a: &Range<usize>, b: &Range<usize>) -> bool {
    if a.is_empty() || b.is_empty() {
        a.start <= b.end && b.start <= a.end
    } else {
        a.start < b.end && b.start < a.end
    }
}

/// How much of `change`, which leads from the old to the working text, is
/// checked. `done` are the changes from the old text to the one with all that
/// is checked, and `left` those from there to the working text.
pub fn staged(change: &LineChange, done: &[LineChange], left: &[LineChange]) -> Staged {
    let left = left.iter().any(|other| touches(&other.new, &change.new));
    let done = done.iter().any(|other| touches(&other.old, &change.old));
    match (done, left) {
        (true, false) => Staged::Yes,
        (true, true) => Staged::Partly,
        (false, _) => Staged::No,
    }
}

/// Moves changes from `new` into `old` and returns the text that results.
///
/// `lines` chooses among the lines of `new`: of each change it touches, the
/// [part](LineChange::part) with these lines is taken. An empty `lines` takes
/// the changes that only removed lines there. Returns `None` when it touches
/// no change.
pub fn take_changes(old: &str, new: &str, lines: &Range<usize>) -> Option<String> {
    let (old_starts, new_starts) = (line_starts(old), line_starts(new));
    let mut text = String::with_capacity(old.len().max(new.len()));
    let mut at = 0;
    let mut taken = false;
    for change in line_changes(old, new) {
        if !change.touches(lines) {
            continue;
        }
        let part = change.part(lines);
        let replaced = bytes_of(&old_starts, &part.old);
        let picked = &new[bytes_of(&new_starts, &part.new)];
        text.push_str(&old[at..replaced.start]);
        // The old text may end without a line break.
        if !picked.is_empty() && !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(picked);
        at = replaced.end;
        taken = true;
    }
    text.push_str(&old[at..]);
    taken.then_some(text)
}

/// One edit that undoes `changes`, which are in order: the bytes of `new` to
/// replace, and the text to put there. `None` without changes.
pub fn undo_changes(
    old: &str,
    new: &str,
    changes: &[LineChange],
) -> Option<(Range<usize>, String)> {
    let (old_starts, new_starts) = (line_starts(old), line_starts(new));
    let start = bytes_of(&new_starts, &changes.first()?.new).start;
    let mut at = start;
    let mut text = String::new();
    for change in changes {
        let replaced = bytes_of(&new_starts, &change.new);
        let restored = &old[bytes_of(&old_starts, &change.old)];
        text.push_str(&new[at..replaced.start]);
        at = replaced.end;
        if restored.is_empty() {
            continue;
        }
        // Only the end of a text can lack a line break.
        let before = if text.is_empty() {
            &new[..start]
        } else {
            &text
        };
        if !before.is_empty() && !before.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(restored);
        if !restored.ends_with('\n') && replaced.end < new.len() {
            text.push('\n');
        }
    }
    Some((start..at, text))
}
