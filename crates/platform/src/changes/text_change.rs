//! What is different between two versions of a text, in bytes.

use std::ops::Range;

use ropey::Rope;
use serde::{Deserialize, Serialize};

use crate::EditorText;

/// The part of a text for which the next version has something else. Typing changes a few
/// characters, so this is much smaller than the text where that has to travel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextChange {
    /// What is replaced in the earlier version, in bytes.
    pub replaced: Range<usize>,
    /// What the later version has instead.
    pub text: EditorText,
}

impl TextChange {
    /// The smallest single change that leads from one version to the other.
    pub fn between(before: &Rope, after: &Rope) -> Self {
        let (replaced, new) = difference(before, after);
        Self {
            replaced,
            text: EditorText(after.slice(new).into()),
        }
    }

    /// Makes the earlier version the later one. Returns false for a text that cannot be
    /// the earlier version, which stays as it is.
    pub fn apply(&self, text: &mut Rope) -> bool {
        let Range { start, end } = self.replaced;
        let fits = start <= end
            && end <= text.len()
            && text.is_char_boundary(start)
            && text.is_char_boundary(end);
        if fits {
            text.remove(start..end);
            text.insert(start, &self.text.to_string());
        }
        fits
    }
}

/// The bytes of each version from the first to the last character that differs. Both start
/// at the same byte, and both are empty when the versions are the same.
pub(super) fn difference(old: &Rope, new: &Rope) -> (Range<usize>, Range<usize>) {
    fn backwards(text: &Rope) -> impl Iterator<Item = &str> {
        text.chunks_at(text.len()).0.reversed()
    }
    let start = equal_bytes(old.chunks(), new.chunks(), Side::Start);
    let end = equal_bytes(backwards(old), backwards(new), Side::End)
        .min(old.len().min(new.len()) - start);
    // What is equal around the difference has the same boundaries in both.
    let start = old.floor_char_boundary(start);
    let range = |text: &Rope| start..text.ceil_char_boundary(text.len() - end);
    (range(old), range(new))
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

    fn change(before: &str, after: &str) -> (Range<usize>, String) {
        let [before, after] = [before, after].map(Rope::from_str);
        let change = TextChange::between(&before, &after);
        let mut text = before;
        assert!(change.apply(&mut text));
        assert_eq!(text, after);
        (change.replaced, change.text.to_string())
    }

    #[test]
    fn only_what_is_different_travels() {
        for (before, after, replaced, text) in [
            ("one two", "one two", 7..7, ""),
            ("one two", "one new two", 4..4, "new "),
            ("one new two", "one two", 4..8, ""),
            ("one two", "one 2", 4..7, "2"),
            ("", "all", 0..0, "all"),
            ("all", "", 0..3, ""),
            // The same letters before and after are counted once.
            ("aaa", "aaaa", 3..3, "a"),
            ("aaaa", "aaa", 3..4, ""),
            // These letters differ in one byte only, the last or the first.
            ("xäx", "xöx", 1..3, "ö"),
            ("x\u{151}x", "x\u{111}x", 1..3, "\u{111}"),
        ] {
            assert_eq!(
                change(before, after),
                (replaced, text.to_owned()),
                "{after}"
            );
        }
    }

    #[test]
    fn a_long_text_has_a_short_change() {
        let before = "a line with an umlaut: ü\r\n".repeat(10_000);
        for at in [0, 5, 130_000, before.len() - 1, before.len()] {
            let mut after = before.clone();
            after.insert_str(at, "typed");
            let (replaced, text) = change(&before, &after);
            assert_eq!((replaced.len(), text.len()), (0, 5), "at {at}");
        }
    }

    #[test]
    fn a_change_does_not_fit_any_text() {
        let mut text = Rope::from_str("ä");
        for replaced in [0..1, 1..2, 0..9] {
            let text_change = TextChange {
                replaced,
                text: Rope::from_str("new").into(),
            };
            assert!(!text_change.apply(&mut text));
        }
        assert_eq!(text, "ä");
    }
}
