//! Changed lines, their layout on common rows, and moving them between texts.
//!
//! Random texts are compared, laid out and drawn as an editor would draw them.

use std::ops::Range;

use retrowork_platform::changes::{
    Block, ChangeLayout, HiddenSet, SideLayout, Sides, Staged, editor_lines, line_changes, staged,
    take_changes, undo_changes, word_changes,
};

/// A small generator that gives the same numbers in every run.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    fn lines(&mut self, count: usize) -> Vec<String> {
        (0..count)
            .map(|_| format!("line {}", self.below(count * 2 + 1)))
            .collect()
    }

    /// Removes, changes and adds some lines.
    fn change(&mut self, lines: &[String]) -> Vec<String> {
        let mut changed = Vec::new();
        for line in lines {
            match self.below(14) {
                0 => {}
                1 => changed.push(format!("changed {}", self.below(9))),
                2 => {
                    changed.push(line.clone());
                    for _ in 0..self.below(4) {
                        changed.push(format!("new {}", self.below(9)));
                    }
                }
                _ => changed.push(line.clone()),
            }
        }
        changed
    }

    /// One text of these lines, in one case of three without a last line break.
    fn text(&mut self, lines: &[String]) -> String {
        let mut text = lines.join("\n");
        if self.below(3) > 0 && !lines.is_empty() {
            text.push('\n');
        }
        text
    }

    fn texts(&mut self, most: usize) -> (String, String) {
        let count = self.below(most);
        let old = self.lines(count);
        let new = if self.below(20) == 0 {
            self.lines(count)
        } else {
            self.change(&old)
        };
        let mut text = |lines: &[String]| {
            if self.below(15) == 0 {
                String::new()
            } else {
                self.text(lines)
            }
        };
        (text(&old), text(&new))
    }
}

/// The rows an editor draws: a line on each, or nothing.
fn draw(lines: usize, side: &SideLayout) -> Vec<Option<usize>> {
    let mut rows = Vec::new();
    for line in 0..lines {
        if (side.hidden.iter()).any(|hidden| line > hidden.first && line < hidden.last) {
            continue;
        }
        let blanks = |above: bool| {
            (side.blanks.iter())
                .filter(|blank| blank.line == line && blank.above == above)
                .map(|blank| blank.rows)
                .sum()
        };
        rows.extend(std::iter::repeat_n(None, blanks(true)));
        rows.push(Some(line));
        rows.extend(std::iter::repeat_n(None, blanks(false)));
    }
    rows.split_off(side.skipped)
}

/// Lays two texts out and checks every row on both sides.
fn check(old: &str, new: &str, sides: Sides, hidden: &mut HiddenSet) -> ChangeLayout {
    let counts = (editor_lines(old), editor_lines(new));
    let layout = ChangeLayout::new(line_changes(old, new), counts, hidden, sides);
    let (old_lines, new_lines): (Vec<&str>, Vec<&str>) =
        (old.split('\n').collect(), new.split('\n').collect());
    let left = draw(counts.0, &layout.old_side());
    let right = draw(counts.1, &layout.new_side());
    let split = sides == Sides::Split;
    assert!(right.len() >= layout.rows() && (!split || left.len() >= layout.rows()));
    for placed in &layout.blocks {
        for (at, row) in (placed.row..placed.row + placed.rows).enumerate() {
            let (left_line, right_line) = match placed.block {
                Block::Hidden { .. } => (None, None),
                Block::Same { old, new, .. } => {
                    let lines = (
                        (old + at < counts.0).then_some(old + at),
                        (new + at < counts.1).then_some(new + at),
                    );
                    if let (Some(old), Some(new)) = lines {
                        assert_eq!(old_lines[old], new_lines[new]);
                    }
                    lines
                }
                Block::Change(index) => {
                    let change = &layout.changes[index];
                    let above = if split { 0 } else { change.old.len() };
                    (
                        (at < change.old.len()).then_some(change.old.start + at),
                        (at.checked_sub(above).filter(|at| *at < change.new.len()))
                            .map(|at| change.new.start + at),
                    )
                }
            };
            assert_eq!(right[row], right_line, "{old:?} {new:?} {layout:#?}");
            if split {
                assert_eq!(left[row], left_line, "{old:?} {new:?} {layout:#?}");
            }
        }
    }
    for line in 0..counts.1 {
        let (row, hidden) = layout.row_of_new(line);
        assert_eq!(right[row], (!hidden).then_some(line));
    }
    for line in (0..counts.0).filter(|_| split) {
        let (row, hidden) = layout.row_of_old(line);
        assert_eq!(left[row], (!hidden).then_some(line));
    }
    layout
}

/// Lines that belong together are on the same row on both sides, also when
/// unchanged lines are hidden or some of them were made visible.
#[test]
fn both_sides_draw_the_same_rows() {
    let mut numbers = Numbers(0x9E37_79B9_7F4A_7C15);
    for _ in 0..700 {
        let (old, new) = numbers.texts(40);
        for sides in [Sides::Split, Sides::Unified] {
            let open = check(&old, &new, sides, &mut HiddenSet::none());
            let mut hidden = HiddenSet::default();
            let first = check(&old, &new, sides, &mut hidden);
            assert!(first.rows() <= open.rows());
            assert_eq!(check(&old, &new, sides, &mut hidden), first);
            let from = numbers.below(41);
            hidden.show(from..from + numbers.below(6));
            check(&old, &new, sides, &mut hidden);
        }
    }
}

/// Changes can be taken into a text or undone one by one, in any order, and a
/// part of a change never tears a line apart.
#[test]
fn changes_move_between_texts() {
    let mut numbers = Numbers(42);
    for _ in 0..700 {
        let (old, new) = numbers.texts(24);
        let all = 0..editor_lines(&new) + 1;
        assert_eq!(
            take_changes(&old, &new, &all).unwrap_or(old.clone()),
            if line_changes(&old, &new).is_empty() {
                old.clone()
            } else {
                new.clone()
            }
        );
        let mut text = old.clone();
        for _ in 0..60 {
            let changes = line_changes(&text, &new);
            let Some(last) = changes.len().checked_sub(1) else {
                break;
            };
            let lines = &changes[numbers.below(last + 1)].new;
            text = take_changes(&text, &new, lines).unwrap();
        }
        assert_eq!(text, new);
        for _ in 0..60 {
            let changes = line_changes(&old, &text);
            let Some(last) = changes.len().checked_sub(1) else {
                break;
            };
            // One of them or all that follow it.
            let first = numbers.below(last + 1);
            let end = if numbers.below(4) == 0 { last } else { first };
            let (range, restored) = undo_changes(&old, &text, &changes[first..=end]).unwrap();
            text.replace_range(range, &restored);
        }
        assert_eq!(text, old);

        let from = numbers.below(24);
        let lines = from..from + numbers.below(5);
        let known: Vec<&str> = old.split('\n').chain(new.split('\n')).collect();
        if let Some(text) = take_changes(&old, &new, &lines) {
            assert!(text.lines().all(|line| known.contains(&line)), "{text:?}");
        }
        for change in line_changes(&old, &new) {
            let (range, restored) = undo_changes(&old, &new, &[change.part(&lines)]).unwrap();
            let mut text = new.clone();
            text.replace_range(range, &restored);
            assert!(text.lines().all(|line| known.contains(&line)), "{text:?}");
        }
    }
}

fn cut<'a>(text: &'a str, ranges: &[Range<usize>]) -> Vec<&'a str> {
    ranges.iter().map(|range| &text[range.clone()]).collect()
}

#[test]
fn changed_words_are_found_within_a_change() {
    let old = "fn main() {\n    let total = count(items, 4);\n}\n";
    let new = "fn main() {\n    let sum = count(items, 8);\n}\n";
    let words = word_changes(old, new, &line_changes(old, new));
    assert_eq!(cut(old, &words.old), ["total", "4"]);
    assert_eq!(cut(new, &words.new), ["sum", "8"]);
    // Nothing useful can be said about words of unrelated lines.
    let (old, new) = ("alpha beta\n", "one two three\n");
    assert_eq!(
        word_changes(old, new, &line_changes(old, new)),
        Default::default()
    );
}

#[test]
fn a_part_of_a_change_has_the_lines_level_with_it() {
    let old = "a\nb\nc\nd\n";
    let new = "a\nB\nC\nX\nd\n";
    let change = &line_changes(old, new)[0];
    assert_eq!((change.old.clone(), change.new.clone()), (1..3, 1..4));
    assert_eq!(take_changes(old, new, &(1..2)).unwrap(), "a\nB\nc\nd\n");
    assert_eq!(take_changes(old, new, &(3..4)).unwrap(), "a\nb\nc\nX\nd\n");
    assert_eq!(take_changes(old, new, &(0..1)), None);
    let (range, restored) = undo_changes(old, new, &[change.part(&(2..3))]).unwrap();
    assert_eq!((&new[range], restored.as_str()), ("C\n", "c\n"));
}

#[test]
fn a_change_is_staged_when_nothing_of_it_is_left() {
    let committed = "a\nb\nc\nd\ne\nf\n";
    let index = "a\nB\nc\nd\ne\nf\n";
    let working = "a\nB\nc\nd\nE\nf\n";
    let first = line_changes(committed, index);
    let second = line_changes(index, working);
    let states: Vec<_> = (line_changes(committed, working).iter())
        .map(|change| staged(change, &first, &second))
        .collect();
    assert_eq!(states, [Staged::Yes, Staged::No]);
    let edited = "a\nBB\nc\nd\ne\nf\n";
    let change = &line_changes(committed, edited)[0];
    assert_eq!(
        staged(change, &first, &line_changes(index, edited)),
        Staged::Partly
    );
}
