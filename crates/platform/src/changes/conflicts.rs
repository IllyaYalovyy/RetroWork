//! The places in a text that a merge could not decide. Git writes both versions
//! of such a place into the file, one after the other, between marker lines.

use std::{cmp::Ordering, ops::Range};

use gix_imara_diff::{Algorithm, Diff, InternedInput, sources};

use super::{LineChange, bytes_of, line_changes, line_starts, word_starts};

/// How many signs a marker line starts with.
const MARKER: usize = 7;

/// A place that a merge could not decide, as lines of the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// All of its lines, from the first marker to the last one.
    pub lines: Range<usize>,
    /// What the side that is checked out has there.
    pub ours: Range<usize>,
    /// What both sides started from, if the text tells it.
    pub before: Option<Range<usize>>,
    /// What the side that is merged has there.
    pub theirs: Range<usize>,
}

/// What takes the place of a conflict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    /// What the side that is checked out has there.
    Ours,
    /// What the side that is merged has there.
    Theirs,
    /// The first of these and then the second one.
    Both,
}

/// A text with conflicts beside the one that it is compared with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Merged {
    /// The text that it is compared with. An empty line and what both sides
    /// started from take the place of each conflict there.
    pub old: String,
    /// What changed since then. Each conflict is one change.
    pub changes: Vec<LineChange>,
    /// The conflicts, each with the position of its change.
    pub conflicts: Vec<(usize, Conflict)>,
}

/// Whether `line` is a marker of these signs, which a name may follow.
fn is_marker(line: &str, sign: char) -> bool {
    let name = line.trim_start_matches(sign);
    line.len() - name.len() == MARKER && (name.is_empty() || name.starts_with([' ', '\r']))
}

/// Finds the conflicts in `text`, in order. A marker that lacks the others of its
/// conflict is an ordinary line.
pub fn conflicts(text: &str) -> Vec<Conflict> {
    let mut found = Vec::new();
    let mut open: Option<Conflict> = None;
    let mut in_theirs = false;
    for (at, line) in text.split('\n').enumerate() {
        if is_marker(line, '<') {
            let inside = at + 1..at + 1;
            open = Some(Conflict {
                lines: at..at,
                ours: inside.clone(),
                before: None,
                theirs: inside,
            });
            in_theirs = false;
            continue;
        }
        let Some(conflict) = &mut open else { continue };
        if in_theirs {
            conflict.theirs.end = at;
            if is_marker(line, '>') {
                conflict.lines.end = at + 1;
                found.extend(open.take());
            }
            continue;
        }
        let side = conflict.before.as_mut().unwrap_or(&mut conflict.ours);
        side.end = at;
        if is_marker(line, '=') {
            conflict.theirs = at + 1..at + 1;
            in_theirs = true;
        } else if is_marker(line, '|') && conflict.before.is_none() {
            conflict.before = Some(at + 1..at + 1);
        }
    }
    found
}

/// One edit that puts `version` in the place of all of `conflicts`, which are in
/// order: the bytes of `text` to replace, and what comes there. `None` without
/// conflicts.
pub fn settle(
    text: &str,
    conflicts: &[Conflict],
    version: Version,
) -> Option<(Range<usize>, String)> {
    let starts = line_starts(text);
    let bytes = |lines: &Range<usize>| bytes_of(&starts, lines);
    let start = bytes(&conflicts.first()?.lines).start;
    let (mut at, mut settled) = (start, String::new());
    for conflict in conflicts {
        let place = bytes(&conflict.lines);
        settled.push_str(&text[at..place.start]);
        if version != Version::Theirs {
            settled.push_str(&text[bytes(&conflict.ours)]);
        }
        if version != Version::Ours {
            settled.push_str(&text[bytes(&conflict.theirs)]);
        }
        at = place.end;
    }
    Some((start..at, settled))
}

/// Compares `text`, into which another side was merged, with `old`, the text of the
/// side that is checked out. Both sides started from `before`. Markers that are in
/// the old text, too, do not belong to a conflict.
pub fn compare_merged(old: &str, before: Option<&str>, text: &str) -> Merged {
    let changes = line_changes(old, text);
    let mut found = conflicts(text);
    found.retain(|conflict| {
        (changes.iter()).any(|change| change.new.contains(&conflict.lines.start))
    });
    if found.is_empty() {
        return Merged {
            old: old.to_owned(),
            changes,
            conflicts: Vec::new(),
        };
    }
    let before = before.map(|before| (before, line_starts(before), line_changes(before, old)));
    let (starts, old_starts) = (line_starts(text), line_starts(old));
    let mut merged = Merged::default();
    // The lines of the old text that are taken over, and where the next one goes.
    let (mut taken, mut next) = (0, 0);
    for (change, conflict) in cut(changes, &found) {
        let kept = bytes_of(&old_starts, &(taken..change.old.start));
        merged.old.push_str(&old[kept]);
        next += change.old.start - taken;
        taken = change.old.start;
        let Some(conflict) = conflict else {
            let old = next..next + change.old.len();
            merged.changes.push(LineChange { old, ..change });
            continue;
        };
        let origin = match (&conflict.before, &before) {
            (Some(lines), _) => &text[bytes_of(&starts, lines)],
            (None, Some((before, starts, changes))) => {
                &before[bytes_of(starts, &origin(changes, &change.old))]
            }
            (None, None) => "",
        };
        // Only the end of a text can lack a line break.
        if !merged.old.is_empty() && !merged.old.ends_with('\n') {
            merged.old.push('\n');
        }
        merged.old.push('\n');
        merged.old.push_str(origin);
        let first = next;
        next += 1 + origin.lines().count();
        if !origin.is_empty() && !origin.ends_with('\n') {
            merged.old.push('\n');
        }
        taken = change.old.end;
        (merged.conflicts).push((merged.changes.len(), conflict.clone()));
        merged.changes.push(LineChange {
            old: first..next,
            new: change.new,
        });
    }
    merged
        .old
        .push_str(&old[bytes_of(&old_starts, &(taken..usize::MAX))]);
    merged
}

/// Puts together what both sides made of `before`, unless they changed the same
/// words, or put something else at the same place.
pub fn combine(before: &str, ours: &str, theirs: &str) -> Option<String> {
    merge(before, [ours, theirs], line_edits, &|before, sides| {
        merge(before, sides, word_edits, &|_, _| None)
    })
}

/// The bytes of a text that an edit replaces, and what it puts there.
type Replaced<'a> = (Range<usize>, &'a str);

fn line_edits<'a>(old: &str, new: &'a str) -> Vec<Replaced<'a>> {
    let (old_starts, new_starts) = (line_starts(old), line_starts(new));
    (line_changes(old, new).iter())
        .map(|change| {
            let lines = bytes_of(&new_starts, &change.new);
            (bytes_of(&old_starts, &change.old), &new[lines])
        })
        .collect()
}

fn word_edits<'a>(old: &str, new: &'a str) -> Vec<Replaced<'a>> {
    let (old_starts, new_starts) = (word_starts(old), word_starts(new));
    let input = InternedInput::new(sources::words(old), sources::words(new));
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_no_heuristic(&input);
    diff.hunks()
        .map(|hunk| {
            let bytes = |starts: &[usize], words: Range<u32>| {
                starts[words.start as usize]..starts[words.end as usize]
            };
            let words = bytes(&new_starts, hunk.after);
            (bytes(&old_starts, hunk.before), &new[words])
        })
        .collect()
}

/// Makes the edits of both sides to `before`, as `edits` finds them. `settle` puts
/// together what they made of a part that both changed.
fn merge<'a>(
    before: &str,
    sides: [&'a str; 2],
    edits: impl Fn(&str, &'a str) -> Vec<Replaced<'a>>,
    settle: &dyn Fn(&str, [&str; 2]) -> Option<String>,
) -> Option<String> {
    let mut sides = sides.map(|side| edits(before, side).into_iter().peekable());
    let (mut merged, mut at) = (String::new(), 0);
    loop {
        let next = (sides.iter_mut()).filter_map(|side| Some(side.peek()?.0.clone()));
        let Some(mut part) = next.min_by_key(|bytes| (bytes.start, bytes.end)) else {
            merged.push_str(&before[at..]);
            return Some(merged);
        };
        // Everything that either side did there. Two edits that only meet do not
        // disturb each other, unless both put something at one place.
        let mut made = [Vec::new(), Vec::new()];
        let mut is_complete = false;
        while !is_complete {
            is_complete = true;
            for (side, made) in sides.iter_mut().zip(&mut made) {
                while let Some(edit) =
                    side.next_if(|(bytes, _)| bytes.start < part.end || *bytes == part)
                {
                    part.end = part.end.max(edit.0.end);
                    made.push(edit);
                    is_complete = false;
                }
            }
        }
        merged.push_str(&before[at..part.start]);
        at = part.end;
        let text = |edits: &[Replaced]| {
            let (mut text, mut at) = (String::new(), part.start);
            for (bytes, new) in edits {
                text.push_str(&before[at..bytes.start]);
                text.push_str(new);
                at = bytes.end;
            }
            text + &before[at..part.end]
        };
        let [ours, theirs] = [text(&made[0]), text(&made[1])];
        merged.push_str(&match &made {
            [_, none] if none.is_empty() => ours,
            [none, _] if none.is_empty() => theirs,
            _ if ours == theirs => ours,
            _ => settle(&before[part.clone()], [&ours, &theirs])?,
        });
    }
}

/// The lines of the old text that `lines` of the new one come from. All of a change
/// that they touch belongs to them.
fn origin(changes: &[LineChange], lines: &Range<usize>) -> Range<usize> {
    let above =
        changes.partition_point(|change| change.new.end <= lines.start && !change.touches(lines));
    let end =
        changes.partition_point(|change| change.new.start < lines.end || change.touches(lines));
    let below = |changes: &[LineChange], line: usize| {
        (changes.last()).map_or(line, |change| {
            change.old.end + line.saturating_sub(change.new.end)
        })
    };
    let start = below(&changes[..above], lines.start);
    let first = changes[above..end].first();
    first.map_or(start, |change| start.min(change.old.start))..below(&changes[..end], lines.end)
}

/// Cuts `changes` so that each of `conflicts` is one change. Old lines of a change
/// that is only partly in a conflict stay outside of it.
fn cut(changes: Vec<LineChange>, conflicts: &[Conflict]) -> Vec<(LineChange, Option<&Conflict>)> {
    let mut parts: Vec<(LineChange, Option<&Conflict>)> = Vec::new();
    for LineChange { old, new } in changes {
        let within = (conflicts.iter()).filter(|conflict| {
            let lines = &conflict.lines;
            lines.start < new.end && new.start < lines.end
        });
        let mut pieces = Vec::new();
        let mut at = new.start;
        for conflict in within {
            let lines = &conflict.lines;
            if at < lines.start {
                pieces.push((at..lines.start, None));
            }
            pieces.push((at.max(lines.start)..new.end.min(lines.end), Some(conflict)));
            at = lines.end;
        }
        if at < new.end || pieces.is_empty() {
            pieces.push((at..new.end, None));
        }
        let owner = pieces.iter().position(|(_, conflict)| conflict.is_none());
        let owner = owner.unwrap_or(0);
        for (nth, (new, conflict)) in pieces.into_iter().enumerate() {
            let old = match nth.cmp(&owner) {
                Ordering::Less => old.start..old.start,
                Ordering::Equal => old.clone(),
                Ordering::Greater => old.end..old.end,
            };
            match (conflict, parts.last_mut()) {
                (Some(conflict), Some((part, Some(last)))) if std::ptr::eq(*last, conflict) => {
                    part.old.end = old.end;
                }
                (Some(conflict), _) => {
                    let new = conflict.lines.clone();
                    parts.push((LineChange { old, new }, Some(conflict)));
                }
                (None, _) => parts.push((LineChange { old, new }, None)),
            }
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A text with one line for each word. Signs stand for markers with a name.
    fn text(words: &str) -> String {
        let lines = words.split_whitespace().map(|word| match word {
            "<" | "|" | ">" => format!("{} name\n", word.repeat(MARKER)),
            "=" => format!("{}\n", word.repeat(MARKER)),
            word => format!("{word}\n"),
        });
        lines.collect()
    }

    #[test]
    fn a_conflict_has_the_lines_of_both_sides() {
        let found = conflicts(&text("a < b c = d > e < | f = > g"));
        let [first, second] = &found[..] else {
            panic!("{found:?}")
        };
        assert_eq!(first.lines, 1..7);
        assert_eq!((first.ours.clone(), first.theirs.clone()), (2..4, 5..6));
        assert_eq!(first.before, None);
        assert_eq!(second.lines, 8..13);
        assert_eq!((second.ours.clone(), second.theirs.clone()), (9..9, 12..12));
        assert_eq!(second.before, Some(10..11));

        for no_conflict in ["a = b", "< a b", "< a = b", "a = b > c", "< a > b"] {
            assert_eq!(conflicts(&text(no_conflict)), [], "{no_conflict}");
        }
        // One that began later ends the search for the rest of the one before.
        assert_eq!(conflicts(&text("< a < b = c >"))[0].lines, 2..7);
        // What both sides started from can have conflicts of its own.
        let nested = "<<<<<<< ours\n||||||| before\n<<<<<<<<< one\n=========\n>>>>>>>>> two\n\
                      =======\r\n>>>>>>>\r\n";
        assert_eq!(conflicts(nested)[0].before, Some(2..5));
    }

    #[test]
    fn a_version_takes_the_place_of_a_conflict() {
        let merged = text("a < b | x = c d > e < = f > g");
        let found = conflicts(&merged);
        let settled = |conflicts: &[Conflict], version| {
            let (range, lines) = settle(&merged, conflicts, version).unwrap();
            [&merged[..range.start], &lines, &merged[range.end..]].concat()
        };
        assert_eq!(settled(&found, Version::Ours), text("a b e g"));
        assert_eq!(settled(&found, Version::Theirs), text("a c d e f g"));
        assert_eq!(settled(&found, Version::Both), text("a b c d e f g"));
        let first = settled(&found[..1], Version::Theirs);
        assert_eq!(first, text("a c d e < = f > g"));
        assert_eq!(settle(&merged, &[], Version::Ours), None);
    }

    #[test]
    fn changes_of_both_sides_are_put_together() {
        for (before, ours, theirs, expected) in [
            // Each side changed another line.
            ("a b c", "A b c", "a b C", Some("A b C")),
            ("a b", "A b", "a b c", Some("A b c")),
            ("a b c", "b c", "a b c d", Some("b c d")),
            // Both did the same, and one of them some more.
            ("a b c", "a B c", "a B C", Some("a B C")),
            ("a b", "a b", "x a b", Some("x a b")),
            // Both changed one line, or put something at one place.
            ("a b c", "a x c", "a y c", None),
            ("a b", "a x b", "a y b", None),
            ("a b", "a", "a x", None),
        ] {
            let combined = combine(&text(before), &text(ours), &text(theirs));
            assert_eq!(combined, expected.map(text), "{ours} and {theirs}");
        }
        let (before, ours) = ("call(first, second);\n", "call(first, last);\n");
        let combined = combine(before, ours, "run(first, second);\n");
        assert_eq!(combined.as_deref(), Some("run(first, last);\n"));
        assert_eq!(combine(before, ours, "call(first, third);\n"), None);
    }

    #[test]
    fn a_conflict_stands_beside_what_both_sides_started_from() {
        let old_lines = |words: &str| text(words).replace("<<<<<<< name\n", "\n");
        for (before, ours, merged, old, changes) in [
            // One line that both changed, below one that only the other side has.
            (
                "a x c",
                "a b c",
                "n a < b = d > c",
                "a < x c",
                vec![(0..0, 0..1), (1..3, 2..7)],
            ),
            // Both sides put something else at the same place.
            ("a c", "a b c", "a < b = d > c", "a < c", vec![(1..2, 1..6)]),
            // Our side took the line out, and theirs changed it.
            ("a x c", "a c", "a < = d > c", "a < x c", vec![(1..3, 1..5)]),
            // The user went on typing above and below the markers.
            (
                "a x c",
                "a b c",
                "a t < b = d > u",
                "a < x c",
                vec![(1..1, 1..2), (1..3, 2..7), (3..4, 7..8)],
            ),
            // Theirs changed more lines there than ours did.
            (
                "a x y c",
                "a b y c",
                "a < b y = d > c",
                "a < x y c",
                vec![(1..4, 1..7)],
            ),
            // One conflict follows the other.
            (
                "a x y c",
                "a c",
                "a < = d > < = e > c",
                "a < x y < x y c",
                vec![(1..4, 1..5), (4..7, 5..9)],
            ),
        ] {
            let found = compare_merged(&text(ours), Some(&text(before)), &text(merged));
            assert_eq!(found.old, old_lines(old), "{merged}");
            let expected = (changes.into_iter()).map(|(old, new)| LineChange { old, new });
            assert_eq!(found.changes, expected.collect::<Vec<_>>(), "{merged}");
            for (change, conflict) in &found.conflicts {
                assert_eq!(found.changes[*change].new, conflict.lines, "{merged}");
            }
        }
    }

    #[test]
    fn a_file_that_shows_markers_has_no_conflict_there() {
        let old = text("a < b = c > d");
        let found = compare_merged(&old, None, &text("a < b = c > e < f = g >"));
        assert_eq!(found.conflicts.len(), 1);
        assert_eq!(found.conflicts[0].1.lines, 7..12);
        let found = compare_merged(&old, None, &text("a < B = c > d"));
        assert_eq!((found.conflicts, found.old), (Vec::new(), old));
    }
}
