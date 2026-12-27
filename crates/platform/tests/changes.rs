//! Changed lines, their layout on common rows, and moving them between texts.
//!
//! Random texts are compared, laid out and drawn as an editor would draw them.

use std::ops::Range;

use retrowork_platform::changes::{
    Block, ChangeLayout, Edit, HiddenSet, LineChange, SideLayout, Sides, Staged, Whitespace,
    editor_lines, edits, line_after, line_changes, staged, take_changes, undo_changes,
    word_changes,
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
    check_folded(old, new, |_| false, sides, hidden)
}

/// The same when the changes that `folds` accepts can be hidden.
fn check_folded(
    old: &str,
    new: &str,
    folds: impl Fn(usize) -> bool,
    sides: Sides,
    hidden: &mut HiddenSet,
) -> ChangeLayout {
    let counts = (editor_lines(old), editor_lines(new));
    let layout = ChangeLayout::new(line_changes(old, new), &folds, counts, hidden, sides);
    let mut seen = Vec::new();
    for placed in &layout.blocks {
        match &placed.block {
            Block::Same { .. } => {}
            Block::Change(index) => seen.push(*index),
            Block::Hidden { old, new, changes } => {
                let hidden = &layout.changes[changes.clone()];
                assert!(changes.clone().all(&folds));
                assert!(hidden.iter().all(|change| {
                    old.start <= change.old.start
                        && change.old.end <= old.end
                        && new.start <= change.new.start
                        && change.new.end <= new.end
                }));
                seen.extend(changes.clone());
            }
        }
    }
    assert!(seen.into_iter().eq(0..layout.changes.len()), "{layout:#?}");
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
    // What is shown of the new text is shown of the old one too.
    for line in 0..counts.1 {
        if layout.row_of_new(line).1 {
            let mut hidden = hidden.clone();
            hidden.show(layout.old_lines(&(line..line + 1)));
            let shown =
                ChangeLayout::new(line_changes(old, new), &folds, counts, &mut hidden, sides);
            assert!(!shown.row_of_new(line).1, "{line} {layout:#?} {shown:#?}");
        }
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

            // The same with changes that are hidden too.
            let folded: Vec<bool> = (0..41).map(|_| numbers.below(3) > 0).collect();
            let folds = |index: usize| folded[index];
            let mut hidden = HiddenSet::default();
            let first = check_folded(&old, &new, folds, sides, &mut hidden);
            assert!(first.rows() <= open.rows());
            let again = check_folded(&old, &new, folds, sides, &mut hidden);
            assert_eq!(again, first);
            hidden.show(from..from + numbers.below(6));
            check_folded(&old, &new, folds, sides, &mut hidden);
        }
    }
}

/// `old` with what `new` changes at `lines`.
fn take(old: &str, new: &str, lines: Range<usize>) -> Option<String> {
    take_changes(Whitespace::Compared, old, new, &[lines])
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
            take(&old, &new, all).unwrap_or(old.clone()),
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
            text = take(&text, &new, lines.clone()).unwrap();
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
        if let Some(text) = take(&old, &new, lines.clone()) {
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
fn changes_in_white_space_are_left_out_on_request() {
    let (old, new) = (
        "a {\n  b\n  c\n}\n\nd\n",
        "a {\n    b\n    new\n    c\n}\nd \n",
    );
    let change = |old, new| LineChange { old, new };
    assert_eq!(
        Whitespace::Compared.line_changes(old, new),
        [change(1..3, 1..4), change(4..6, 5..6)]
    );
    // A blank line that went is a change all the same.
    let ignored = Whitespace::Ignored;
    assert_eq!(
        ignored.line_changes(old, new),
        [change(2..2, 2..3), change(4..5, 5..5)]
    );
    let taken = take_changes(ignored, old, new, std::slice::from_ref(&(2..3))).unwrap();
    assert_eq!(taken, "a {\n  b\n    new\n  c\n}\n\nd\n");
    assert_eq!(ignored.line_changes(&taken, new), [change(5..6, 5..5)]);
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

/// The edits of a text in which each first line became the second one.
fn edits_of(lines: &[(&str, &str)]) -> Vec<Option<Edit>> {
    let text = |side: fn(&(&str, &str)) -> String| -> String {
        let lines = lines.iter().enumerate();
        (lines.map(|(index, line)| format!("same {index}\n{}\n", side(line)))).collect()
    };
    let (old, new) = (text(|line| line.0.into()), text(|line| line.1.into()));
    let changes = line_changes(&old, &new);
    assert_eq!(changes.len(), lines.len());
    edits(&old, &new, &changes)
}

#[test]
fn the_same_edit_is_recognized_on_different_lines() {
    let edits = edits_of(&[
        ("let a = first(1);", "let a = next(1);"),
        ("b.first().await", "b.next().await"),
        ("first(first(c))", "next(next(c))"),
        ("first(first(c))", "next(first(c))"),
        ("d.first", "d.next(4)"),
        ("e.first()", "    e.next()"),
    ]);
    let name = edits[0].as_ref().unwrap();
    let replaced: Vec<_> = name.replacements().collect();
    assert_eq!(replaced, [("first".to_owned(), "next".to_owned())]);
    let same: Vec<_> = edits
        .iter()
        .map(|edit| edit.as_ref() == Some(name))
        .collect();
    assert_eq!(same, [true, true, true, true, false, false]);
}

#[test]
fn an_edit_that_depends_on_its_line_stands_alone() {
    let edits = edits_of(&[
        ("a = true", "a = false"),
        ("wait(100)", "wait(2.5)"),
        ("a < b", "a <= b"),
        ("    a", "  a"),
        ("one two three four", "1 zwei drei vier"),
    ]);
    assert!(edits.iter().all(Option::is_none), "{edits:?}");
}

#[test]
fn a_part_of_a_change_has_the_lines_level_with_it() {
    let old = "a\nb\nc\nd\n";
    let new = "a\nB\nC\nX\nd\n";
    let change = &line_changes(old, new)[0];
    assert_eq!((change.old.clone(), change.new.clone()), (1..3, 1..4));
    assert_eq!(take(old, new, 1..2).unwrap(), "a\nB\nc\nd\n");
    assert_eq!(take(old, new, 3..4).unwrap(), "a\nb\nc\nX\nd\n");
    assert_eq!(take(old, new, 0..1), None);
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

#[test]
fn a_line_is_followed_through_edits_around_it_and_of_it() {
    let old = "a\nb\nc\nd\ne\nf\n";
    let after = |new: &str, line| line_after(&line_changes(old, new), line);
    assert_eq!(after(old, 2), Some(2));
    // Lines come in above, right above, and go away.
    assert_eq!(after("0\n0\na\nb\nc\nd\ne\nf\n", 2), Some(4));
    assert_eq!(after("a\nb\n0\nc\nd\ne\nf\n", 2), Some(3));
    assert_eq!(after("a\nb\n0\nc\nd\ne\nf\n", 1), Some(1));
    assert_eq!(after("c\nd\ne\nf\n", 2), Some(0));
    // The line itself is edited, joined with the next one, or gone.
    assert_eq!(after("a\nb\nC\nd\ne\nf\n", 2), Some(2));
    assert_eq!(after("a\nb\nC D\ne\nf\n", 3), Some(2));
    assert_eq!(after("a\nb\nd\ne\nf\n", 2), None);
}
