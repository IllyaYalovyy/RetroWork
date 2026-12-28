//! Keeping comments on their lines while the text changes.
//!
//! Two versions of a document are compared, so it does not matter how the
//! text changed: by typing, undo, a refactoring or a reload from disk. A
//! comment whose lines were deleted comes back with them, for example when the
//! deletion is undone or when the cut lines are pasted elsewhere.

use std::ops::Range;

use retrowork_platform::changes::{MovedRows, rows_text};
use ropey::{LineType, Rope};
use serde::{Deserialize, Serialize};

use crate::anchor::{Anchor, CONTEXT, Source};

/// Where the lines of a comment are in a text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Place {
    /// On these rows, counted from zero. There is at least one.
    At(Range<usize>),
    /// Not in the text.
    Gone {
        /// What to look for in text that is added.
        lines: Anchor,
        /// Whether they were deleted from the text while it was open.
        deleted: bool,
    },
}

impl Place {
    pub(crate) fn rows(&self) -> Option<&Range<usize>> {
        match self {
            Self::At(rows) => Some(rows),
            Self::Gone { .. } => None,
        }
    }
}

/// Moves `places` from the text `old` to the text `new`.
pub(crate) fn follow<'a>(old: &Rope, new: &Rope, places: impl Iterator<Item = &'a mut Place>) {
    let Some(changes) = MovedRows::between(old, new) else {
        return;
    };
    let mut replaced = Vec::new();
    for place in places {
        match place {
            Place::Gone { lines, .. } => {
                if let Some(rows) = restored(&changes, new, lines) {
                    *place = Place::At(rows);
                }
            }
            Place::At(rows) => match changes.moved(rows) {
                Ok(moved) => *rows = moved,
                Err(rest) => replaced.push((place, rest)),
            },
        }
    }
    if replaced.is_empty() {
        return;
    }
    let text = old.to_string();
    let source = Source::new(&text);
    for (place, rest) in replaced {
        let Place::At(rows) = place else { continue };
        let lines = source.anchor(rows.clone());
        *place = match restored(&changes, new, &lines) {
            Some(rows) => Place::At(rows),
            None if rest.is_empty() => Place::Gone {
                lines,
                deleted: true,
            },
            None => Place::At(rest),
        };
    }
}

/// Where the changes that led to `text` added the lines of `anchor`, unchanged.
fn restored(changes: &MovedRows<'_>, text: &Rope, anchor: &Anchor) -> Option<Range<usize>> {
    let (count, changed) = (anchor.code.len(), changes.changed());
    let around = count + CONTEXT;
    let rows = changed.start.saturating_sub(around)
        ..(changed.end + around).min(text.len_lines(LineType::LF));
    let start = rows.start + Source::new(&rows_text(text, &rows)).find_unchanged(anchor)?;
    let found = start..start + count;
    (found.start < changed.end && found.end > changed.start).then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "\
fn first() {
    let answer = compute_the_answer();
    report(answer);
}

fn second() {
    let question = remember_the_question();
    repeat(question);
}
";

    /// Moves the comment on `rows` of [`TEXT`] through versions of the text.
    fn through<const N: usize>(rows: Range<usize>, versions: [&str; N]) -> [Place; N] {
        let mut place = Place::At(rows);
        let mut old = Rope::from_str(TEXT);
        versions.map(|text| {
            let new = Rope::from_str(text);
            follow(&old, &new, std::iter::once(&mut place));
            old = new;
            place.clone()
        })
    }

    #[test]
    fn edits_elsewhere_move_a_comment_with_its_lines() {
        let above = TEXT.replace("fn second", "/// Asks.\nfn second");
        let both = above.replace("fn first() {\n", "");
        let below = both.replace("repeat(question);", "repeat(question);\n    wait();");
        assert_eq!(
            through(6..7, [&above, &both, &below]),
            [7..8, 6..7, 6..7].map(Place::At)
        );
    }

    #[test]
    fn a_comment_grows_and_shrinks_with_its_lines() {
        let inside = TEXT.replace("report(answer);", "report(answer);\n    log(answer);");
        let shorter = inside.replace("    let answer = compute_the_answer();\n", "");
        let split = shorter.replace("report(answer);", "report(\n        answer,\n    );");
        assert_eq!(
            through(0..4, [&inside, &shorter, &split]),
            [0..5, 0..4, 0..6].map(Place::At)
        );
        // Lines added right above or below are not a part of the comment.
        let around = TEXT.replace(
            "    report(answer);\n",
            "    prepare();\n    report(answer);\n    finish();\n",
        );
        assert_eq!(through(2..3, [&around]), [Place::At(3..4)]);
    }

    #[test]
    fn typing_in_a_commented_line_keeps_the_comment() {
        let typed = TEXT.replace("report(answer)", "report(answer, now)");
        let cut = typed.replace(
            "    report(answer, now);\n",
            "    report(\n        answer, now);\n",
        );
        let rewritten = cut.replace("    report(\n        answer, now);\n", "    x\n");
        assert_eq!(
            through(2..3, [&typed, &cut, &rewritten]),
            [2..3, 2..4, 2..3].map(Place::At)
        );
    }

    #[test]
    fn a_comment_returns_with_deleted_lines() {
        let line = "    let question = remember_the_question();\n";
        let without = TEXT.replace(line, "");
        let edited = without.replace("fn first() {", "fn first() {\n    start();");
        let pasted = edited.replace("fn first() {\n", &format!("fn first() {{\n{line}"));
        let [deleted, still, moved] = through(6..7, [&without, &edited, &pasted]);
        assert!(
            matches!(&deleted, Place::Gone { lines, deleted: true } if lines.code == [line.trim_end()])
        );
        assert_eq!(still, deleted);
        assert_eq!(moved, Place::At(1..2));
        assert_eq!(through(6..7, [&without, TEXT])[1], Place::At(6..7));
        // A short line is only recognized among the lines it was between.
        let open = TEXT.replacen("}\n", "", 1);
        let elsewhere = format!("{open}}}\n");
        let [_, elsewhere, back] = through(3..4, [&open, &elsewhere, TEXT]);
        assert!(matches!(elsewhere, Place::Gone { .. }));
        assert_eq!(back, Place::At(3..4));
    }

    #[test]
    fn a_comment_follows_lines_that_trade_places() {
        let (first, second) = TEXT.split_once("\n\n").unwrap();
        let swapped = format!("{second}\n{first}\n");
        assert_eq!(through(1..3, [&swapped]), [Place::At(6..8)]);
        assert_eq!(through(6..8, [&swapped]), [Place::At(1..3)]);
    }

    #[test]
    fn differences_inside_a_character_are_whole_lines() {
        let mut place = Place::At(1..2);
        // The two letters share their first byte, the two signs their last.
        for (old, new) in [
            ("a\n\u{e9}\nb", "a\n\u{e8}\nb"),
            ("a\n\u{e9}\nb", "a\n\u{129}\nb"),
        ] {
            let (old, new) = (Rope::from_str(old), Rope::from_str(new));
            follow(&old, &new, std::iter::once(&mut place));
            assert_eq!(place, Place::At(1..2));
        }
    }
}
