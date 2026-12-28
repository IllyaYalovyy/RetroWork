//! The changed lines between two texts, and how two editors show them.
//!
//! [`line_changes`] finds the runs of lines that differ, as Git does, and
//! [`Whitespace::line_changes`] can leave out those that only got other white space.
//! [`ChangeLayout`] places both texts on common rows, so that lines which
//! belong together stay level, and stands one row in for each long run of
//! unchanged lines. [`take_changes`] moves chosen changes from one text into
//! another, which is what staging and unstaging a part of a file come down to,
//! and [`undo_changes`] tells the edit that undoes some. [`Reviewed`] tells
//! which changes the user has seen, although the texts went on changing, and
//! [`without_older`] tells what is left of a change that was made long ago.
//! [`moves`] finds the code that changes only took to another place, and
//! [`MovedRows`] tells where the rows of a text are after it changed. [`TextChange`]
//! makes one version of a text the next one, for a program that has the first one.
//! [`conflicts()`] finds what a merge could not decide, [`settle`] decides it, and
//! [`compare_merged`] tells what changed in a text that has such places.
//!
//! Lines are counted from zero, as an editor shows them: a text that ends with
//! a line break has an empty last line.

mod conflicts;
mod heads;
mod moved;
mod older;
mod repeated;
mod reviewed;
mod rows;
mod text_change;

use std::{
    hash::{Hash, Hasher},
    ops::Range,
};

use gix_imara_diff::{Algorithm, Diff, InternedInput, sources};
use ropey::RopeSlice;
use serde::{Deserialize, Serialize};

pub use conflicts::{Conflict, Merged, Version, combine, compare_merged, conflicts, settle};
pub use heads::{Head, beside, heads, heads_at};
pub use moved::{ChangedText, Move, MovedLine, edited_words, moves};
pub use older::without_older;
pub use repeated::{Edit, edits};
pub use reviewed::Reviewed;
pub use rows::{MovedRows, rows_text};
pub use text_change::TextChange;

/// Unchanged lines that stay visible on each side of a change.
pub const CONTEXT_LINES: usize = 3;

/// The fewest unchanged lines worth hiding behind a row of their own.
const MIN_HIDDEN_LINES: usize = 4;

/// The most text in which the changed words of one change are looked for.
const MAX_WORD_DIFF_BYTES: usize = 32 * 1024;

/// One run of changed lines. The lines `new` took the place of the lines
/// `old`; either may be empty.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    changes_in(&InternedInput::new(
        sources::lines(old),
        sources::lines(new),
    ))
}

/// Whether two lines differ that only have other white space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Whitespace {
    /// They do.
    #[default]
    Compared,
    /// They do not. A blank line that came or went is a change all the same.
    Ignored,
}

impl Whitespace {
    /// Finds the runs of lines that differ between two texts, like
    /// [`line_changes`].
    pub fn line_changes(self, old: &str, new: &str) -> Vec<LineChange> {
        if self == Self::Compared {
            return line_changes(old, new);
        }
        let mut input = InternedInput::default();
        input.update_before(sources::lines(old).map(Unspaced));
        input.update_after(sources::lines(new).map(Unspaced));
        changes_in(&input)
    }
}

/// A line that equals each one with the same characters apart from white space.
#[derive(Default)]
struct Unspaced<'a>(&'a str);

impl Unspaced<'_> {
    fn characters(&self) -> impl Iterator<Item = char> {
        (self.0.chars()).filter(|character| !character.is_whitespace())
    }
}

impl PartialEq for Unspaced<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.characters().eq(other.characters())
    }
}

impl Eq for Unspaced<'_> {}

impl Hash for Unspaced<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.characters()
            .for_each(|character| character.hash(state));
    }
}

impl AsRef<[u8]> for Unspaced<'_> {
    fn as_ref(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

fn changes_in<T: AsRef<[u8]>>(input: &InternedInput<T>) -> Vec<LineChange> {
    let mut diff = Diff::compute(Algorithm::Histogram, input);
    diff.postprocess_lines(input);
    diff.hunks()
        .map(|hunk| LineChange {
            old: hunk.before.start as usize..hunk.before.end as usize,
            new: hunk.after.start as usize..hunk.after.end as usize,
        })
        .collect()
}

/// Where `line` of the old text is in the new one, or the change it is in.
fn follow(changes: &[LineChange], line: usize) -> Result<usize, &LineChange> {
    let above = changes.partition_point(|change| change.old.end <= line);
    match changes.get(above).filter(|next| next.old.start <= line) {
        Some(change) => Err(change),
        None => Ok(match above.checked_sub(1).map(|last| &changes[last]) {
            Some(change) => change.new.end + line - change.old.end,
            None => line,
        }),
    }
}

/// Follows `line` of the old text to the new one, unless it changed or is gone.
pub fn unchanged_line(changes: &[LineChange], line: usize) -> Option<usize> {
    follow(changes, line).ok()
}

/// Follows `line` of the old text to the new one. A changed line leads to the
/// one level with it, and a line that is gone to `None`.
pub fn line_after(changes: &[LineChange], line: usize) -> Option<usize> {
    follow(changes, line).map_or_else(
        |change| {
            let level = change.new.start + line - change.old.start;
            (!change.new.is_empty()).then(|| level.min(change.new.end - 1))
        },
        Some,
    )
}

/// How many bytes `old` and `new` share at the start, and then at the end.
pub fn shared_ends(old: RopeSlice<'_>, new: RopeSlice<'_>) -> (usize, usize) {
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
    /// Lines that are hidden. One row stands for them.
    Hidden {
        /// The hidden lines of the old text.
        old: Range<usize>,
        /// The hidden lines of the new text.
        new: Range<usize>,
        /// The changes among them, by their positions. The lines are the same
        /// in both texts apart from these.
        changes: Range<usize>,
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

/// The lines that are hidden if nothing needs them, as lines of the old text.
/// Lines leave this set when something makes them visible and do not come back
/// by themselves, so nothing disappears while the user works on the file.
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

    /// Goes along with `changes` that the old text went through.
    pub fn follow(&mut self, changes: &[LineChange]) {
        let place = |line: usize| match line {
            usize::MAX => line,
            _ => follow(changes, line).unwrap_or_else(|change| change.new.start),
        };
        self.0 = (self.0.iter())
            .map(|hidden| place(hidden.start)..place(hidden.end))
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
    /// `changes`. `hidden` says which lines may be left out; the lines that
    /// turn out to be visible are removed from it. Those near a change stay
    /// visible, and so does a change unless `folds` accepts its position.
    pub fn new(
        changes: Vec<LineChange>,
        folds: impl Fn(usize) -> bool,
        (old_lines, new_lines): (usize, usize),
        hidden: &mut HiddenSet,
        sides: Sides,
    ) -> Self {
        let mut layout = Self {
            changes,
            blocks: Vec::new(),
            sides,
            old_lines,
            new_lines,
        };
        let count = layout.changes.len();
        let mut folded: Vec<_> = (0..count).map(folds).collect();
        let mut parts = layout.hidden_parts(&folded, hidden);
        // A change that is not hidden as a whole needs lines around it, which
        // can uncover the next one.
        loop {
            let mut uncovered = false;
            for (index, folded) in folded.iter_mut().enumerate().filter(|(_, folded)| **folded) {
                let old = &layout.changes[index].old;
                let covered = (parts.iter()).any(|part| {
                    part.start <= old.start.saturating_sub(1) && old.end < part.end.max(1)
                });
                if !covered {
                    *folded = false;
                    uncovered = true;
                }
            }
            if !uncovered {
                break;
            }
            parts = layout.hidden_parts(&folded, hidden);
        }

        let (mut old, mut new) = (0, 0);
        let mut next = 0;
        for part in &parts {
            while next < count && layout.changes[next].old.start < part.start {
                layout.place_change(&mut old, &mut new, next);
                next += 1;
            }
            layout.place_same(&mut old, &mut new, part.start);
            let first = next;
            while next < count && layout.changes[next].old.end < part.end {
                next += 1;
            }
            let (from, to) = (new, layout.new_line(part.end, next));
            let block = Block::Hidden {
                old: part.clone(),
                new: from..to,
                changes: first..next,
            };
            layout.place(1, block);
            (old, new) = (part.end, to);
        }
        for index in next..count {
            layout.place_change(&mut old, &mut new, index);
        }
        // Only one of the texts has an empty last line when the other lacks
        // the final line break.
        let (old_rest, new_rest) = (old_lines - old, new_lines - new);
        let level = old + old_rest.min(new_rest);
        layout.place_same(&mut old, &mut new, level);
        let uneven = match sides {
            Sides::Split => old_rest.max(new_rest) - old_rest.min(new_rest),
            Sides::Unified => new_lines - new,
        };
        if uneven > 0 {
            let lines = uneven;
            layout.place(uneven, Block::Same { old, new, lines });
        }
        hidden.0 = parts;
        layout
    }

    fn place(&mut self, rows: usize, block: Block) {
        self.blocks.push(PlacedBlock {
            row: self.rows(),
            rows,
            block,
        });
    }

    /// Places the unchanged lines from `old` and `new` up to the line `end` of
    /// the old text.
    fn place_same(&mut self, old: &mut usize, new: &mut usize, end: usize) {
        let lines = end - *old;
        if lines > 0 {
            let (first, level) = (*old, *new);
            self.place(
                lines,
                Block::Same {
                    old: first,
                    new: level,
                    lines,
                },
            );
            (*old, *new) = (end, level + lines);
        }
    }

    /// Places the change at `index` with the unchanged lines before it.
    fn place_change(&mut self, old: &mut usize, new: &mut usize, index: usize) {
        let change = self.changes[index].clone();
        self.place_same(old, new, change.old.start);
        let rows = match self.sides {
            Sides::Split => change.old.len().max(change.new.len()),
            Sides::Unified => change.old.len() + change.new.len(),
        };
        self.place(rows, Block::Change(index));
        (*old, *new) = (change.old.end, change.new.end);
    }

    /// The line of the new text level with the unchanged `line` of the old
    /// one, which has `before` changes above it.
    fn new_line(&self, line: usize, before: usize) -> usize {
        match before.checked_sub(1).map(|last| &self.changes[last]) {
            Some(change) => change.new.end + line - change.old.end,
            None => line,
        }
    }

    /// The runs of old lines that `hidden` has and that are not near a change,
    /// except for the `folded` ones.
    fn hidden_parts(&self, folded: &[bool], hidden: &HiddenSet) -> Vec<Range<usize>> {
        let mut parts = Vec::new();
        let mut from = 0;
        let mut shown = (self.changes.iter().zip(folded))
            .filter(|(_, folded)| !**folded)
            .map(|(change, _)| &change.old);
        loop {
            let next = shown.next();
            // What only one text has at its end is not hidden.
            let end = next.map_or_else(
                || self.level_end(),
                |old| old.start.saturating_sub(CONTEXT_LINES),
            );
            parts.extend(
                hidden
                    .within(from..end)
                    .filter(|part| part.len() >= MIN_HIDDEN_LINES),
            );
            match next {
                Some(old) => from = old.end + CONTEXT_LINES,
                None => return parts,
            }
        }
    }

    /// The end of the lines that both texts have after the last change, in the
    /// old text.
    fn level_end(&self) -> usize {
        let (old, new) = (self.changes.last()).map_or((0, 0), |last| (last.old.end, last.new.end));
        old + (self.old_lines - old).min(self.new_lines - new)
    }

    /// How many rows there are.
    pub fn rows(&self) -> usize {
        self.blocks.last().map_or(0, |last| last.row + last.rows)
    }

    /// The rows of the change at `index`, unless it is hidden.
    pub fn change_rows(&self, index: usize) -> Option<Range<usize>> {
        (self.blocks.iter())
            .find(|placed| placed.block == Block::Change(index))
            .map(|placed| placed.row..placed.row + placed.rows)
    }

    /// What the editor of the old text has to do. Nothing else shows that text
    /// in a unified layout.
    pub fn old_side(&self) -> SideLayout {
        self.side(self.old_lines, |block| match *block {
            Block::Same { old, lines, .. } => old..old + lines,
            Block::Hidden { ref old, .. } => old.clone(),
            Block::Change(index) => self.changes[index].old.clone(),
        })
    }

    /// What the editor of the new text has to do.
    pub fn new_side(&self) -> SideLayout {
        self.side(self.new_lines, |block| match *block {
            Block::Same { new, lines, .. } => new..new + lines,
            Block::Hidden { ref new, .. } => new.clone(),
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
            Block::Same { new, lines, .. } => new..new + lines,
            Block::Hidden { ref new, .. } => new.clone(),
            Block::Change(index) => self.changes[index].new.clone(),
        })
    }

    /// The row that shows `line` of the old text, and whether it is hidden.
    pub fn row_of_old(&self, line: usize) -> (usize, bool) {
        self.row_of(line, false, |block| match *block {
            Block::Same { old, lines, .. } => old..old + lines,
            Block::Hidden { ref old, .. } => old.clone(),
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

    /// The lines of the old text level with `lines` of the new one. A change
    /// that they touch counts as a whole, together with the lines beside it.
    pub fn old_lines(&self, lines: &Range<usize>) -> Range<usize> {
        let level = |line: usize| {
            let before = (self.changes).partition_point(|change| change.new.end <= line);
            let old = match before.checked_sub(1).map(|last| &self.changes[last]) {
                Some(change) => change.old.end + line - change.new.end,
                None => line,
            };
            (self.changes.get(before)).map_or(old, |next| old.min(next.old.start))
        };
        let level = level(lines.start)..level(lines.end);
        (self.changes.iter())
            .filter(|change| change.touches(lines))
            .fold(level, |level, LineChange { old, .. }| {
                level.start.min(old.start.saturating_sub(1))..level.end.max(old.end + 1)
            })
    }

    /// The line of the old text at `row`, or the last one before it when only
    /// the new text has a line there.
    pub fn old_line_at(&self, row: usize) -> Option<usize> {
        let placed = (self.blocks.iter()).rfind(|placed| placed.row <= row)?;
        let at = row - placed.row;
        match &placed.block {
            Block::Same { old, .. } => Some(old + at),
            Block::Hidden { old, .. } => Some(old.start),
            Block::Change(index) => {
                let old = &self.changes[*index].old;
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
/// Each of `lines` chooses among the lines of `new`: of each change it touches,
/// the [part](LineChange::part) with these lines is taken. An empty range takes
/// the changes that only removed lines there. Those that `whitespace` leaves out
/// stay in `new`. Returns `None` when no change is touched.
pub fn take_changes(
    whitespace: Whitespace,
    old: &str,
    new: &str,
    lines: &[Range<usize>],
) -> Option<String> {
    let (old_starts, new_starts) = (line_starts(old), line_starts(new));
    let mut text = String::with_capacity(old.len().max(new.len()));
    let mut at = 0;
    let mut taken = false;
    for change in whitespace.line_changes(old, new) {
        let Some(lines) = lines.iter().find(|lines| change.touches(lines)) else {
            continue;
        };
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
    // Only the end of a text can lack a line break.
    let mut add = |lines: &str| {
        let before = if text.is_empty() {
            &new[..start]
        } else {
            &text
        };
        if !lines.is_empty() && !before.is_empty() && !before.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(lines);
    };
    for change in changes {
        let replaced = bytes_of(&new_starts, &change.new);
        add(&new[at..replaced.start]);
        add(&old[bytes_of(&old_starts, &change.old)]);
        at = replaced.end;
    }
    if at < new.len() && !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    Some((start..at, text))
}
