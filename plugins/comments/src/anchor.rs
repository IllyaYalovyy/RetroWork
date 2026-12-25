//! Finding commented lines again by their text.
//!
//! A line number means nothing once a file was changed elsewhere, for example
//! by a pull or on another branch. A comment therefore remembers its lines, a
//! few lines around them and the blocks they are in.
//!
//! Lines are compared without their indentation, so that moving code into a
//! block does not lose its comments. Lines that are still there always win.
//! Otherwise the most similar lines are taken, if they are similar enough.

use std::{cmp::Reverse, collections::HashMap, ops::Range};

use serde::{Deserialize, Serialize};
use similar::{Algorithm, DiffOp, capture_diff_slices};

/// The lines remembered on each side of the commented ones.
pub(crate) const CONTEXT: usize = 5;

/// The letters and digits that make lines tell enough on their own. Shorter
/// ones, such as a closing bracket, are in many places of a file.
const TELLING_CHARACTERS: usize = 12;

/// How well the surroundings of short lines must agree, of at most 3.
const SHORT_LINES_AGREE: f32 = 1.75;

/// How alike changed lines and their surroundings must be, of at most 1.5.
const SIMILAR_ENOUGH: f32 = 0.8;

/// How many places are compared closely, so that a file full of similar lines
/// takes a bounded time.
const MAX_COMPARED: usize = 60;

/// What a comment remembers of its lines.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anchor {
    /// The number of the first line where the lines were last seen, from one.
    pub line: usize,
    /// The commented lines.
    pub code: Vec<String>,
    /// Up to five lines above them, the nearest last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<String>,
    /// Up to five lines below them, the nearest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    /// The first line of each block they are in, such as `impl Shell {`, the
    /// outermost first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub within: Vec<String>,
}

/// A text whose lines are remembered or looked for.
pub(crate) struct Source<'a> {
    lines: Vec<&'a str>,
    /// The lines without the space around them.
    bare: Vec<&'a str>,
}

impl<'a> Source<'a> {
    /// Lines are what an editor shows: a text that ends with a line break has
    /// an empty last line.
    pub(crate) fn new(text: &'a str) -> Self {
        let lines: Vec<_> = (text.split('\n'))
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        let bare = lines.iter().map(|line| line.trim()).collect();
        Self { lines, bare }
    }

    /// How many lines there are.
    pub(crate) fn len(&self) -> usize {
        self.lines.len()
    }

    /// The text of `rows`, which must be in the text.
    pub(crate) fn code(&self, rows: Range<usize>) -> Vec<String> {
        self.lines[rows]
            .iter()
            .map(|line| (*line).to_owned())
            .collect()
    }

    /// What to remember of `rows`, which must be in the text.
    pub(crate) fn anchor(&self, rows: Range<usize>) -> Anchor {
        Anchor {
            line: rows.start + 1,
            before: self.code(above(rows.start)),
            after: self.code(self.below(rows.end)),
            within: (self.within(rows.start).into_iter())
                .map(str::to_owned)
                .collect(),
            code: self.code(rows),
        }
    }

    fn below(&self, end: usize) -> Range<usize> {
        end..(end + CONTEXT).min(self.lines.len())
    }

    /// The first lines of the blocks around `row`, the outermost first. A
    /// block is told by the indentation of the lines in it.
    fn within(&self, row: usize) -> Vec<&'a str> {
        let indentation = |row: usize| self.lines[row].len() - self.lines[row].trim_start().len();
        let filled = |row: &usize| !self.bare[*row].is_empty();
        let mut limit = (row..self.lines.len()).find(filled).map_or(0, indentation);
        let mut blocks = Vec::new();
        for above in (0..row).rev().filter(filled) {
            if limit == 0 {
                break;
            }
            let indentation = indentation(above);
            if indentation >= limit {
                continue;
            }
            if self.bare[above].starts_with(['}', ')', ']']) {
                // The end of a header on several lines: its first line follows.
                limit = indentation + 1;
            } else {
                blocks.push(self.bare[above]);
                limit = indentation;
            }
        }
        blocks.reverse();
        blocks
    }

    /// Finds the first row of the lines of `anchor`, or of what they became.
    pub(crate) fn find(&self, anchor: &Anchor) -> Option<usize> {
        let wanted = Wanted::new(anchor);
        self.find_exact(&wanted)
            .or_else(|| self.find_similar(&wanted))
    }

    /// Finds the lines of `anchor` only if nothing but their indentation changed.
    pub(crate) fn find_unchanged(&self, anchor: &Anchor) -> Option<usize> {
        self.find_exact(&Wanted::new(anchor))
    }

    fn find_exact(&self, wanted: &Wanted) -> Option<usize> {
        if wanted.code.is_empty() {
            return None;
        }
        let places = (self.bare.windows(wanted.code.len()).enumerate())
            .filter(|(_, lines)| *lines == wanted.code)
            .map(|(row, _)| row)
            .collect();
        let (row, surroundings) = (self.likeliest(places, wanted, |_| 0).into_iter())
            .map(|row| (row, self.surroundings(wanted, row)))
            .max_by(|a, b| {
                (a.1.total_cmp(&b.1)).then(b.0.abs_diff(wanted.row).cmp(&a.0.abs_diff(wanted.row)))
            })?;
        (wanted.is_telling() || surroundings >= SHORT_LINES_AGREE).then_some(row)
    }

    /// The place whose words are most like the wanted ones, preferring one
    /// with the same surroundings. Short lines have too few words for that.
    fn find_similar(&self, wanted: &Wanted) -> Option<usize> {
        if !wanted.is_telling() {
            return None;
        }
        let shared = self.shared_words(wanted);
        let places = shared.keys().copied().collect();
        (self
            .likeliest(places, wanted, |row| shared[&row])
            .into_iter())
        .map(|row| {
            let found: Vec<_> = (self.bare[row..row + wanted.code.len()].iter())
                .flat_map(|line| tokens(line))
                .collect();
            let alike = ratio(&wanted.tokens, &found);
            (row, alike + self.surroundings(wanted, row) / 6.)
        })
        .filter(|(_, score)| *score >= SIMILAR_ENOUGH)
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(row, _)| row)
    }

    /// The number of wanted words in each place that has at least half of them.
    fn shared_words(&self, wanted: &Wanted) -> HashMap<usize, usize> {
        let mut numbers = HashMap::new();
        for word in wanted.tokens.iter().filter(|token| is_word(token)) {
            let next = numbers.len();
            numbers.entry(*word).or_insert(next);
        }
        if numbers.is_empty() {
            return HashMap::new();
        }
        let words: Vec<Vec<usize>> = (self.bare.iter())
            .map(|line| {
                tokens(line)
                    .filter_map(|token| numbers.get(token).copied())
                    .collect()
            })
            .collect();
        // The words of a window of lines that moves down the text.
        let mut counts = vec![0usize; numbers.len()];
        let mut present = 0;
        let mut shared = HashMap::new();
        for (row, line) in words.iter().enumerate() {
            for word in line {
                present += usize::from(counts[*word] == 0);
                counts[*word] += 1;
            }
            let Some(first) = (row + 1).checked_sub(wanted.code.len()) else {
                continue;
            };
            if present * 2 >= numbers.len() {
                shared.insert(first, present);
            }
            for word in &words[first] {
                counts[*word] -= 1;
                present -= usize::from(counts[*word] == 0);
            }
        }
        shared
    }

    /// Up to [`MAX_COMPARED`] of `places`: first those with the most lines
    /// around them in place and the best `rank`, then the nearest ones.
    fn likeliest(
        &self,
        mut places: Vec<usize>,
        wanted: &Wanted,
        rank: impl Fn(usize) -> usize,
    ) -> Vec<usize> {
        if places.len() > MAX_COMPARED {
            let in_place = |row: usize| {
                let above = (wanted.before.iter().rev())
                    .zip(self.bare[..row].iter().rev())
                    .filter(|(wanted, line)| wanted == line);
                let below = (wanted.after.iter())
                    .zip(&self.bare[row + wanted.code.len()..])
                    .filter(|(wanted, line)| wanted == line);
                above.count() + below.count()
            };
            places.sort_by_cached_key(|row| {
                (
                    Reverse(in_place(*row) + rank(*row)),
                    row.abs_diff(wanted.row),
                )
            });
            places.truncate(MAX_COMPARED);
        }
        places
    }

    /// How well the lines above, the lines below and the blocks around the
    /// place at `row` agree with the wanted ones, each as a part of one.
    fn surroundings(&self, wanted: &Wanted, row: usize) -> f32 {
        let before = &self.bare[above(row)];
        let after = &self.bare[self.below(row + wanted.code.len())];
        ratio(&wanted.before, before)
            + ratio(&wanted.after, after)
            + ratio(&wanted.within, &self.within(row))
    }
}

/// The rows remembered above `start`.
fn above(start: usize) -> Range<usize> {
    start.saturating_sub(CONTEXT)..start
}

/// An anchor in the form that is compared.
struct Wanted<'a> {
    row: usize,
    code: Vec<&'a str>,
    before: Vec<&'a str>,
    after: Vec<&'a str>,
    within: Vec<&'a str>,
    tokens: Vec<&'a str>,
}

impl<'a> Wanted<'a> {
    fn new(anchor: &'a Anchor) -> Self {
        fn bare(lines: &[String]) -> Vec<&str> {
            lines.iter().map(|line| line.trim()).collect()
        }
        let code = bare(&anchor.code);
        Self {
            row: anchor.line.saturating_sub(1),
            tokens: code.iter().flat_map(|line| tokens(line)).collect(),
            code,
            before: bare(&anchor.before),
            after: bare(&anchor.after),
            within: bare(&anchor.within),
        }
    }

    /// Whether the lines are long enough to be recognized on their own.
    fn is_telling(&self) -> bool {
        (self.code.iter())
            .flat_map(|line| line.chars())
            .filter(|character| character.is_alphanumeric())
            .nth(TELLING_CHARACTERS - 1)
            .is_some()
    }
}

/// The words of a line and every other character that is not a space.
fn tokens(line: &str) -> impl Iterator<Item = &str> {
    let mut rest = line;
    std::iter::from_fn(move || {
        rest = rest.trim_start();
        let first = rest.chars().next()?;
        let end = if in_word(first) {
            rest.find(|c| !in_word(c)).unwrap_or(rest.len())
        } else {
            first.len_utf8()
        };
        let (token, tail) = rest.split_at(end);
        rest = tail;
        Some(token)
    })
}

fn in_word(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

fn is_word(token: &str) -> bool {
    token.starts_with(in_word)
}

/// The part of both lists that they have in common, in order: 1 when they are
/// equal and 0 when nothing agrees.
fn ratio(a: &[&str], b: &[&str]) -> f32 {
    if a == b {
        return 1.;
    }
    let equal: usize = (capture_diff_slices(Algorithm::Myers, a, b).iter())
        .map(|op| match op {
            DiffOp::Equal { len, .. } => *len,
            _ => 0,
        })
        .sum();
    2. * equal as f32 / (a.len() + b.len()) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "\
struct Queue {
    jobs: Vec<Job>,
}

impl Queue {
    fn push(&mut self, job: Job) {
        let position = self.position_of(&job);
        self.jobs.insert(position, job);
    }

    fn pop(&mut self) -> Option<Job> {
        self.wait_for_a_job();
        self.jobs.pop()
    }
}
";

    /// Remembers `rows` of [`TEXT`] and finds them in `text`, counted from zero.
    fn found(rows: Range<usize>, text: &str) -> Option<usize> {
        let anchor = Source::new(TEXT).anchor(rows);
        Source::new(text).find(&anchor)
    }

    #[test]
    fn lines_are_found_wherever_they_went() {
        assert_eq!(found(6..8, TEXT), Some(6));
        assert_eq!(found(6..8, &format!("use std::fs;\n\n{TEXT}")), Some(8));
        // Into another block, with another indentation.
        let nested = TEXT.replace(
            "        self.jobs.insert(position, job);\n",
            "        if position < 9 {\n            self.jobs.insert(position, job);\n        }\n",
        );
        assert_eq!(found(7..8, &nested), Some(8));
        // Windows line breaks are no difference.
        assert_eq!(found(6..8, &TEXT.replace('\n', "\r\n")), Some(6));
    }

    #[test]
    fn edited_lines_are_recognized_by_what_is_left_of_them() {
        let edited = TEXT
            .replace("position_of(&job)", "position_of(&job, now)")
            .replace("struct Queue {", "/// Jobs in order.\nstruct Queue {");
        assert_eq!(found(6..7, &edited), Some(7));
        let deleted = TEXT.replace("struct Queue {\n    jobs: Vec<Job>,\n}\n", "");
        assert_eq!(found(0..3, &deleted), None);
    }

    #[test]
    fn of_equal_lines_the_ones_among_the_same_lines_are_found() {
        let twice = format!(
            "{}{}",
            TEXT.replace("push", "put").replace("Queue", "Stack"),
            TEXT
        );
        let second = 6 + TEXT.lines().count();
        assert_eq!(found(6..8, &twice), Some(second));
        // A bracket is only recognized by what is around it.
        assert_eq!(found(8..9, &format!("fn new() {{\n}}\n{TEXT}")), Some(10));
        assert_eq!(found(8..9, "fn new() {\n    start()\n}\n"), None);
    }

    #[test]
    fn unchanged_lines_can_be_asked_for() {
        let anchor = Source::new(TEXT).anchor(11..12);
        let edited = TEXT.replace("wait_for_a_job()", "wait_for_a_job(now)");
        assert_eq!(Source::new(TEXT).find_unchanged(&anchor), Some(11));
        assert_eq!(Source::new(&edited).find_unchanged(&anchor), None);
        assert_eq!(Source::new(&edited).find(&anchor), Some(11));
    }

    #[test]
    fn blocks_are_named_by_their_first_lines() {
        let text = "\
impl Queue {
    fn push(
        &mut self,
        job: Job,
    ) -> usize
    where
        Job: Ord,
    {
        if self.full() {
            return 0;
        }
        self.add(job)
    }
}
";
        let within = |row: usize| Source::new(text).anchor(row..row + 1).within;
        assert_eq!(within(9), ["impl Queue {", "{", "if self.full() {"]);
        assert_eq!(within(0), Vec::<String>::new());
        assert_eq!(within(3), ["impl Queue {", "fn push("]);
    }

    #[test]
    fn a_line_is_found_among_thousands_of_similar_ones() {
        let line = |n: usize| format!("    let value_{n} = compute_the_value(input, {n});\n");
        let text: String = (0..20_000).map(line).collect();
        let anchor = Source::new(&text).anchor(12_345..12_346);
        let edited = text.replace("compute_the_value(input, 12345)", "compute(input, 12345)");
        assert_eq!(Source::new(&edited).find(&anchor), Some(12_345));
    }
}
