//! Finds code that changes only took to another place: lines that are gone in
//! one place and came in another one, in the same file or in another.

use std::{
    collections::{HashMap, VecDeque},
    ops::Range,
};

use super::{LineChange, bytes_of, line_starts, word_changes};

/// The fewest letters and digits in code that moved. Shorter code is often
/// alike by chance.
const MIN_LETTERS: usize = 50;
/// The fewest lines of it that have any.
const MIN_LINES: usize = 2;
/// The most lines that were edited, added or removed between two parts of code
/// that moved together.
const MAX_GAP: usize = 3;
/// A line that is gone in more places than this tells nothing.
const MAX_PLACES: usize = 40;
/// With more changed lines than this, nothing is looked for.
const MAX_LINES: usize = 40_000;

/// The two texts of a file and what changed between them.
#[derive(Clone, Copy, Debug)]
pub struct ChangedText<'a> {
    /// The text before.
    pub old: &'a str,
    /// The text after.
    pub new: &'a str,
    /// The changes that lead from one to the other.
    pub changes: &'a [LineChange],
}

/// Code that went from one place to another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Move {
    /// The position of the file where it was.
    pub from: usize,
    /// The position of the file where it is.
    pub to: usize,
    /// Its lines, from the old text of the first file to the new text of the
    /// second one. The two sides of a run have as many lines, which differ in
    /// their indentation at most. What is between two runs was edited.
    runs: Vec<LineChange>,
}

/// A line that moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MovedLine {
    /// Its number, counted from zero.
    pub line: usize,
    /// The line in the other place that stands for it.
    pub other: usize,
    /// What was edited on the way, in bytes of the line.
    pub edited: Vec<Range<usize>>,
}

impl Move {
    /// The lines that moved, in the old text of the first file and in the new
    /// text of the second one. Among them are those that were edited on the
    /// way, unless too little is left of them.
    pub fn lines(&self, old: &str, new: &str) -> [Vec<MovedLine>; 2] {
        let moved = |line, other| MovedLine {
            line,
            other,
            edited: Vec::new(),
        };
        let (gone, came) = (self.runs.iter())
            .flat_map(|run| run.old.clone().zip(run.new.clone()))
            .map(|(old, new)| (moved(old, new), moved(new, old)))
            .unzip();
        let mut sides: [Vec<_>; 2] = [gone, came];
        let between = |pair: &[LineChange]| LineChange {
            old: pair[0].old.end..pair[1].old.start,
            new: pair[0].new.end..pair[1].new.start,
        };
        let edits: Vec<_> = self.runs.windows(2).map(between).collect();
        if edits.is_empty() {
            return sides;
        }
        let words = word_changes(old, new, &edits);
        let starts = [line_starts(old), line_starts(new)];
        for LineChange { old, new } in edits {
            let edited = [
                edited_lines(&starts[0], &old, &new, &words.old),
                edited_lines(&starts[1], &new, &old, &words.new),
            ];
            if edited.iter().flatten().any(|line| !line.edited.is_empty()) {
                for (side, lines) in sides.iter_mut().zip(edited) {
                    side.extend(lines);
                }
            }
        }
        for side in &mut sides {
            side.sort_by_key(|moved| moved.line);
        }
        sides
    }
}

/// Each of `lines` with those of the changed `words` that it has. The lines of
/// the text start at `starts`. In the other place, `others` stand for them.
fn edited_lines(
    starts: &[usize],
    lines: &Range<usize>,
    others: &Range<usize>,
    words: &[Range<usize>],
) -> Vec<MovedLine> {
    let line = |line| {
        let bytes = bytes_of(starts, &(line..line + 1));
        let within = |word: &Range<usize>| {
            let (start, end) = (word.start.max(bytes.start), word.end.min(bytes.end));
            (start < end).then(|| start - bytes.start..end - bytes.start)
        };
        MovedLine {
            line,
            other: (others.start + (line - lines.start)).min(others.end),
            edited: words.iter().filter_map(within).collect(),
        }
    };
    lines.clone().map(line).collect()
}

/// What was edited in `lines` of `text` on their way, in bytes of the text.
pub fn edited_words<'a>(
    text: &str,
    lines: impl IntoIterator<Item = &'a MovedLine>,
) -> Vec<Range<usize>> {
    let edited = lines.into_iter().filter(|moved| !moved.edited.is_empty());
    let mut edited = edited.peekable();
    if edited.peek().is_none() {
        return Vec::new();
    }
    let starts = line_starts(text);
    let words = |moved: &'a MovedLine| {
        let start = starts[moved.line.min(starts.len() - 1)];
        let words = moved.edited.iter();
        words.map(move |word| start + word.start..start + word.end)
    };
    edited.flat_map(words).collect()
}

/// The lines of one side that changed and are not known to have moved yet,
/// without the blank space around them.
struct Side<'a>(Vec<Option<&'a str>>);

impl<'a> Side<'a> {
    fn new(text: &'a str, changed: impl Iterator<Item = &'a Range<usize>>) -> Self {
        let starts = line_starts(text);
        let mut open = vec![None; starts.len() - 1];
        for line in changed.cloned().flatten() {
            if let Some(open) = open.get_mut(line) {
                *open = Some(text[starts[line]..starts[line + 1]].trim());
            }
        }
        Self(open)
    }

    fn line(&self, line: usize) -> Option<&'a str> {
        *self.0.get(line)?
    }
}

fn letters(line: &str) -> usize {
    line.chars().filter(|c| c.is_alphanumeric()).count()
}

/// Looks for the lines that moved from the text `gone` to the text `came`.
struct Pair<'s, 'a> {
    gone: &'s Side<'a>,
    came: &'s Side<'a>,
}

impl Pair<'_, '_> {
    /// Whether both lines are open and say the same.
    fn is_same(&self, old: usize, new: usize) -> bool {
        let line = self.came.line(new);
        line.is_some() && line == self.gone.line(old)
    }

    /// Whether they also have a word or a number.
    fn is_telling(&self, old: usize, new: usize) -> bool {
        self.is_same(old, new) && (self.came.line(new)).is_some_and(|line| letters(line) > 0)
    }

    /// The run of lines within `room` that say the same around the lines `old`
    /// and `new`, which do and are not blank. It does not begin or end with a
    /// blank line.
    fn run(&self, old: usize, new: usize, room: LineChange) -> LineChange {
        let above = (old - room.old.start).min(new - room.new.start);
        let above = (1..=above).take_while(|step| self.is_same(old - step, new - step));
        let below = (room.old.end - old).min(room.new.end - new);
        let below = (1..below).take_while(|step| self.is_same(old + step, new + step));
        let is_blank = |line| self.came.line(line) == Some("");
        let (mut above, mut below) = (above.count(), below.count());
        while is_blank(new - above) {
            above -= 1;
        }
        while is_blank(new + below) {
            below -= 1;
        }
        LineChange {
            old: old - above..old + below + 1,
            new: new - above..new + below + 1,
        }
    }

    /// The run around the lines `old` and `new`, which say the same, and those
    /// near it that only a few other lines are between.
    fn runs(&self, old: usize, new: usize) -> Vec<LineChange> {
        // The nearest lines first.
        let steps = || {
            (0..=2 * MAX_GAP)
                .flat_map(|both| (0..=both).map(move |old| (old, both - old)))
                .filter(|(old, new)| *old <= MAX_GAP && *new <= MAX_GAP)
        };
        let ends = (self.gone.0.len(), self.came.0.len());
        let room = LineChange {
            old: 0..ends.0,
            new: 0..ends.1,
        };
        let first = self.run(old, new, room);
        let mut room = LineChange {
            old: 0..first.old.start,
            new: 0..first.new.start,
        };
        let mut runs = VecDeque::from([first]);
        while let Some((old, new)) = steps().find_map(|(old, new)| {
            let old = room.old.end.checked_sub(old + 1)?;
            let new = room.new.end.checked_sub(new + 1)?;
            self.is_telling(old, new).then_some((old, new))
        }) {
            let next = self.run(old, new, room.clone());
            (room.old.end, room.new.end) = (next.old.start, next.new.start);
            runs.push_front(next);
        }
        let last = &runs[runs.len() - 1];
        let mut room = LineChange {
            old: last.old.end..ends.0,
            new: last.new.end..ends.1,
        };
        while let Some((old, new)) = (steps())
            .map(|(old, new)| (room.old.start + old, room.new.start + new))
            .find(|(old, new)| self.is_telling(*old, *new))
        {
            let next = self.run(old, new, room.clone());
            (room.old.start, room.new.start) = (next.old.end, next.new.end);
            runs.push_back(next);
        }
        runs.into()
    }

    /// The letters and digits in the lines of `runs`, or `None` if there is too
    /// little text for code that moved.
    fn letters(&self, runs: &[LineChange]) -> Option<usize> {
        let lines = runs.iter().flat_map(|run| run.new.clone());
        let lines = lines.filter_map(|line| self.came.line(line));
        let letters = lines.map(letters).filter(|letters| *letters > 0);
        let count = letters.clone().count();
        Some(letters.sum()).filter(|sum| count >= MIN_LINES && *sum >= MIN_LETTERS)
    }
}

/// Finds the lines that changes took out of one of `files` and put into another
/// one, or into another place of the same file. Blank space around a line does
/// not count. Code that stayed within its change, such as a block that got an
/// `if` around it, is found as well. No line is part of two moves.
pub fn moves(files: &[ChangedText<'_>]) -> Vec<Move> {
    let changes = files.iter().flat_map(|file| file.changes);
    let lines = changes.map(|change| change.old.len() + change.new.len());
    if lines.sum::<usize>() > MAX_LINES {
        return Vec::new();
    }
    let mut gone: Vec<_> = (files.iter())
        .map(|file| Side::new(file.old, file.changes.iter().map(|change| &change.old)))
        .collect();
    let mut came: Vec<_> = (files.iter())
        .map(|file| Side::new(file.new, file.changes.iter().map(|change| &change.new)))
        .collect();
    let mut places = HashMap::<&str, Vec<(usize, usize)>>::new();
    for (file, side) in gone.iter().enumerate() {
        for (line, text) in side.0.iter().enumerate() {
            if let Some(text) = text.filter(|text| letters(text) > 0) {
                places.entry(text).or_default().push((file, line));
            }
        }
    }

    let mut moves = Vec::new();
    for to in 0..files.len() {
        for line in 0..came[to].0.len() {
            let known = came[to].line(line).and_then(|text| places.get(text));
            let known = known.filter(|places| places.len() <= MAX_PLACES);
            let found = known.into_iter().flatten().filter_map(|&(from, old)| {
                let (gone, came) = (&gone[from], &came[to]);
                let pair = Pair { gone, came };
                let runs = pair.is_same(old, line).then(|| pair.runs(old, line))?;
                Some((pair.letters(&runs)?, from, runs))
            });
            // The place with the most text in common counts, and of equal ones
            // the first.
            let best = found.reduce(|best, next| if next.0 > best.0 { next } else { best });
            let Some((_, from, runs)) = best else {
                continue;
            };
            for run in &runs {
                gone[from].0[run.old.clone()].fill(None);
                came[to].0[run.new.clone()].fill(None);
            }
            moves.push(Move { from, to, runs });
        }
    }
    moves
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::line_changes;

    const PARSE: &str = "\
/// Reads a number that may have spaces around it.
fn parse(text: &str) -> Option<u32> {
    let number = text.trim();
    number.parse().ok()
}
";

    /// The moves among files, each as `file:lines→file:lines`. What was edited
    /// on the way follows a line in brackets.
    fn found(files: &[(&str, &str)]) -> Vec<String> {
        let changes: Vec<_> = (files.iter())
            .map(|(old, new)| line_changes(old, new))
            .collect();
        let texts: Vec<_> = (files.iter().zip(&changes))
            .map(|((old, new), changes)| ChangedText { old, new, changes })
            .collect();
        let side = |file: usize, text: &str, lines: &[MovedLine]| {
            let lines = lines.iter().map(|moved| {
                let words = edited_words(text, [moved]);
                let words: Vec<_> = words.into_iter().map(|word| &text[word]).collect();
                match words.join("|") {
                    words if words.is_empty() => moved.line.to_string(),
                    words => format!("{}[{words}]", moved.line),
                }
            });
            format!("{file}:{}", lines.collect::<Vec<_>>().join(","))
        };
        (moves(&texts).iter())
            .map(|found| {
                let (old, new) = (files[found.from].0, files[found.to].1);
                let [gone, came] = found.lines(old, new);
                let (gone, came) = (side(found.from, old, &gone), side(found.to, new, &came));
                format!("{gone}→{came}")
            })
            .collect()
    }

    #[test]
    fn code_is_found_in_its_new_place() {
        let rest = "struct One;\n\nstruct Two;\n\nstruct Three;\n\nstruct Four;\n";
        // In another file, and deeper than before.
        let inside = PARSE.replace('\n', "\n    ");
        let module = format!("mod parser {{\n    {}}}\n", inside.trim_end_matches(' '));
        assert_eq!(
            found(&[(&format!("{rest}{PARSE}"), rest), ("", &module)]),
            ["0:7,8,9,10,11→1:1,2,3,4,5"]
        );
        // In another place of the file.
        assert_eq!(
            found(&[(&format!("{PARSE}{rest}"), &format!("{rest}{PARSE}"))]),
            ["0:0,1,2,3,4→0:7,8,9,10,11"]
        );
        // There once, although it is in two places now.
        let twice = format!("{PARSE}\n{PARSE}");
        assert_eq!(
            found(&[(PARSE, ""), ("", &twice)]),
            ["0:0,1,2,3,4→1:0,1,2,3,4"]
        );
    }

    #[test]
    fn what_was_edited_on_the_way_is_told() {
        let edited = PARSE.replace("text.trim()", "text.trim_start()");
        assert_eq!(
            found(&[(PARSE, ""), ("", &edited)]),
            ["0:0,1,2[trim],3,4→1:0,1,2[trim_start],3,4"]
        );
        // Each line leads to the one that stands for it in the other place.
        let texts = [(PARSE, ""), ("", &format!("\n{edited}"))];
        let changes = texts.map(|(old, new)| line_changes(old, new));
        let files = [0, 1].map(|file| ChangedText {
            old: texts[file].0,
            new: texts[file].1,
            changes: &changes[file],
        });
        let sides = moves(&files)[0].lines(PARSE, texts[1].1);
        let others = sides.map(|side| side.iter().map(|moved| moved.other).collect::<Vec<_>>());
        assert_eq!(others, [[1, 2, 3, 4, 5], [0, 1, 2, 3, 4]]);
        // A line that is new is not part of what moved.
        let longer = PARSE.replace("    number.parse", "    log(number);\n    number.parse");
        assert_eq!(
            found(&[(PARSE, ""), ("", &longer)]),
            ["0:0,1,2,3,4→1:0,1,2,4,5"]
        );
        assert_eq!(
            found(&[(&longer, ""), ("", PARSE)]),
            ["0:0,1,2,4,5→1:0,1,2,3,4"]
        );
        // A line that is there twice is taken once.
        let line = "    let number = text.trim();\n";
        let twice = PARSE.replace(line, &line.repeat(2));
        assert_eq!(
            found(&[(&twice, ""), ("", PARSE)]),
            ["0:0,1,2,4,5→1:0,1,2,3,4"]
        );
        // The search may meet the end of the code first.
        let other = PARSE.replace("Reads a number that may have spaces", "See above");
        assert_eq!(found(&[(PARSE, ""), ("", &other)]), ["0:1,2,3,4→1:1,2,3,4"]);
    }

    #[test]
    fn a_block_that_was_only_indented_is_found_in_its_change() {
        let body = "    open_the_file(&path);\n\n    read_the_first_lines(&path);\n    close_the_file_again();\n";
        let deeper = body.replace("    ", "        ");
        let old = format!("fn main() {{\n{body}}}\n");
        let new = format!("fn main() {{\n    if ready {{\n{deeper}    }}\n}}\n");
        // The blank line did not change.
        assert_eq!(found(&[(&old, &new)]), ["0:1,3,4→0:2,4,5"]);
    }

    #[test]
    fn short_or_common_code_does_not_count() {
        let long = format!("let sum = {};\n", "value + ".repeat(20));
        for text in ["    }\n}\n", "if done {\n    return None;\n}\n", &long] {
            assert!(found(&[(text, ""), ("", text)]).is_empty(), "{text}");
        }
        let many = PARSE.repeat(MAX_PLACES + 1);
        assert!(found(&[(&many, ""), ("", PARSE)]).is_empty());
        assert!(found(&[]).is_empty());
        let many = "x\n".repeat(MAX_LINES);
        assert!(found(&[(PARSE, ""), ("", PARSE), ("", &many)]).is_empty());
    }
}
