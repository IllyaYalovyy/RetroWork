//! Where the rows of a text are after it changed.

use std::{cell::OnceCell, ops::Range};

use ropey::{LineType, Rope};

use super::{LineChange, line_changes};

/// How the rows of a text moved when it became another one. It does not matter
/// how the text changed: by typing, undo, a refactoring or a reload from disk.
/// Rows count from zero.
pub struct MovedRows<'a> {
    old: &'a Rope,
    new: &'a Rope,
    /// The rows of each version from the first to the last difference. Both
    /// start at the same row.
    old_rows: Range<usize>,
    new_rows: Range<usize>,
    /// The differences in these rows, looked for once a row in them is asked for.
    changes: OnceCell<Vec<LineChange>>,
}

impl<'a> MovedRows<'a> {
    /// Compares two versions of a text. Returns `None` if they are the same.
    pub fn between(old: &'a Rope, new: &'a Rope) -> Option<Self> {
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

    /// The rows of the new text from the first to the last difference.
    pub fn changed(&self) -> &Range<usize> {
        &self.new_rows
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
    pub fn row(&self, row: usize) -> Result<usize, &LineChange> {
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

    /// Where `rows` are now, which must be at least one. When every one of them
    /// was replaced by another number of rows, fails with the part of those that
    /// is in their place.
    pub fn moved(&self, rows: &Range<usize>) -> Result<Range<usize>, Range<usize>> {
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
}

/// The text of `rows`, without the line break after the last one.
pub fn rows_text(text: &Rope, rows: &Range<usize>) -> String {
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
