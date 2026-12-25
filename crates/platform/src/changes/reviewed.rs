//! Which changes of a file the user has reviewed, although both the file and
//! the text it is compared with went on changing.

use std::ops::Range;

use super::{LineChange, bytes_of, line_changes, line_starts, touches};

/// What the user reviewed in a file: a text without the changes that they
/// marked, and the same text with them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reviewed<'a> {
    /// The text without the marked changes.
    pub old: &'a str,
    /// The text with them.
    pub new: &'a str,
}

impl Reviewed<'_> {
    /// `base` with those of its changes to `working` that were reviewed. What
    /// is left between this text and `working` is still to be reviewed.
    ///
    /// A change counts as reviewed if all lines that it adds were added by a
    /// marked change at the same place, and all lines that it removes were
    /// removed there. Of a change that was marked and has other lines now, the
    /// result has the text as it was marked, so that the difference shows what
    /// is new. If the text around it was another one then, nothing of it
    /// counts.
    pub fn apply(&self, base: &str, working: &str) -> String {
        let changes = line_changes(base, working);
        let since = line_changes(self.new, working);
        let marked = line_changes(self.old, self.new);
        let [base, working, old, new] = [base, working, self.old, self.new].map(Lines::of);

        let mut text = String::with_capacity(working.text.len());
        let mut at = 0;
        let mut next = changes.iter().peekable();
        while let Some(first) = next.next() {
            // Changes that were made to the same lines since belong together.
            let mut place = first.new.clone();
            loop {
                let wider = with_touching(&since, &place);
                let more = next.next_if(|change| touches(&change.new, &wider));
                if wider == place && more.is_none() {
                    break;
                }
                place = more.map_or(wider.clone(), |more| join(&wider, &more.new));
            }
            let compared = base.of_range(&old_lines(&changes, &place));
            let was = old_lines(&since, &place);
            let before = old_lines(&marked, &was);
            let mark = |line| marked.iter().any(|mark| mark.new.contains(&line));
            let kept = if !marked.iter().any(|mark| touches(&mark.new, &was)) {
                compared
            } else if since.iter().any(|change| touches(&change.new, &place)) {
                if old.of_range(&before) == compared {
                    new.of_range(&was)
                } else {
                    compared
                }
            } else if was.clone().all(mark) && old.has(&before, compared) {
                working.of_range(&place)
            } else {
                compared
            };
            push(&mut text, working.of_range(&(at..place.start)));
            push(&mut text, kept);
            at = place.end;
        }
        push(&mut text, working.of_range(&(at..usize::MAX)));
        text
    }

    /// `base` without those of its changes that were reviewed before it had
    /// them. As the old text of a new record, it keeps their marks for a
    /// comparison with an older text.
    pub fn take_from(&self, base: &str) -> String {
        let changes = line_changes(self.old, base);
        let since = line_changes(self.new, base);
        let marked = line_changes(self.old, self.new);
        let [base, old, new] = [base, self.old, self.new].map(Lines::of);

        let mut text = String::with_capacity(base.text.len());
        let mut at = 0;
        for change in &changes {
            let was = old_lines(&since, &with_touching(&since, &change.new));
            let before = old_lines(&marked, &was);
            let (removed, added) = (old.of_range(&change.old), base.of_range(&change.new));
            let reviewed = new.has(&was, added) && old.has(&before, removed);
            push(&mut text, base.of_range(&(at..change.new.start)));
            push(&mut text, if reviewed { removed } else { added });
            at = change.new.end;
        }
        push(&mut text, base.of_range(&(at..usize::MAX)));
        text
    }
}

/// A text and where its lines start.
struct Lines<'a> {
    text: &'a str,
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    fn of(text: &'a str) -> Self {
        Self {
            text,
            starts: line_starts(text),
        }
    }

    fn of_range(&self, lines: &Range<usize>) -> &'a str {
        &self.text[bytes_of(&self.starts, lines)]
    }

    /// Whether all of `lines` are among those of `range`, in the same order.
    fn has(&self, range: &Range<usize>, lines: &str) -> bool {
        let mut own = self.of_range(range).lines();
        lines.lines().all(|line| own.any(|own| own == line))
    }
}

/// Adds lines to a text, whose last one may lack its line break.
fn push(text: &mut String, lines: &str) {
    if !lines.is_empty() && !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(lines);
}

fn join(a: &Range<usize>, b: &Range<usize>) -> Range<usize> {
    a.start.min(b.start)..a.end.max(b.end)
}

/// `lines` of the new text with those of every change that touches them.
fn with_touching(changes: &[LineChange], lines: &Range<usize>) -> Range<usize> {
    (changes.iter())
        .filter(|change| touches(&change.new, lines))
        .fold(lines.clone(), |lines, change| join(&lines, &change.new))
}

/// The lines of the old text in the place of `lines` of the new one, with
/// those of every change that touches them.
fn old_lines(changes: &[LineChange], lines: &Range<usize>) -> Range<usize> {
    // How far the lines after each change have moved.
    let mut moved = 0_isize;
    let shifted = |line: usize, moved: isize| line.saturating_add_signed(moved);
    let mut start = None;
    let mut end = None;
    for change in changes {
        let after = change.old.end as isize - change.new.end as isize;
        if touches(&change.new, lines) {
            start.get_or_insert_with(|| {
                if change.new.start <= lines.start {
                    change.old.start
                } else {
                    shifted(lines.start, moved)
                }
            });
            end = Some(if change.new.end >= lines.end {
                change.old.end
            } else {
                shifted(lines.end, after)
            });
        } else if change.new.start >= lines.end {
            break;
        }
        moved = after;
    }
    let start = start.unwrap_or_else(|| shifted(lines.start, moved));
    start..end.unwrap_or_else(|| shifted(lines.end, moved)).max(start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::take_changes;

    /// A text with a word on each line.
    fn text(words: &str) -> String {
        words
            .split_whitespace()
            .map(|word| format!("{word}\n"))
            .collect()
    }

    /// `old` with what `new` changes at `lines`.
    fn take(old: &str, new: &str, lines: Range<usize>) -> Option<String> {
        take_changes(old, new, &[lines])
    }

    /// What is left to review, each change as `old→new`.
    fn left(old: &str, new: &str, base: &str, working: &str) -> Vec<String> {
        let kept = Reviewed { old, new }.apply(base, working);
        let words = |text: &str, lines: &Range<usize>| {
            let lines = text.lines().skip(lines.start).take(lines.len());
            lines.collect::<Vec<_>>().join(" ")
        };
        (line_changes(&kept, working).iter())
            .map(|change| {
                let (old, new) = (words(&kept, &change.old), words(working, &change.new));
                format!("{old}→{new}")
            })
            .collect()
    }

    #[test]
    fn marks_stay_while_the_file_and_its_base_change() {
        let (base, working) = (text("a b c d e f g h"), text("a b C d e f G h"));
        let marked = text("a b C d e f g h");
        let left =
            |base: &str, working: &str| left(&text("a b c d e f g h"), &marked, base, working);
        assert_eq!(left(&base, &working), ["g→G"]);
        // An edit elsewhere, and a rebase onto other changes, one of them
        // right beside the mark.
        assert_eq!(left(&base, &text("x a b C d e f G h")), ["→x", "g→G"]);
        assert_eq!(
            left(&text("a b c D e f f2 g h"), &text("a b C D e f f2 G h")),
            ["g→G"]
        );
        // Only what is new in a marked change is left.
        assert_eq!(left(&base, &text("a b C2 d e f G h")), ["C→C2", "g→G"]);
        assert_eq!(left(&base, &text("a b C more d e f G h")), ["→more", "g→G"]);
        // The branch now replaces a line that nobody saw.
        assert_eq!(left(&text("a b c2 d e f g h"), &working), ["c2→C", "g→G"]);
        // An older base shows more than what was marked.
        assert_eq!(
            left(&text("a b c d2 e f g h"), &working),
            ["c d2→C d", "g→G"]
        );
    }

    #[test]
    fn a_removal_is_reviewed_as_long_as_it_removes_the_same_lines() {
        let (base, working) = (text("a b c d e f"), text("a b e f"));
        let left = |base: &str, now: &str| left(&text("a b c d e f"), &working, base, now);
        assert!(left(&base, &working).is_empty());
        assert!(left(&text("a a2 b c d e f"), &text("a a2 b e f")).is_empty());
        assert_eq!(left(&text("a b c d2 e f"), &working), ["c d2→"]);
        assert_eq!(left(&base, &text("a b f")), ["e→"]);
        assert_eq!(left(&base, &text("a b d e f")), ["→d"]);
        // A part of it is in the base by now.
        assert!(left(&text("a b d e f"), &working).is_empty());
    }

    #[test]
    fn a_text_may_lack_its_last_line_break() {
        assert!(left("a\nb", "a\nB", "a\nb", "a\nB").is_empty());
        assert_eq!(left("a\nb", "a\nB", "a\nb", "a\nB\nc"), ["B→B c"]);
        assert_eq!(left("", "a\nb", "", "a\nb\nc\n"), ["b→b c"]);
    }

    #[test]
    fn a_mark_in_a_newer_comparison_keeps_the_older_ones() {
        // Reviewed since the branch point and pushed, and then a change that
        // is reviewed in the comparison with what was pushed.
        let (main, pushed) = (text("a b c d e f g h"), text("a B c d E f g h"));
        let working = text("a B c d E f G h");
        let first = Reviewed {
            old: &main,
            new: &pushed,
        };
        assert_eq!(first.apply(&pushed, &working), pushed);
        let old = first.take_from(&pushed);
        assert!(left(&old, &working, &pushed, &working).is_empty());
        assert!(left(&old, &working, &main, &working).is_empty());

        // Taken back in one comparison, it is open in both.
        let second = Reviewed {
            old: &old,
            new: &working,
        };
        let kept = second.apply(&main, &working);
        let open = take(&kept, &main, 6..7).unwrap();
        let old = second.take_from(&main);
        assert_eq!(left(&old, &open, &main, &working), ["g→G"]);
        assert_eq!(left(&old, &open, &pushed, &working), ["g→G"]);
    }

    /// Numbers that look random and are the same every time.
    struct Numbers(u64);

    impl Numbers {
        fn below(&mut self, end: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % end as u64) as usize
        }

        /// `text` with `count` lines added, removed or replaced.
        fn edit(&mut self, text: &str, count: usize) -> String {
            let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
            for _ in 0..count {
                let at = self.below(lines.len() + 1);
                let line = format!("n{}", self.below(60));
                match self.below(3) {
                    0 => lines.insert(at, line),
                    _ if at == lines.len() => {}
                    1 => drop(lines.remove(at)),
                    _ => lines[at] = line,
                }
            }
            lines.iter().map(|line| format!("{line}\n")).collect()
        }
    }

    /// The lines of `new` that are not in `old`.
    fn added<'a>(old: &str, new: &'a str) -> Vec<&'a str> {
        let lines: Vec<_> = new.lines().collect();
        (line_changes(old, new).iter())
            .flat_map(|change| lines[change.new.clone()].to_vec())
            .collect()
    }

    #[test]
    fn only_lines_that_were_marked_count_as_reviewed() {
        let mut numbers = Numbers(0x9E37_79B9_7F4A_7C15);
        for round in 0..400 {
            let base: String = (0..numbers.below(25))
                .map(|line| format!("l{line}\n"))
                .collect();
            let working = numbers.edit(&base, 5);
            let none = Reviewed {
                old: &base,
                new: &base,
            };
            assert_eq!(none.apply(&base, &working), base, "round {round}");
            let all = Reviewed {
                old: &base,
                new: &working,
            };
            assert_eq!(all.apply(&base, &working), working, "round {round}");

            let line = numbers.below(working.lines().count() + 1);
            let marked = take(&base, &working, line..line + 4);
            let marked = marked.unwrap_or_else(|| base.clone());
            let some = Reviewed {
                old: &base,
                new: &marked,
            };
            assert_eq!(some.apply(&base, &working), marked, "round {round}");

            // Both texts change. What is not left was marked.
            let (base2, working2) = (numbers.edit(&base, 3), numbers.edit(&working, 3));
            let kept = some.apply(&base2, &working2);
            let open = line_changes(&kept, &working2);
            let marks = added(&base, &marked);
            for (at, line) in working2.lines().enumerate() {
                let changed =
                    (line_changes(&base2, &working2).iter()).any(|change| change.new.contains(&at));
                let left = open.iter().any(|change| change.new.contains(&at));
                assert!(
                    !changed || left || marks.contains(&line),
                    "round {round}: {line}"
                );
            }
        }
    }
}
