//! Which lines the tests ran, and which of them are the lines that the user looks
//! at, although the text can have changed since.

use std::{
    collections::BTreeMap,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_platform::changes::{LineChange, line_changes, unchanged_line};
use retrowork_projects::{CoveringTest, Scope};
use ropey::Rope;

/// What running each test by itself showed. Lines are counted from zero.
#[derive(Default)]
pub(crate) struct Found {
    /// How many tests there are.
    pub(crate) expected: usize,
    /// The sources, ordered by their paths.
    sources: Vec<Source>,
    /// The tests that ran so far. Those that run the least code are first, because
    /// they tell most about it.
    tests: Vec<Rc<Test>>,
    /// The tests that ran, but it is not known which lines, and why not.
    pub(crate) unknown: Vec<(String, String)>,
}

/// A source as it was built.
struct Source {
    path: PathBuf,
    text: String,
    /// The lines with code.
    code: Vec<Range<usize>>,
}

/// A test that ran.
pub(crate) struct Test {
    pub(crate) name: String,
    /// The target that has it.
    pub(crate) scope: Scope,
    pub(crate) passed: bool,
    /// The number of lines that it ran.
    pub(crate) amount: usize,
    /// These lines, by the number of the source.
    lines: BTreeMap<usize, Vec<Range<usize>>>,
}

/// What stood in the place of some lines when the tests were built.
#[derive(Debug, Default, PartialEq, Eq)]
struct Former {
    /// The same lines, or those that others took the place of.
    lines: Vec<Range<usize>>,
    /// The lines above which there is something new.
    gaps: Vec<usize>,
    /// Whether the lines are not all the same.
    is_edited: bool,
}

/// What is known about the lines that the user looks at.
pub(crate) struct About {
    /// The tests that ran them.
    pub(crate) tests: Vec<Rc<Test>>,
    pub(crate) has_code: bool,
    /// Whether the lines changed since the tests were built.
    pub(crate) is_edited: bool,
    /// Whether anything in the file did.
    pub(crate) is_older: bool,
}

/// Puts ranges in order, and joins those that touch each other.
fn joined(ranges: impl IntoIterator<Item = Range<usize>>) -> Vec<Range<usize>> {
    let mut ranges: Vec<_> = ranges.into_iter().collect();
    ranges.sort_unstable_by_key(|range| range.start);
    ranges.dedup_by(|next, range| {
        let touches = next.start <= range.end;
        if touches {
            range.end = range.end.max(next.end);
        }
        touches
    });
    ranges
}

/// Whether `ranges`, which are in order, have one of `lines`.
fn have(ranges: &[Range<usize>], lines: &Range<usize>) -> bool {
    let above = ranges.partition_point(|range| range.end <= lines.start);
    (ranges.get(above)).is_some_and(|range| range.start < lines.end)
}

impl Former {
    /// `changes` lead from the text with `lines` to the one that was built.
    fn of(changes: &[LineChange], lines: &Range<usize>) -> Self {
        let mut former = Self::default();
        let same = (lines.clone()).filter_map(|line| unchanged_line(changes, line));
        let mut same: Vec<_> = same.map(|line| line..line + 1).collect();
        for change in changes {
            if change.old.start >= lines.end || change.old.end <= lines.start {
                continue;
            }
            former.is_edited = true;
            if change.new.is_empty() {
                former.gaps.push(change.new.start);
            } else {
                same.push(change.new.clone());
            }
        }
        former.lines = joined(same);
        former
    }

    /// Whether one of them is in `ranges`. Something new counts if the lines above
    /// and below it are both there.
    fn is_in(&self, ranges: &[Range<usize>]) -> bool {
        let has_gap = |line: usize| {
            (line.checked_sub(1)).is_some_and(|above| have(ranges, &(above..line)))
                && have(ranges, &(line..line + 1))
        };
        self.lines.iter().any(|lines| have(ranges, lines))
            || self.gaps.iter().any(|line| has_gap(*line))
    }
}

impl Found {
    /// Nothing is known yet about these `sources` and the `expected` tests.
    pub(crate) fn new(expected: usize, mut sources: Vec<(PathBuf, String)>) -> Self {
        sources.sort_unstable();
        let source = |(path, text)| Source {
            path,
            text,
            code: Vec::new(),
        };
        Self {
            expected,
            sources: sources.into_iter().map(source).collect(),
            ..Self::default()
        }
    }

    /// How many tests ran.
    pub(crate) fn count(&self) -> usize {
        self.tests.len() + self.unknown.len()
    }

    fn source(&self, path: &Path) -> Option<usize> {
        let place = |source: &Source| source.path.as_path().cmp(path);
        self.sources.binary_search_by(place).ok()
    }

    /// Takes in what a test did.
    pub(crate) fn add(&mut self, test: CoveringTest) {
        let sources = match test.lines {
            Ok(sources) => sources,
            Err(problem) => {
                self.unknown.push((test.name, problem));
                return;
            }
        };
        let mut lines = BTreeMap::new();
        for (path, runs) in sources {
            let Some(number) = self.source(&path) else {
                continue;
            };
            let code = &mut self.sources[number].code;
            *code = joined(
                code.drain(..)
                    .chain(runs.iter().map(|(lines, _)| lines.clone())),
            );
            let ran = runs.into_iter().filter(|(_, ran)| *ran);
            lines.insert(number, joined(ran.map(|(lines, _)| lines)));
        }
        let test = Test {
            amount: lines.values().flatten().map(ExactSizeIterator::len).sum(),
            name: test.name,
            scope: test.scope,
            passed: test.passed,
            lines,
        };
        let is_before = |known: &Rc<Test>| (known.amount, &known.name) < (test.amount, &test.name);
        let place = self.tests.partition_point(is_before);
        self.tests.insert(place, Rc::new(test));
    }

    /// What is known about `lines` of `text`, which the file at the real path
    /// `path` has now.
    pub(crate) fn about(&self, path: &Path, text: &Rope, lines: &Range<usize>) -> About {
        let Some(number) = self.source(path) else {
            return About {
                tests: Vec::new(),
                has_code: false,
                is_edited: true,
                is_older: true,
            };
        };
        let source = &self.sources[number];
        let is_older = *text != *source.text;
        let changes = is_older.then(|| line_changes(&text.to_string(), &source.text));
        let former = Former::of(&changes.unwrap_or_default(), lines);
        let ran = |test: &&Rc<Test>| {
            let lines = test.lines.get(&number);
            lines.is_some_and(|lines| former.is_in(lines))
        };
        About {
            tests: self.tests.iter().filter(ran).cloned().collect(),
            has_code: former.is_in(&source.code),
            is_edited: former.is_edited,
            is_older,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers its lines from zero.
    const BUILT: &str = "0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n";

    /// The built lines, each run with its start and end, the gaps between them, and
    /// whether the `lines` of `text` were edited.
    fn former(text: &str, lines: Range<usize>) -> (Vec<(usize, usize)>, Vec<usize>, bool) {
        let former = Former::of(&line_changes(text, BUILT), &lines);
        let lines = former.lines.iter().map(|lines| (lines.start, lines.end));
        (lines.collect(), former.gaps, former.is_edited)
    }

    #[test]
    fn lines_are_found_again_where_they_were_built() {
        assert_eq!(former(BUILT, 3..4), (vec![(3, 4)], vec![], false));
        assert_eq!(former(BUILT, 3..6), (vec![(3, 6)], vec![], false));
        // Two new lines are above the others, and another one is in between.
        let moved = "new\nnew\n0\n1\n2\n3\nnew\n4\n5\n6\n7\n8\n9\n";
        assert_eq!(former(moved, 5..6), (vec![(3, 4)], vec![], false));
        assert_eq!(former(moved, 6..7), (vec![], vec![4], true));
        assert_eq!(former(moved, 5..8), (vec![(3, 5)], vec![4], true));
        assert_eq!(former(moved, 1..2), (vec![], vec![0], true));
        // One line takes the place of two.
        let edited = "0\n1\n2\nother\n5\n6\n7\n8\n9\n";
        assert_eq!(former(edited, 3..4), (vec![(3, 5)], vec![], true));
        assert_eq!(former(edited, 4..5), (vec![(5, 6)], vec![], false));
    }

    #[test]
    fn a_new_line_belongs_to_tests_that_ran_the_lines_around_it() {
        let gap = Former {
            gaps: vec![4],
            is_edited: true,
            ..Former::default()
        };
        let is_in = |former: &Former, ran: Range<usize>| former.is_in(&[ran]);
        assert!(is_in(&gap, 2..6));
        assert!(gap.is_in(&[0..1, 3..5]));
        assert!(!is_in(&gap, 0..4));
        assert!(!is_in(&gap, 4..9));
        let first = Former {
            gaps: vec![0],
            ..Former::default()
        };
        assert!(!is_in(&first, 0..9));
    }

    fn test(name: &str, lines: Vec<(Range<usize>, bool)>) -> CoveringTest {
        CoveringTest {
            name: name.into(),
            scope: Scope::Unit("shop".into()),
            passed: true,
            lines: Ok(vec![
                ("/shop/lib.rs".into(), lines),
                ("/elsewhere.rs".into(), vec![(0..100, true)]),
            ]),
        }
    }

    #[test]
    fn those_that_run_the_least_code_are_first() {
        let sources = vec![("/shop/lib.rs".into(), BUILT.into())];
        let mut found = Found::new(4, sources);
        found.add(test("much", vec![(1..4, true), (6..9, true)]));
        found.add(test("little", vec![(1..4, true), (6..9, false)]));
        found.add(test("none", vec![(1..4, false), (6..9, false)]));
        found.add(CoveringTest {
            lines: Err("it did not end".into()),
            ..test("unknown", Vec::new())
        });
        assert_eq!(found.count(), 4);
        assert_eq!(found.unknown.len(), 1);
        let about = |path: &str, line: usize| {
            let text = Rope::from_str(BUILT);
            let about = found.about(Path::new(path), &text, &(line..line + 1));
            let names: Vec<_> = (about.tests.iter()).map(|test| test.name.clone()).collect();
            assert_eq!(about.is_older, about.is_edited);
            (names.join(" "), about.has_code, about.is_older)
        };
        assert_eq!(
            about("/shop/lib.rs", 2),
            ("little much".into(), true, false)
        );
        assert_eq!(about("/shop/lib.rs", 7), ("much".into(), true, false));
        assert_eq!(about("/shop/lib.rs", 5), (String::new(), false, false));
        assert_eq!(about("/shop/new.rs", 2), (String::new(), false, true));
    }
}
