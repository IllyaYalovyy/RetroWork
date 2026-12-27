//! Which changes of a file the user has reviewed, although both the file and
//! the text it is compared with went on changing.

use std::{collections::BTreeMap, ops::Range};

use super::{LineChange, bytes_of, line_changes, line_starts, touches, unchanged_line};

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
    /// A line counts as reviewed if a marked change added or removed it at the
    /// same place. Of a change that was marked and has other lines now, the
    /// result has the text as it was marked, so that the difference shows what
    /// is new.
    pub fn apply(&self, base: &str, working: &str) -> String {
        let changes = line_changes(base, working);
        let marked = line_changes(self.old, self.new);
        let since = line_changes(self.new, working);
        let gone = marked_lines(&marked, |change| &change.old, &line_changes(self.old, base));
        let came = marked_lines(&marked, |change| &change.new, &since);
        let [base, working, old, new] = [base, working, self.old, self.new].map(Lines::of);

        let mut text = String::with_capacity(working.text.len());
        let mut at = 0;
        let mut next = changes.iter().peekable();
        while let Some(first) = next.next() {
            // Changes that were made to the same lines since belong together.
            let mut group = vec![first];
            let mut place = first.new.clone();
            loop {
                let wider = with_touching(&since, &place);
                let more = next.next_if(|change| touches(&change.new, &wider));
                if wider == place && more.is_none() {
                    break;
                }
                place = more.map_or(wider.clone(), |more| join(&wider, &more.new));
                group.extend(more);
            }
            push(&mut text, working.of_range(&(at..place.start)));
            at = place.start;
            let was = old_lines(&since, &place);
            let before = old.of_range(&old_lines(&marked, &was));
            if before == base.of_range(&old_lines(&changes, &place)) {
                push(&mut text, new.of_range(&was));
                at = place.end;
                continue;
            }
            for change in group {
                push(&mut text, working.of_range(&(at..change.new.start)));
                let mut came = came.range(change.new.clone()).peekable();
                for line in change.old.clone() {
                    let Some(by) = gone.get(&line) else {
                        push(&mut text, base.of_range(&(line..line + 1)));
                        continue;
                    };
                    // What came with the same mark stands in its place.
                    while let Some((line, _)) = came.next_if(|(_, mark)| *mark <= by) {
                        push(&mut text, working.of_range(&(*line..line + 1)));
                    }
                }
                for (line, _) in came {
                    push(&mut text, working.of_range(&(*line..line + 1)));
                }
                at = change.new.end;
            }
        }
        push(&mut text, working.of_range(&(at..usize::MAX)));
        text
    }
}

/// The lines on one side of the `marked` changes that are still there after the
/// changes `since` then, each with the number of its mark.
fn marked_lines(
    marked: &[LineChange],
    side: impl Fn(&LineChange) -> &Range<usize>,
    since: &[LineChange],
) -> BTreeMap<usize, usize> {
    let lines = marked.iter().enumerate().flat_map(|(mark, change)| {
        let lines = side(change).clone();
        lines.filter_map(move |line| Some((unchanged_line(since, line)?, mark)))
    });
    lines.collect()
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
    use std::collections::BTreeSet;

    use super::*;
    use crate::changes::{Whitespace, take_changes, without_older};

    /// A text with a word on each line.
    fn text(words: &str) -> String {
        words
            .split_whitespace()
            .map(|word| format!("{word}\n"))
            .collect()
    }

    /// `old` with what `new` changes at `lines`.
    fn take(old: &str, new: &str, lines: Range<usize>) -> Option<String> {
        take_changes(Whitespace::Compared, old, new, &[lines])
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
        // The branch now takes out a line that nobody saw.
        assert_eq!(left(&text("a b c2 d e f g h"), &working), ["c2→", "g→G"]);
        // An older base shows more than what was marked, also right beside it.
        let older = text("a b c d2 e f g h");
        assert_eq!(left(&older, &working), ["d2→d", "g→G"]);
    }

    #[test]
    fn a_removal_is_reviewed_as_long_as_it_removes_the_same_lines() {
        let (base, working) = (text("a b c d e f"), text("a b e f"));
        let left = |base: &str, now: &str| left(&text("a b c d e f"), &working, base, now);
        assert!(left(&base, &working).is_empty());
        assert!(left(&text("a a2 b c d e f"), &text("a a2 b e f")).is_empty());
        assert_eq!(left(&text("a b c d2 e f"), &working), ["d2→"]);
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
        let old = without_older(first.old, first.new, &pushed);
        assert!(left(&old, &working, &pushed, &working).is_empty());
        assert!(left(&old, &working, &main, &working).is_empty());

        // Taken back in one comparison, it is open in both.
        let second = Reviewed {
            old: &old,
            new: &working,
        };
        let kept = second.apply(&main, &working);
        let open = take(&kept, &main, 6..7).unwrap();
        let old = without_older(second.old, second.new, &main);
        assert_eq!(left(&old, &open, &main, &working), ["g→G"]);
        assert_eq!(left(&old, &open, &pushed, &working), ["g→G"]);
    }

    /// What differs between two texts in which no line is there twice.
    fn differences(old: &str, new: &str) -> BTreeSet<String> {
        let [old, new] = [old, new].map(|text| text.lines().collect::<BTreeSet<_>>());
        let gone = old.difference(&new).map(|line| format!("-{line}"));
        let came = new.difference(&old).map(|line| format!("+{line}"));
        gone.chain(came).collect()
    }

    #[test]
    fn what_was_reviewed_in_one_comparison_is_reviewed_in_all() {
        let mut numbers = Numbers(0x2545_F491_4F6C_DD1D);
        let (mut right, mut wrong) = (0, 0);
        for _ in 0..100 {
            // Each of three commits can be reviewed alone, and all together.
            let mut lines: Vec<usize> = (0..12).collect();
            let mut unused = 12..;
            let mut texts = Vec::new();
            for _ in 0..4 {
                texts.push(lines.iter().map(|line| format!("{line}\n")).collect());
                for _ in 0..2 {
                    let at = numbers.below(lines.len());
                    let end = (at + numbers.below(3)).min(lines.len());
                    let came = unused.by_ref().take(numbers.below(3));
                    lines.splice(at..end, came.collect::<Vec<_>>());
                }
            }
            let working: &String = &texts[3];
            let alone = (texts.windows(2)).map(|made| without_older(&made[0], &made[1], working));
            let bases: Vec<_> = [texts[0].clone()].into_iter().chain(alone).collect();
            let (mut old, mut new) = (texts[0].clone(), texts[0].clone());
            let mut reviewed = BTreeSet::new();
            for _ in 0..8 {
                let base = &bases[numbers.below(bases.len())];
                let marks = Reviewed {
                    old: &old,
                    new: &new,
                };
                let kept = marks.apply(base, working);
                // Mark one of the changes that are left, or take a mark away.
                let to = if numbers.below(4) > 0 { working } else { base };
                let changes = line_changes(&kept, to);
                if changes.is_empty() {
                    continue;
                }
                let chosen = changes[numbers.below(changes.len())].new.clone();
                let next = take(&kept, to, chosen).unwrap();
                (old, new) = (without_older(&old, &new, base), next);
                let [before, after] = [&kept, &new].map(|text| differences(text, working));
                reviewed.extend(before.difference(&after).cloned());
                reviewed.retain(|line| before.contains(line) || !after.contains(line));

                let marks = Reviewed {
                    old: &old,
                    new: &new,
                };
                for base in &bases {
                    let left = differences(&marks.apply(base, working), working);
                    let mut unseen = differences(base, working);
                    unseen.retain(|line| !reviewed.contains(line));
                    *(if left == unseen {
                        &mut right
                    } else {
                        &mut wrong
                    }) += 1;
                }
            }
        }
        // The texts do not tell in which order lines stood that several commits
        // took out of one place. Then a line can be left once more.
        assert!(right > 2000 && wrong * 50 < right, "{wrong} of {right}");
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
