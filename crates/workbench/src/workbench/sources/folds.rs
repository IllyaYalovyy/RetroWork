//! Which lines of a source can be folded, and which of them are.
//!
//! A language server tells the ranges for one state of the text. Until it does,
//! those of the grammar are used, and after an edit the last ones that the
//! editor moved with the text. Comments of several lines are put together here,
//! because the grammar takes each line for a comment of its own.
//!
//! The editor opens what is folded next to an edit, and what a new list of ranges
//! leaves out. It gets both back before it lays out its lines.

use std::{cell::RefCell, cmp::Reverse, ops::Range, rc::Rc};

use gpui::{
    App, Context, Entity, IntoElement, Styled as _, canvas,
    component::{
        Rope,
        input::{EditorState, FoldRange, InputEdit, RopeExt as _},
    },
};
use retrowork_platform::LineComment;

/// The ranges of a language server for the text of the editor.
type Served = Rc<[Range<usize>]>;

/// What is known about the folds of one editor. The first and the last line of a
/// [`FoldRange`] stay in view.
#[derive(Default)]
pub(super) struct Folds {
    /// What the user folded, at its lines in `text`.
    folded: Vec<FoldRange>,
    text: Rope,
    /// Whether the text was edited since the editor last had these folds.
    edited: bool,
    served: Option<Served>,
    /// What the editor was last told it can fold.
    offered: Vec<FoldRange>,
}

impl Folds {
    /// Moves what is folded with the edits of one batch, each of which comes with
    /// the text after it. Hidden lines that change are shown.
    pub(super) fn follow(&mut self, edits: &[(InputEdit, Rope)]) {
        let Some((_, text)) = edits.last().filter(|(_, text)| *text != self.text) else {
            return;
        };
        for (edit, _) in edits {
            self.folded = (self.folded.iter())
                .filter_map(|fold| moved(*fold, edit))
                .collect();
        }
        self.text = text.clone();
        self.edited = true;
    }

    /// Offers the ranges in `served`, or else those that `state` knows, and folds
    /// again what the user folded. Lines that start with a `comment` are put together.
    fn settle(
        &mut self,
        served: Option<Served>,
        comment: Option<LineComment>,
        state: &mut EditorState,
        cx: &mut Context<EditorState>,
    ) {
        let is_same_text = self.text == *state.text();
        let is_same_answer = match (&self.served, &served) {
            (Some(old), Some(new)) => Rc::ptr_eq(old, new),
            (old, new) => old.is_none() && new.is_none(),
        };
        let shown = state.display_map().folded_ranges();
        let known = state.fold_candidates();
        if is_same_text
            && is_same_answer
            && !self.edited
            && known == self.offered
            && shown == self.folded
        {
            return;
        }
        if !self.edited {
            // The user can only open what the editor still offers to fold.
            let is_lost = |fold: &FoldRange| {
                is_same_text
                    && known
                        .iter()
                        .all(|other| other.start_line != fold.start_line)
            };
            self.folded.retain(is_lost);
            self.folded.extend(shown);
            self.folded.sort_by_key(|fold| fold.start_line);
        }
        let text = state.text();
        let mut offered = match &served {
            Some(served) => served_ranges(served, comment, text),
            None => with_comments(known, comment, text),
        };
        offered.extend(&self.folded);
        offered.retain(|fold| fold.start_line + 1 < fold.end_line);
        offered.sort_by_key(|fold| (fold.start_line, Reverse(fold.end_line)));
        offered.dedup_by_key(|fold| fold.start_line);
        let (is_new, is_open) = (known != offered, shown != self.folded);
        self.text = text.clone();
        if is_open {
            // Each keeps the lines it had, so that none disappear under the caret.
            state.apply_highlighter_fold_candidates(self.folded.clone(), cx);
            state.fold_all(cx);
        }
        if is_new || is_open {
            state.apply_highlighter_fold_candidates(offered.clone(), cx);
        }
        self.offered = offered;
        self.served = served;
        self.edited = false;
    }
}

/// Keeps the `folds` of `input`. This element comes before the editor in the same
/// parent, so it has its turn after the editor looked for ranges in its syntax
/// tree, and before it lays out its lines.
pub(super) fn keep(
    folds: &Rc<RefCell<Folds>>,
    served: Option<Served>,
    comment: Option<LineComment>,
    input: &Entity<EditorState>,
) -> impl IntoElement + use<> {
    let (folds, input) = (folds.clone(), input.clone());
    canvas(
        move |_, _, cx: &mut App| {
            input.update(cx, |state, cx| {
                folds.borrow_mut().settle(served, comment, state, cx)
            });
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_0()
}

/// Where `fold` is after `edit`, or `None` if that changed what it hides.
fn moved(fold: FoldRange, edit: &InputEdit) -> Option<FoldRange> {
    let first = edit.start_position.row;
    let (last, now) = (edit.old_end_position.row, edit.new_end_position.row);
    if first >= fold.end_line {
        return Some(fold);
    }
    // What follows a line break in the first line is no longer in that line.
    let is_split = first == fold.start_line && now > last && edit.start_position.column > 0;
    if last > fold.start_line || is_split {
        return None;
    }
    Some(FoldRange::new(
        fold.start_line - last + now,
        fold.end_line - last + now,
    ))
}

/// Whether `line` is in `fold`. Its last line is only if it closes the bracket at
/// the end of the first one. Otherwise that is what follows the fold.
pub(in crate::workbench) fn is_around(fold: &FoldRange, line: usize, text: &Rope) -> bool {
    (fold.start_line..fold.end_line).contains(&line)
        || line == fold.end_line && is_closed(text, fold.start_line, line)
}

/// Whether the line `last` starts with the bracket that closes what the line
/// `first` ends with.
fn is_closed(text: &Rope, first: usize, last: usize) -> bool {
    if last >= text.lines_len() {
        return false;
    }
    let line = |row| text.slice_line(row).to_string();
    let opened = line(first).trim_end().chars().next_back();
    let closed = line(last).trim_start().chars().next();
    matches!(
        (opened, closed),
        (Some('('), Some(')')) | (Some('['), Some(']')) | (Some('{'), Some('}'))
    )
}

/// The lines of the ranges in `served`. The last one of a range stays in view if
/// it closes what the first one opens, or if other code follows on it.
fn served_ranges(
    served: &[Range<usize>],
    comment: Option<LineComment>,
    text: &Rope,
) -> Vec<FoldRange> {
    (served.iter())
        .filter(|range| range.end <= text.len())
        .map(|range| {
            let first = text.offset_to_point(range.start).row;
            let last = text.offset_to_point(range.end).row;
            let rest = text
                .slice(range.end..text.line_end_offset(last))
                .to_string();
            let rest = rest.trim_start_matches([' ', '\t', '\r', ',', ';']);
            let is_comment = comment.is_some_and(|comment| comment.start_of(rest).is_some());
            let is_shared = !rest.is_empty() && !is_comment;
            let stays = is_shared || is_closed(text, first, last);
            FoldRange::new(first, last + usize::from(!stays))
        })
        .collect()
}

/// The ranges in `known`, with one for each block of comments in place of those
/// for its lines.
fn with_comments(known: &[FoldRange], comment: Option<LineComment>, text: &Rope) -> Vec<FoldRange> {
    let blocks = comment.map_or_else(Vec::new, |comment| comment_blocks(text, comment));
    let is_of_comment = |fold: &FoldRange| {
        let next = blocks.partition_point(|block| block.start_line <= fold.start_line);
        (next.checked_sub(1).map(|index| blocks[index])).is_some_and(|block| {
            // A longer one, such as a named region, only starts with a comment.
            fold.start_line < block.end_line && fold.end_line <= block.end_line + 1
        })
    };
    let others = known.iter().copied().filter(|fold| !is_of_comment(fold));
    others.chain(blocks.iter().copied()).collect()
}

/// The blocks of lines in `text` that start with a `comment`, also those of one line.
/// Documentation is not in one block with other comments.
fn comment_blocks(text: &Rope, comment: LineComment) -> Vec<FoldRange> {
    let kind = |row: usize| {
        let line = text.slice_line(row);
        let signs = line.chars().skip_while(|sign| sign.is_whitespace());
        // Most lines are code, which is not copied.
        let mut start = signs.clone();
        if !comment.sign.chars().all(|sign| start.next() == Some(sign)) {
            return None;
        }
        let start: String = signs.take_while(|sign| !sign.is_whitespace()).collect();
        comment.start_of(&start)
    };
    let mut blocks: Vec<FoldRange> = Vec::new();
    let mut above = None;
    for row in 0..text.lines_len() {
        let here = kind(row);
        match blocks.last_mut() {
            Some(block) if here.is_some() && here == above => block.end_line = row + 1,
            _ if here.is_some() => blocks.push(FoldRange::new(row, row + 1)),
            _ => {}
        }
        above = here;
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUST: LineComment = LineComment {
        documentation: &["///", "//!"],
        ..LineComment::new("//")
    };

    fn folds(ranges: &[(usize, usize)]) -> Vec<FoldRange> {
        (ranges.iter())
            .map(|(first, last)| FoldRange::new(*first, *last))
            .collect()
    }

    #[test]
    fn comments_of_the_same_kind_are_one_block() {
        let text = Rope::from(
            "//! a\n//! b\n\n/// c\n/// d\n#[e]\nfn f() {\n    // g\n    // h\n    i(); // j\n}\n// k",
        );
        // The grammar has one for each line of documentation, and the function.
        let known = folds(&[(0, 2), (1, 3), (3, 5), (4, 6), (6, 10)]);
        let mut all = with_comments(&known, Some(RUST), &text);
        all.retain(|fold| fold.start_line + 1 < fold.end_line);
        all.sort_by_key(|fold| fold.start_line);
        assert_eq!(all, folds(&[(0, 2), (3, 5), (6, 10), (7, 9)]));
        assert_eq!(with_comments(&known, None, &text), known);
    }

    #[test]
    fn only_the_closing_line_of_the_block_itself_stays_in_view() {
        let hidden = |source: &str| {
            let (first, last) = (source.find('<').unwrap(), source.find('>').unwrap() - 1);
            let text = Rope::from(source.replace(['<', '>'], ""));
            let fold = served_ranges(std::slice::from_ref(&(first..last)), Some(RUST), &text)[0];
            (fold.start_line + 1..fold.end_line).collect::<Vec<_>>()
        };
        assert_eq!(
            hidden("use a::<{\n    b::{\n        C,\n    },\n}>;\n"),
            [1, 2, 3]
        );
        assert_eq!(
            hidden("f(|x| <{\n    g(B {\n        c,\n    })\n}>);\n"),
            [1, 2, 3]
        );
        assert_eq!(
            hidden("if a <{\n    b(\n        c\n    )\n}> else {\n}\n"),
            [1, 2, 3]
        );
        assert_eq!(hidden("f(a, <|x| // b\n    {\n    }>, c)\n"), [1]);
        assert_eq!(
            hidden("<use a;\nuse b::{\n    c,\n};>\nfn d() {}\n"),
            [1, 2, 3]
        );
        assert_eq!(hidden("<// a\n// b>"), [1]);
    }
}
