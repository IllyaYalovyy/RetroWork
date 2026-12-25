//! Takes the changes of an older version out of a text.

use super::{LineChange, follow, line_changes, unchanged_line, undo_changes};

/// `now` without what led from `old` to `new`, which is an older version of it:
/// lines that came then are taken out if they are still there, and lines that
/// went are put in again if they are not back. So the result differs from `now`
/// by what is left of the older changes, and what changed since then stays.
pub fn without_older(old: &str, new: &str, now: &str) -> String {
    let (since, since_old) = (line_changes(new, now), line_changes(old, now));
    let mut left: Vec<LineChange> = Vec::new();
    for LineChange {
        old: went,
        new: came,
    } in line_changes(old, new)
    {
        let still: Vec<_> = (came.clone())
            .filter_map(|line| unchanged_line(&since, line))
            .collect();
        let first = still.first().copied();
        let mut place = first.unwrap_or_else(|| place_after(&since, came.start));
        // Lines that went stand before and behind those of them that are back.
        let mut from = went.start;
        for line in went.start..=went.end {
            let back = (line < went.end).then(|| unchanged_line(&since_old, line));
            if back == Some(None) {
                continue;
            }
            let back = back.flatten();
            let before = back.map_or(place, |back| place.min(back));
            left.push(LineChange {
                old: from..line,
                new: before..before,
            });
            from = line + 1;
            place = back.map_or(place, |back| place.max(back + 1));
        }
        for line in still {
            left.push(LineChange {
                old: went.end..went.end,
                new: line..line + 1,
            });
        }
    }
    left.sort_by_key(|change| (change.new.start, change.new.end));
    match undo_changes(old, now, &left) {
        Some((range, text)) => [&now[..range.start], &text, &now[range.end..]].concat(),
        None => now.to_owned(),
    }
}

/// Where the place before `line` of an older text is after the changes `since`
/// then. What came in there later stands behind it.
fn place_after(since: &[LineChange], line: usize) -> usize {
    match line.checked_sub(1) {
        None => 0,
        Some(last) => match follow(since, last) {
            Ok(last) => last + 1,
            Err(change) => follow(since, line).unwrap_or(change.new.start),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_left_of_an_older_change_can_be_taken_out() {
        let text = |words: &str| {
            let words = words.split_whitespace();
            words.map(|word| format!("{word}\n")).collect::<String>()
        };
        for (old, new, now, expected) in [
            // Only other lines changed since then.
            ("a b c", "a B c", "a B c", "a b c"),
            ("a b c d e", "a B c d e", "0 a B c d E", "0 a b c d E"),
            // Some of its lines were changed or removed again.
            ("a b c", "a x y z c", "a x Y z c", "a b Y c"),
            ("a c", "a x y z c", "a x z c", "a c"),
            ("a b c", "a B c", "a 2 c", "a b 2 c"),
            // What it removed returns to its place.
            ("a b c", "a c", "0 a c", "0 a b c"),
            ("a b c", "a c", "a x c", "a b x c"),
            ("a b c", "a c", "A c", "A b c"),
            ("a b c", "a c", "x", "b x"),
            ("a b", "b", "b", "a b"),
            // Somebody else brought it back, or a part of it.
            ("a b c", "a c", "a b c", "a b c"),
            ("a b c", "a B c", "a b c", "a b c"),
            ("a b c d", "a d", "a c d", "a b c d"),
            ("a b c d", "a d", "a b d", "a b c d"),
            ("a b c", "a B c", "a B x b y", "a x b y"),
            ("a b c", "a x B y c", "a x b y c", "a b c"),
            // One of two equal lines.
            ("a a b", "a b", "a b", "a a b"),
            // A new file.
            ("", "a b", "a x b", "x"),
        ] {
            let result = without_older(&text(old), &text(new), &text(now));
            assert_eq!(result, text(expected), "{old} → {new} → {now}");
        }
        // The line break at the end of a line is a part of it.
        assert_eq!(without_older("a", "a\nb", "a\nb"), "a");
        assert_eq!(without_older("a", "a\nb", "a\nb\nc"), "a\nb\nc");
    }
}
