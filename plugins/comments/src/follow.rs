//! Keeping comments on their lines while the text changes.
//!
//! Two versions of a document are compared, so it does not matter how the
//! text changed: by typing, undo, a refactoring or a reload from disk. A
//! comment whose lines were deleted comes back with them, for example when the
//! deletion is undone or when the cut lines are pasted elsewhere.

use std::{cell::OnceCell, ops::Range};

use retrowork_platform::changes::{LineChange, line_changes};
use ropey::{LineType, Rope};

use crate::anchor::{Anchor, CONTEXT, Source};

/// Where the lines of a comment are in a text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// On these rows, counted from zero. There is at least one.
    At(Range<usize>),
    /// Not in the text.
    Gone {
        /// What to look for in text that is added.
        lines: Anchor,
        /// Whether they were deleted from the text while it was open.
        deleted: bool,
    },
}

impl Place {
    pub(crate) fn rows(&self) -> Option<&Range<usize>> {
        match self {
            Self::At(rows) => Some(rows),
            Self::Gone { .. } => None,
        }
    }
}

/// Moves `places` from the text `old` to the text `new`.
pub(crate) fn follow<'a>(old: &Rope, new: &Rope, places: impl Iterator<Item = &'a mut Place>) {
    let Some(edit) = Edit::between(old, new) else {
        return;
    };
    let mut replaced = Vec::new();
    for place in places {
        match place {
            Place::Gone { lines, .. } => {
                if let Some(rows) = edit.restored(lines) {
                    *place = Place::At(rows);
                }
            }
            Place::At(rows) => match edit.moved(rows) {
                Ok(moved) => *rows = moved,
                Err(rest) => replaced.push((place, rest)),
            },
        }
    }
    if replaced.is_empty() {
        return;
    }
    let text = old.to_string();
    let source = Source::new(&text);
    for (place, rest) in replaced {
        let Place::At(rows) = place else { continue };
        let lines = source.anchor(rows.clone());
        *place = match edit.restored(&lines) {
            Some(rows) => Place::At(rows),
            None if rest.is_empty() => Place::Gone {
                lines,
                deleted: true,
            },
            None => Place::At(rest),
        };
    }
}

/// What differs between two versions of a text.
struct Edit<'a> {
    old: &'a Rope,
    new: &'a Rope,
    /// The rows of each version from the first to the last difference. Both
    /// start at the same row.
    old_rows: Range<usize>,
    new_rows: Range<usize>,
    /// The differences in these rows, looked for once a comment is there.
    changes: OnceCell<Vec<LineChange>>,
}

impl<'a> Edit<'a> {
    fn between(old: &'a Rope, new: &'a Rope) -> Option<Self> {
        let start = equal_bytes(old.chunks(), new.chunks(), Side::Start);
        if start == old.len() && start == new.len() {
            return None;
        }
        let backwards = |text: &'a Rope| text.chunks_at(text.len()).0.reversed();
        let end = equal_bytes(backwards(old), backwards(new), Side::End)
            .min(old.len().min(new.len()) - start);
        let first = row_at(old, old.floor_char_boundary(start));
        let rows = |text: &Rope| {
            let last = text.ceil_char_boundary(text.len() - end);
            first..row_at(text, last) + 1
        };
        Some(Self {
            old_rows: rows(old),
            new_rows: rows(new),
            old,
            new,
            changes: OnceCell::new(),
        })
    }

    fn changes(&self) -> &[LineChange] {
        self.changes.get_or_init(|| {
            let first = self.old_rows.start;
            let below = |rows: Range<usize>| rows.start + first..rows.end + first;
            // Every line ends alike, or the last one would differ from its equals.
            let old = rows_text(self.old, &self.old_rows) + "\n";
            let new = rows_text(self.new, &self.new_rows) + "\n";
            (line_changes(&old, &new).into_iter())
                .map(|change| LineChange {
                    old: below(change.old),
                    new: below(change.new),
                })
                .collect()
        })
    }

    /// The new number of a row, or the change that replaced it.
    fn row(&self, row: usize) -> Result<usize, &LineChange> {
        if row < self.old_rows.start {
            return Ok(row);
        }
        if row >= self.old_rows.end {
            return Ok(row - self.old_rows.end + self.new_rows.end);
        }
        let changes = self.changes();
        let next = changes.partition_point(|change| change.old.end <= row);
        match changes.get(next) {
            Some(change) if change.old.contains(&row) => Err(change),
            _ => Ok(match next.checked_sub(1) {
                Some(last) => row - changes[last].old.end + changes[last].new.end,
                None => row,
            }),
        }
    }

    /// Where `rows` are now. When every one of them was replaced by another
    /// number of rows, fails with the part of those that is in their place.
    fn moved(&self, rows: &Range<usize>) -> Result<Range<usize>, Range<usize>> {
        let end_within = |change: &LineChange| {
            if rows.end >= change.old.end {
                change.new.end
            } else {
                (change.new.start + rows.end - change.old.start).min(change.new.end)
            }
        };
        let (first, last) = (self.row(rows.start), self.row(rows.end - 1));
        if let (Err(change), Err(other)) = (&first, &last)
            && change.old == other.old
        {
            let end = end_within(change);
            let start = (change.new.start + rows.start - change.old.start)
                .min(end.saturating_sub(1))
                .max(change.new.start);
            return if change.old.len() == change.new.len() {
                Ok(start..end)
            } else {
                Err(start..end)
            };
        }
        let start = match first {
            Ok(first) => first,
            Err(change) if rows.start == change.old.start => change.new.start,
            // The rows that stand level with the end of the change.
            Err(change) => (change.new.end)
                .saturating_sub(change.old.end - rows.start)
                .max(change.new.start),
        };
        let end = last.map_or_else(end_within, |last| last + 1);
        Ok(start..end)
    }

    /// Where the edit added the lines of `anchor`, unchanged.
    fn restored(&self, anchor: &Anchor) -> Option<Range<usize>> {
        let count = anchor.code.len();
        let around = count + CONTEXT;
        let rows = self.new_rows.start.saturating_sub(around)
            ..(self.new_rows.end + around).min(self.new.len_lines(LineType::LF));
        let text = rows_text(self.new, &rows);
        let start = rows.start + Source::new(&text).find_unchanged(anchor)?;
        let found = start..start + count;
        (found.start < self.new_rows.end && found.end > self.new_rows.start).then_some(found)
    }
}

/// The text of `rows`, without the line break after the last one.
fn rows_text(text: &Rope, rows: &Range<usize>) -> String {
    let start = text.line_to_byte_idx(rows.start, LineType::LF);
    let end = text.line_to_byte_idx(rows.end, LineType::LF);
    let mut rows = text.slice(start..end).to_string();
    if rows.ends_with('\n') {
        rows.pop();
    }
    rows
}

fn row_at(text: &Rope, byte: usize) -> usize {
    text.byte_to_line_idx(byte, LineType::LF)
}

/// Which end of two texts is compared.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Start,
    End,
}

/// How many bytes two texts have in common at one side. Their chunks come in
/// order from that side.
fn equal_bytes<'a>(
    mut a: impl Iterator<Item = &'a str>,
    mut b: impl Iterator<Item = &'a str>,
    side: Side,
) -> usize {
    let (mut left, mut right): (&[u8], &[u8]) = (&[], &[]);
    let mut equal = 0;
    loop {
        for (rest, chunks) in [
            (&mut left, &mut a as &mut dyn Iterator<Item = &'a str>),
            (&mut right, &mut b),
        ] {
            if rest.is_empty() {
                let Some(chunk) = chunks.next() else {
                    return equal;
                };
                *rest = chunk.as_bytes();
            }
        }
        let length = left.len().min(right.len());
        let take = |bytes: &mut &'a [u8]| {
            let (head, tail) = match side {
                Side::Start => bytes.split_at(length),
                Side::End => {
                    let (tail, head) = bytes.split_at(bytes.len() - length);
                    (head, tail)
                }
            };
            *bytes = tail;
            head
        };
        let (head, other) = (take(&mut left), take(&mut right));
        if head != other {
            let pairs = head.iter().zip(other);
            return equal
                + match side {
                    Side::Start => pairs.take_while(|(a, b)| a == b).count(),
                    Side::End => pairs.rev().take_while(|(a, b)| a == b).count(),
                };
        }
        equal += length;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "\
fn first() {
    let answer = compute_the_answer();
    report(answer);
}

fn second() {
    let question = remember_the_question();
    repeat(question);
}
";

    /// Moves the comment on `rows` of [`TEXT`] through versions of the text.
    fn through<const N: usize>(rows: Range<usize>, versions: [&str; N]) -> [Place; N] {
        let mut place = Place::At(rows);
        let mut old = Rope::from_str(TEXT);
        versions.map(|text| {
            let new = Rope::from_str(text);
            follow(&old, &new, std::iter::once(&mut place));
            old = new;
            place.clone()
        })
    }

    #[test]
    fn edits_elsewhere_move_a_comment_with_its_lines() {
        let above = TEXT.replace("fn second", "/// Asks.\nfn second");
        let both = above.replace("fn first() {\n", "");
        let below = both.replace("repeat(question);", "repeat(question);\n    wait();");
        assert_eq!(
            through(6..7, [&above, &both, &below]),
            [7..8, 6..7, 6..7].map(Place::At)
        );
    }

    #[test]
    fn a_comment_grows_and_shrinks_with_its_lines() {
        let inside = TEXT.replace("report(answer);", "report(answer);\n    log(answer);");
        let shorter = inside.replace("    let answer = compute_the_answer();\n", "");
        let split = shorter.replace("report(answer);", "report(\n        answer,\n    );");
        assert_eq!(
            through(0..4, [&inside, &shorter, &split]),
            [0..5, 0..4, 0..6].map(Place::At)
        );
        // Lines added right above or below are not a part of the comment.
        let around = TEXT.replace(
            "    report(answer);\n",
            "    prepare();\n    report(answer);\n    finish();\n",
        );
        assert_eq!(through(2..3, [&around]), [Place::At(3..4)]);
    }

    #[test]
    fn typing_in_a_commented_line_keeps_the_comment() {
        let typed = TEXT.replace("report(answer)", "report(answer, now)");
        let cut = typed.replace(
            "    report(answer, now);\n",
            "    report(\n        answer, now);\n",
        );
        let rewritten = cut.replace("    report(\n        answer, now);\n", "    x\n");
        assert_eq!(
            through(2..3, [&typed, &cut, &rewritten]),
            [2..3, 2..4, 2..3].map(Place::At)
        );
    }

    #[test]
    fn a_comment_returns_with_deleted_lines() {
        let line = "    let question = remember_the_question();\n";
        let without = TEXT.replace(line, "");
        let edited = without.replace("fn first() {", "fn first() {\n    start();");
        let pasted = edited.replace("fn first() {\n", &format!("fn first() {{\n{line}"));
        let [deleted, still, moved] = through(6..7, [&without, &edited, &pasted]);
        assert!(
            matches!(&deleted, Place::Gone { lines, deleted: true } if lines.code == [line.trim_end()])
        );
        assert_eq!(still, deleted);
        assert_eq!(moved, Place::At(1..2));
        assert_eq!(through(6..7, [&without, TEXT])[1], Place::At(6..7));
        // A short line is only recognized among the lines it was between.
        let open = TEXT.replacen("}\n", "", 1);
        let elsewhere = format!("{open}}}\n");
        let [_, elsewhere, back] = through(3..4, [&open, &elsewhere, TEXT]);
        assert!(matches!(elsewhere, Place::Gone { .. }));
        assert_eq!(back, Place::At(3..4));
    }

    #[test]
    fn a_comment_follows_lines_that_trade_places() {
        let (first, second) = TEXT.split_once("\n\n").unwrap();
        let swapped = format!("{second}\n{first}\n");
        assert_eq!(through(1..3, [&swapped]), [Place::At(6..8)]);
        assert_eq!(through(6..8, [&swapped]), [Place::At(1..3)]);
    }

    #[test]
    fn differences_inside_a_character_are_whole_lines() {
        let mut place = Place::At(1..2);
        // The two letters share their first byte, the two signs their last.
        for (old, new) in [
            ("a\n\u{e9}\nb", "a\n\u{e8}\nb"),
            ("a\n\u{e9}\nb", "a\n\u{129}\nb"),
        ] {
            let (old, new) = (Rope::from_str(old), Rope::from_str(new));
            follow(&old, &new, std::iter::once(&mut place));
            assert_eq!(place, Place::At(1..2));
        }
    }
}
