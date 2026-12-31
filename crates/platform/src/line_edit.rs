//! Commands on the text of a source: toggling comments, duplicating, moving,
//! joining, sorting and deleting lines, changing what ends them, going on with a
//! comment, deciding the conflicts of a merge, and what the editor component does
//! itself.
//!
//! Undoing, selecting everything, indenting, outdenting, the clipboard, folding
//! and several carets are the component's own, so they are only named here. Each
//! edit below is computed from the text and the selection and comes back as one
//! replacement of a contiguous range, which the front end applies as a single
//! undo step.
//!
//! A command acts on the lines the selection touches. A selection that ends
//! at the start of a line does not include that line. A line break is `\n` or
//! `\r\n`; a break that a command adds is the first one the text uses.

use std::{borrow::Cow, ops::Range};

use ropey::{LineType, Rope};

use crate::{
    LineBreak, LineComment,
    changes::{Version, conflicts, settle},
};

/// A command the front end carries out in the active source's editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineCommand {
    /// Takes back the last change.
    Undo,
    /// Makes the change again that was taken back last.
    Redo,
    /// Selects the whole text.
    SelectAll,
    /// Grows the selection to the next larger piece of the code around it.
    ExpandSelection,
    /// Takes back the last step of growing.
    ShrinkSelection,
    /// Adds one level of indentation to the selected lines.
    Indent,
    /// Removes one level of indentation from the selected lines.
    Outdent,
    /// Moves the selected text to the clipboard, or else the line of the caret.
    Cut,
    /// Copies the selected text to the clipboard, or else the line of the caret.
    Copy,
    /// Replaces the selection with the clipboard's text.
    Paste,
    /// Scrolls down by so many lines. The caret stays where it is.
    Scroll(i32),
    /// Hides code behind the first line of its block, or shows it again.
    Fold(FoldCommand),
    /// Adds carets, so that typing goes to several places.
    AddCaret(NewCaret),
    /// Selects the next place with what was searched last.
    FindNext,
    /// Selects the last place before the selection with what was searched last.
    FindPrevious,
    /// A command whose result [`LineEdit::apply`] computes.
    Edit(LineEdit),
}

/// What to fold in a source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldCommand {
    /// The innermost block around the caret that is open.
    Fold,
    /// The folded block at the caret.
    Unfold,
    /// Every block.
    FoldAll,
    /// No block.
    UnfoldAll,
}

/// Where a source gets another caret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewCaret {
    /// One line above each caret.
    Above,
    /// One line below each caret.
    Below,
    /// At the next place with the selected text. With nothing selected, the
    /// words at the carets are selected first.
    NextMatch,
    /// At every place with the selected text, or with the word at the caret.
    AllMatches,
}

/// A command on the selected lines that [`LineEdit::apply`] computes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEdit {
    /// Comments the lines with the given start of a comment and what closes
    /// it, if anything, or removes both when every non-blank line has them.
    ToggleComment(&'static str, &'static str),
    /// Copies the lines below themselves and selects the copy.
    Duplicate,
    /// Swaps the lines with the line above.
    MoveUp,
    /// Swaps the lines with the line below.
    MoveDown,
    /// Removes the lines.
    Delete,
    /// Puts the lines into one, or a single line and the one below. A comment
    /// of the given form goes on without another sign for it.
    Join(Option<LineComment>),
    /// Puts the lines into the order of their texts, capital letters or not.
    Sort,
    /// Decides the conflicts that a merge left in the lines.
    Settle(Version),
    /// Ends all lines of the text with this break.
    EndWith(LineBreak),
}

pub(crate) fn is_in_word(letter: char) -> bool {
    letter.is_alphanumeric() || letter == '_'
}

/// The word around the byte `at` of `text`, if there is one.
pub fn word_at(text: &str, at: usize) -> Option<Range<usize>> {
    let (before, after) = text.split_at(at);
    let start = before.trim_end_matches(is_in_word).len();
    let end = text.len() - after.trim_start_matches(is_in_word).len();
    (start < end).then_some(start..end)
}

/// The places in `text` with what is written at `selection`. A selected word is
/// only looked for as a word, not as a part of others.
pub fn places_like(text: &str, selection: &Range<usize>) -> Vec<Range<usize>> {
    let wanted = &text[selection.clone()];
    if wanted.is_empty() {
        return Vec::new();
    }
    let stands_alone = |place: &Range<usize>| {
        !text[..place.start].ends_with(is_in_word) && !text[place.end..].starts_with(is_in_word)
    };
    let is_word = wanted.chars().all(is_in_word) && stands_alone(selection);
    (text.match_indices(wanted))
        .map(|(at, _)| at..at + wanted.len())
        .filter(|place| !is_word || stands_alone(place))
        .collect()
}

/// The replacement of one range of text and the selection to show afterwards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextChange {
    /// The bytes of the old text that are replaced.
    pub range: Range<usize>,
    /// The replacement text.
    pub replacement: String,
    /// The selection in the new text.
    pub selection: Range<usize>,
}

impl LineEdit {
    /// Computes the change this command makes to the lines `selection` touches
    /// in `text`. The offsets are byte offsets on character boundaries.
    ///
    /// Fails with a reason, in a few words, when there is nothing to change:
    /// moving past either end, commenting only blank lines, or an offset that
    /// is not inside the text.
    pub fn apply(self, text: &str, selection: Range<usize>) -> Result<TextChange, &'static str> {
        let valid = selection.start <= selection.end
            && text.is_char_boundary(selection.start)
            && text.is_char_boundary(selection.end);
        if !valid {
            return Err("The selection is not inside the text");
        }
        let lines = Lines::of(text, &selection);
        match self {
            LineEdit::ToggleComment(open, close) => {
                toggle_comment(text, &lines, &selection, open, close)
            }
            LineEdit::Duplicate => Ok(duplicate(text, &lines, &selection)),
            LineEdit::MoveUp => move_up(text, &lines, &selection),
            LineEdit::MoveDown => move_down(text, &lines, &selection),
            LineEdit::Delete => Ok(delete(text, &lines, &selection)),
            LineEdit::Join(comment) => join(text, &lines, comment),
            LineEdit::Sort => sort(text, &lines),
            LineEdit::Settle(version) => settle_lines(text, &lines, version),
            LineEdit::EndWith(line_break) => end_lines(text, line_break, &selection),
        }
    }
}

/// The lines a selection touches, as the bytes from the start of the first to
/// the end of the last, without the line break that follows.
struct Lines {
    start: usize,
    end: usize,
}

impl Lines {
    fn of(text: &str, selection: &Range<usize>) -> Self {
        let last = if ends_before_line(text, selection) {
            selection.end - break_len_before(text, selection.end)
        } else {
            selection.end
        };
        Self {
            start: line_start(text, selection.start),
            end: line_end(text, last),
        }
    }
}

/// Whether the selection ends at the start of a line after its first line.
fn ends_before_line(text: &str, selection: &Range<usize>) -> bool {
    selection.end > selection.start && text[..selection.end].ends_with('\n')
}

/// The offset where the line containing `offset` starts.
fn line_start(text: &str, offset: usize) -> usize {
    text[..offset].rfind('\n').map_or(0, |index| index + 1)
}

/// The offset where the break that ends the line containing `offset` starts,
/// or the end of the text.
fn line_end(text: &str, offset: usize) -> usize {
    match text[offset..].find('\n') {
        Some(index) if index > 0 && text.as_bytes()[offset + index - 1] == b'\r' => {
            offset + index - 1
        }
        Some(index) => offset + index,
        None => text.len(),
    }
}

/// The length of the break that starts at `end`, which is a line end; 0 at
/// the end of the text.
fn break_len(text: &str, end: usize) -> usize {
    if text[end..].starts_with("\r\n") {
        2
    } else {
        usize::from(text[end..].starts_with('\n'))
    }
}

/// The length of the break that ends just before `start`, a line start after
/// the first line.
fn break_len_before(text: &str, start: usize) -> usize {
    if text[..start].ends_with("\r\n") {
        2
    } else {
        1
    }
}

/// The leading spaces and tabs of `line`.
fn indentation(line: &str) -> &str {
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// The lines of `block` that hold more than whitespace, with the offset in
/// `block` where each starts.
fn code_lines(block: &str) -> Vec<(usize, &str)> {
    let mut offset = 0;
    let mut lines = Vec::new();
    for line in block.split('\n') {
        let content = line.strip_suffix('\r').unwrap_or(line);
        if !content.trim().is_empty() {
            lines.push((offset, content));
        }
        offset += line.len() + 1;
    }
    lines
}

/// An insertion or removal at `at`; `removed` bytes are replaced by `inserted`.
struct Splice<'a> {
    at: usize,
    removed: usize,
    inserted: &'a str,
}

fn toggle_comment(
    text: &str,
    lines: &Lines,
    selection: &Range<usize>,
    open: &'static str,
    close: &'static str,
) -> Result<TextChange, &'static str> {
    let block = &text[lines.start..lines.end];
    let code = code_lines(block);
    if code.is_empty() {
        return Err("The selected lines are blank");
    }
    let body = |line: &str| {
        let line = line.trim().strip_prefix(open)?;
        line.strip_suffix(close).map(str::len)
    };
    let (before, after) = (format!("{open} "), format!(" {close}"));
    let mut splices = Vec::new();
    if code.iter().all(|(_, line)| body(line).is_some()) {
        for (offset, line) in &code {
            let start = indentation(line).len() + open.len();
            let end = line.trim_end().len() - close.len();
            let inside = &line[start..end];
            let first = usize::from(inside.starts_with(' '));
            splices.push(Splice {
                at: lines.start + offset + start - open.len(),
                removed: open.len() + first,
                inserted: "",
            });
            if !close.is_empty() {
                let last = usize::from(inside[first..].ends_with(' '));
                splices.push(Splice {
                    at: lines.start + offset + end - last,
                    removed: close.len() + last,
                    inserted: "",
                });
            }
        }
    } else {
        let common = common_indentation(code.iter().map(|(_, line)| indentation(line)));
        for (offset, line) in &code {
            splices.push(Splice {
                at: lines.start + offset + common,
                removed: 0,
                inserted: &before,
            });
            if !close.is_empty() {
                splices.push(Splice {
                    at: lines.start + offset + line.trim_end().len(),
                    removed: 0,
                    inserted: &after,
                });
            }
        }
    }
    let replacement = splice(text, lines.start..lines.end, &splices);
    Ok(TextChange {
        range: lines.start..lines.end,
        replacement,
        selection: shifted(&splices, selection.start, !selection.is_empty())
            ..shifted(&splices, selection.end, false),
    })
}

/// The byte length of the leading whitespace all of `indents` share.
fn common_indentation<'a>(mut indents: impl Iterator<Item = &'a str>) -> usize {
    let Some(first) = indents.next() else {
        return 0;
    };
    indents.fold(first.len(), |shared, indent| {
        let same = first
            .bytes()
            .zip(indent.bytes())
            .take_while(|(a, b)| a == b);
        shared.min(same.count())
    })
}

/// `text[range]` with every splice applied. Splices are in order, inside `range`.
fn splice(text: &str, range: Range<usize>, splices: &[Splice]) -> String {
    let mut result = String::with_capacity(range.len() + splices.len() * 4);
    let mut from = range.start;
    for change in splices {
        result.push_str(&text[from..change.at]);
        result.push_str(change.inserted);
        from = change.at + change.removed;
    }
    result.push_str(&text[from..range.end]);
    result
}

/// Where the old `offset` is after `splices`. An offset inside removed text
/// moves to the end of what replaced it. One at an insertion follows it, unless
/// it is `sticky`, as the start of a selection is, and stays before it.
fn shifted(splices: &[Splice], offset: usize, sticky: bool) -> usize {
    let mut delta = 0isize;
    for change in splices {
        let end = change.at + change.removed;
        if offset > end || (offset == end && !(sticky && change.removed == 0)) {
            delta += change.inserted.len() as isize - change.removed as isize;
        } else if offset > change.at {
            return (change.at + change.inserted.len()).wrapping_add_signed(delta);
        } else {
            break;
        }
    }
    offset.wrapping_add_signed(delta)
}

fn duplicate(text: &str, lines: &Lines, selection: &Range<usize>) -> TextChange {
    let block = &text[lines.start..lines.end];
    let line_break = LineBreak::of(text).as_str();
    let shift = block.len() + line_break.len();
    TextChange {
        range: lines.end..lines.end,
        replacement: format!("{line_break}{block}"),
        selection: selection.start + shift..selection.end + shift,
    }
}

fn move_up(
    text: &str,
    lines: &Lines,
    selection: &Range<usize>,
) -> Result<TextChange, &'static str> {
    if lines.start == 0 {
        return Err("Already at the first line");
    }
    let above_end = lines.start - break_len_before(text, lines.start);
    let above_start = line_start(text, above_end);
    let above = &text[above_start..above_end];
    let line_break = &text[above_end..lines.start];
    let block = &text[lines.start..lines.end];
    let shift = above.len() + line_break.len();
    // A selection that ended at the start of the next line now ends at the
    // start of the line after the moved ones, which the same break precedes.
    let moved = |offset: usize| {
        if offset > lines.end {
            above_start + block.len() + line_break.len()
        } else {
            offset - shift
        }
    };
    Ok(TextChange {
        range: above_start..lines.end,
        replacement: format!("{block}{line_break}{above}"),
        selection: moved(selection.start)..moved(selection.end),
    })
}

fn move_down(
    text: &str,
    lines: &Lines,
    selection: &Range<usize>,
) -> Result<TextChange, &'static str> {
    let below_start = lines.end + break_len(text, lines.end);
    if below_start == lines.end {
        return Err("Already at the last line");
    }
    let below_end = line_end(text, below_start);
    let below = &text[below_start..below_end];
    let line_break = &text[lines.end..below_start];
    let shift = below.len() + line_break.len();
    // A selection that ended at the start of the next line now ends where the
    // line that followed the moved ones ended, after its own break, if any.
    let moved = |offset: usize| {
        if offset > lines.end {
            below_end + break_len(text, below_end)
        } else {
            offset + shift
        }
    };
    Ok(TextChange {
        range: lines.start..below_end,
        replacement: format!("{below}{line_break}{}", &text[lines.start..lines.end]),
        selection: moved(selection.start)..moved(selection.end),
    })
}

fn delete(text: &str, lines: &Lines, selection: &Range<usize>) -> TextChange {
    let column = text[line_start(text, selection.start)..selection.start]
        .chars()
        .count();
    // The caret goes to the same column of the line that takes the place of
    // the deleted ones, or of the line above when they were the last.
    let below_start = lines.end + break_len(text, lines.end);
    let (range, neighbour) = if below_start > lines.end {
        let below_end = line_end(text, below_start);
        (
            lines.start..below_start,
            Some((lines.start, below_start..below_end)),
        )
    } else if lines.start > 0 {
        let above_end = lines.start - break_len_before(text, lines.start);
        let above_start = line_start(text, above_end);
        (
            above_end..lines.end,
            Some((above_start, above_start..above_end)),
        )
    } else {
        (0..text.len(), None)
    };
    let caret = neighbour.map_or(0, |(start, line)| {
        let line = &text[line];
        start
            + line
                .char_indices()
                .nth(column)
                .map_or(line.len(), |(index, _)| index)
    });
    TextChange {
        range,
        replacement: String::new(),
        selection: caret..caret,
    }
}

/// The caret goes to where the last line came in.
fn join(
    text: &str,
    lines: &Lines,
    comment: Option<LineComment>,
) -> Result<TextChange, &'static str> {
    let mut end = lines.end;
    if !text[lines.start..end].contains('\n') {
        let below = end + break_len(text, end);
        if below == end {
            return Err("There is no line below");
        }
        end = line_end(text, below);
    }
    let commented = |line: &str| {
        let line = line.trim_start();
        let start = comment?.start_of(line)?;
        let body = line[start.len()..].trim_start_matches(start.chars().next_back()?);
        Some(body.trim_start().to_owned())
    };
    let mut joined = String::new();
    let mut caret = 0;
    for line in text[lines.start..end].split('\n').map(str::trim_end) {
        if joined.is_empty() {
            joined.push_str(line);
            continue;
        }
        let goes_on = commented(&joined).is_some();
        let next = match commented(line).filter(|_| goes_on) {
            Some(body) => body,
            None => line.trim_start().to_owned(),
        };
        let is_tight = next.is_empty()
            || joined.ends_with(['(', '['])
            || next.starts_with([')', ']', ',', ';', '.', '?']);
        caret = joined.len();
        if !is_tight {
            joined.push(' ');
        }
        joined.push_str(&next);
    }
    let caret = lines.start + caret;
    Ok(TextChange {
        range: lines.start..end,
        replacement: joined,
        selection: caret..caret,
    })
}

fn sort(text: &str, lines: &Lines) -> Result<TextChange, &'static str> {
    let block = &text[lines.start..lines.end];
    let mut sorted: Vec<_> = block.lines().collect();
    if sorted.len() < 2 {
        return Err("Select the lines to sort");
    }
    sorted.sort_by_cached_key(|line| line.to_lowercase());
    let replacement = sorted.join(LineBreak::of(text).as_str());
    if replacement == block {
        return Err("The lines are in order already");
    }
    Ok(TextChange {
        range: lines.start..lines.end,
        selection: lines.start..lines.start + replacement.len(),
        replacement,
    })
}

fn end_lines(
    text: &str,
    line_break: LineBreak,
    selection: &Range<usize>,
) -> Result<TextChange, &'static str> {
    let Cow::Owned(replacement) = line_break.apply(text) else {
        return Err("All lines end like this already");
    };
    let moved = |offset| line_break.apply(&text[..offset]).len();
    Ok(TextChange {
        range: 0..text.len(),
        selection: moved(selection.start)..moved(selection.end),
        replacement,
    })
}

/// Puts `version` in the place of the conflicts that `lines` meet.
fn settle_lines(text: &str, lines: &Lines, version: Version) -> Result<TextChange, &'static str> {
    let line = |at: usize| text[..at].matches('\n').count();
    let (first, last) = (line(lines.start), line(lines.end));
    let mut met = conflicts(text);
    met.retain(|conflict| conflict.lines.start <= last && first < conflict.lines.end);
    let (range, replacement) =
        settle(text, &met, version).ok_or("There is no conflict at the caret")?;
    Ok(TextChange {
        selection: range.start..range.start,
        range,
        replacement,
    })
}

/// What Enter at `at` puts in the place of which bytes, so that the comment there
/// goes on in the next line. `None` where the next line is not one of the comment.
///
/// A comment goes on when Enter splits it between two words. Text right behind the caret
/// is code that the comment was typed in front of. At the end of the line one for the
/// documentation always goes on, and any other does after a blank and when its next line
/// is there already. The next line has its text in the same column.
pub fn next_comment_line(
    text: &Rope,
    at: usize,
    comment: LineComment,
) -> Option<(Range<usize>, String)> {
    let row = text.byte_to_line_idx(at, LineType::LF);
    let line_at = |row| {
        text.get_line(row, LineType::LF)
            .map(|line| line.to_string())
    };
    let line = line_at(row)?;
    let start = text.line_to_byte_idx(row, LineType::LF);
    let indent = indentation(&line);
    let token = comment_token(&line[indent.len()..], comment)?;
    let (before, after) = line.split_at(at - start);
    let body = indent.len() + token.len();
    let said = before.get(body..)?;

    let goes_on = if after.trim().is_empty() {
        token != comment.sign
            || !said.trim().is_empty() && said.ends_with(' ')
            || line_at(row + 1)
                .is_some_and(|next| comment_token(next.trim_start(), comment) == Some(token))
    } else {
        // More than one blank is the indentation of the code.
        said.ends_with(' ') || indentation(after) == " "
    };
    if !goes_on {
        return None;
    }
    let gap = match line[body..].trim() {
        "" => " ",
        _ => indentation(&line[body..]),
    };
    let first = start + before.trim_end().len();
    let last = at + indentation(after).len();
    let line_break = LineBreak::of_rope(text).as_str();
    Some((first..last, format!("{line_break}{indent}{token}{gap}")))
}

/// What starts the comment `line`. A longer run of its last sign is a ruler.
fn comment_token(line: &str, comment: LineComment) -> Option<&'static str> {
    let token = comment.start_of(line)?;
    let rest = &line[token.len()..];
    (!rest.starts_with(token.chars().next_back()?)).then_some(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUST: LineComment = LineComment {
        documentation: &["///", "//!"],
        ..LineComment::new("//")
    };

    /// `text` after Enter at the bar, which stands for the caret, if a comment
    /// goes on there.
    fn after_enter(text: &str, comment: LineComment) -> Option<String> {
        let at = text.find('|').unwrap();
        let mut text = text.replacen('|', "", 1);
        let (range, line) = next_comment_line(&Rope::from(&*text), at, comment)?;
        text.replace_range(range, &format!("{line}|"));
        Some(text)
    }

    #[test]
    fn a_comment_goes_on_in_the_next_line() {
        for (text, expected) in [
            ("/// Reads|", "/// Reads\n/// |"),
            ("    //! Reads | it.\n", "    //! Reads\n    //! |it.\n"),
            ("///|\nfn a() {}", "///\n/// |\nfn a() {}"),
            ("///     let a;|", "///     let a;\n///     |"),
            ("// one| two", "// one\n// |two"),
            ("// one |two", "// one\n// |two"),
            ("// one|  \n// two", "// one\n// |\n// two"),
            // A blank at the end asks for the next line.
            ("// one |", "// one\n// |"),
            ("//| one", "//\n// |one"),
            ("a\r\n// b| c\r\n", "a\r\n// b\r\n// |c\r\n"),
        ] {
            assert_eq!(after_enter(text, RUST).as_deref(), Some(expected), "{text}");
        }
        assert_eq!(
            after_enter("# a| b", LineComment::new("#")).as_deref(),
            Some("# a\n# |b")
        );
    }

    #[test]
    fn a_comment_ends_where_code_follows() {
        for text in [
            "// one|\nlet a;",
            "// one|\n/// two",
            // The comment was typed in front of the code.
            "// One.|fn two() {}",
            "/// One.|fn two() {}",
            "// One.|    let two;",
            "// One.|\tlet two;",
            "// |",
            "|// one",
            "/|/ one",
            "let a; // one| two",
            "//////|\n// two",
        ] {
            assert_eq!(after_enter(text, RUST), None, "{text}");
        }
        assert_eq!(after_enter("## a| b", LineComment::new("#")), None);
    }

    /// The text after applying `edit` to the selection marked in `marked`
    /// with `|` for a caret or `[`…`]` for a range, with the new selection
    /// marked the same way.
    fn run(edit: LineEdit, marked: &str) -> Result<String, &'static str> {
        let (text, selection) = unmark(marked);
        let change = edit.apply(&text, selection)?;
        let mut result = text.clone();
        result.replace_range(change.range.clone(), &change.replacement);
        assert!(
            change.selection.end <= result.len(),
            "selection stays inside"
        );
        Ok(mark(&result, &change.selection))
    }

    fn unmark(marked: &str) -> (String, Range<usize>) {
        let mut text = String::new();
        let (mut start, mut end) = (None, None);
        for character in marked.chars() {
            match character {
                '|' => {
                    start = Some(text.len());
                    end = start;
                }
                '[' => start = Some(text.len()),
                ']' => end = Some(text.len()),
                other => text.push(other),
            }
        }
        (text, start.unwrap()..end.unwrap())
    }

    fn mark(text: &str, selection: &Range<usize>) -> String {
        let mut marked = text.to_owned();
        if selection.is_empty() {
            marked.insert(selection.start, '|');
        } else {
            marked.insert(selection.end, ']');
            marked.insert(selection.start, '[');
        }
        marked
    }

    const COMMENT: LineEdit = LineEdit::ToggleComment("//", "");

    #[test]
    fn a_word_is_found_again_only_as_a_word() {
        let text = "let name = names.name; // naïve_name";
        assert_eq!(word_at(text, 4), Some(4..8));
        assert_eq!(word_at(text, 8), Some(4..8));
        assert_eq!(word_at(text, 10), None);
        assert_eq!(places_like(text, &(4..8)), [4..8, 17..21]);
        // Part of a word is found in all of them.
        assert_eq!(places_like(text, &(4..7)).len(), 4);
        assert!(places_like(text, &(4..4)).is_empty());
        let last = word_at(text, text.len()).unwrap();
        assert_eq!(&text[last], "naïve_name");
    }

    #[test]
    fn all_lines_get_the_line_break_that_is_asked_for() {
        let windows = LineEdit::EndWith(LineBreak::Windows);
        let unix = LineEdit::EndWith(LineBreak::Unix);
        let mixed = "one\n[two\r\nth]ree\n";
        let all = "one\r\n[two\r\nth]ree\r\n";
        assert_eq!(run(windows, mixed).unwrap(), all);
        assert_eq!(run(unix, all).unwrap(), "one\n[two\nth]ree\n");
        assert!(run(windows, all).is_err());
    }

    #[test]
    fn the_conflicts_at_the_selection_are_decided() {
        let conflict = |ours: &str, theirs: &str| {
            format!("<<<<<<< main\n{ours}\n=======\n{theirs}\n>>>>>>> topic\n")
        };
        let (first, second) = (conflict("a", "b"), conflict("c", "d"));
        let ours = LineEdit::Settle(Version::Ours);
        let both = LineEdit::Settle(Version::Both);
        let caret = first.replace("b\n", "b|\n");
        assert_eq!(
            run(ours, &format!("x\n{caret}{second}")).unwrap(),
            format!("x\n|a\n{second}")
        );
        let (start, end) = first.split_at(3);
        assert_eq!(
            run(both, &format!("{start}[{end}y\n]{second}")).unwrap(),
            format!("|a\nb\ny\n{second}")
        );
        assert_eq!(
            run(both, &format!("{start}[{end}y\n<]{}", &second[1..])).unwrap(),
            "|a\nb\ny\nc\nd\n"
        );
        assert!(run(ours, &format!("|x\n{first}")).is_err());
    }

    #[test]
    fn a_comment_with_an_end_surrounds_each_line() {
        let markup = LineEdit::ToggleComment("<!--", "-->");
        let commented = run(markup, "[<a>\n  <b/> \n\n</a>]").unwrap();
        assert_eq!(
            commented,
            "[<!-- <a> -->\n<!--   <b/> --> \n\n<!-- </a> -->]"
        );
        assert_eq!(run(markup, &commented).unwrap(), "[<a>\n  <b/> \n\n</a>]");
        assert_eq!(run(markup, "<!--|tight-->").unwrap(), "|tight");
        assert_eq!(run(markup, "<!-- -->|").unwrap(), "|");
        assert_eq!(run(markup, "|<!-- open").unwrap(), "<!-- |<!-- open -->");
    }

    #[test]
    fn commenting_keeps_indentation_and_the_caret_in_place() {
        assert_eq!(
            run(COMMENT, "fn f() {\n    let |x = 1;\n}").unwrap(),
            "fn f() {\n    // let |x = 1;\n}"
        );
    }

    #[test]
    fn commenting_lines_uses_the_shallowest_indentation() {
        assert_eq!(
            run(COMMENT, "[    a\n        b\n\n    c]").unwrap(),
            "[    // a\n    //     b\n\n    // c]"
        );
    }

    #[test]
    fn lines_with_different_indentation_characters_are_commented_at_the_start() {
        assert_eq!(run(COMMENT, "[\ta\n  b]").unwrap(), "[// \ta\n//   b]");
    }

    #[test]
    fn a_selection_ending_at_a_line_start_leaves_that_line_alone() {
        assert_eq!(run(COMMENT, "[a\nb\n]c").unwrap(), "[// a\n// b\n]c");
    }

    #[test]
    fn commenting_twice_removes_the_token_and_one_space() {
        let commented = run(COMMENT, "[a\n  b\n]").unwrap();
        assert_eq!(commented, "[// a\n//   b\n]");
        assert_eq!(run(COMMENT, &commented).unwrap(), "[a\n  b\n]");
        assert_eq!(run(COMMENT, "|//tight").unwrap(), "|tight");
        assert_eq!(run(COMMENT, "//|  wide").unwrap(), "| wide");
        assert_eq!(run(COMMENT, "  // |x").unwrap(), "  |x");
    }

    #[test]
    fn a_mixed_selection_is_commented_and_blank_lines_stay_blank() {
        assert_eq!(
            run(COMMENT, "[// a\nb\n  \nc]").unwrap(),
            "[// // a\n// b\n  \n// c]"
        );
    }

    #[test]
    fn blank_lines_cannot_be_commented() {
        assert_eq!(
            run(COMMENT, "[\n  \n]"),
            Err("The selected lines are blank")
        );
    }

    #[test]
    fn a_caret_inside_a_removed_token_lands_where_the_text_closes_up() {
        assert_eq!(run(COMMENT, "/|/ a").unwrap(), "|a");
    }

    #[test]
    fn duplicating_selects_the_copy() {
        assert_eq!(
            run(LineEdit::Duplicate, "a\nb|c\nd").unwrap(),
            "a\nbc\nb|c\nd"
        );
        assert_eq!(
            run(LineEdit::Duplicate, "[a\nb]\nc").unwrap(),
            "a\nb\n[a\nb]\nc"
        );
        assert_eq!(run(LineEdit::Duplicate, "a|").unwrap(), "a\na|");
        assert_eq!(run(LineEdit::Duplicate, "[a\n]b").unwrap(), "a\n[a\n]b");
    }

    #[test]
    fn moving_up_swaps_with_the_line_above_and_keeps_the_selection() {
        assert_eq!(run(LineEdit::MoveUp, "a\nb|c\nd").unwrap(), "b|c\na\nd");
        assert_eq!(
            run(LineEdit::MoveUp, "a\n[b\nc]\nd").unwrap(),
            "[b\nc]\na\nd"
        );
        assert_eq!(run(LineEdit::MoveUp, "a\n[b\n]c").unwrap(), "[b\n]a\nc");
        assert_eq!(run(LineEdit::MoveUp, "x\ny|").unwrap(), "y|\nx");
        assert_eq!(
            run(LineEdit::MoveUp, "|a\nb"),
            Err("Already at the first line")
        );
    }

    #[test]
    fn moving_down_swaps_with_the_line_below_and_keeps_the_selection() {
        assert_eq!(run(LineEdit::MoveDown, "a|\nb\nc").unwrap(), "b\na|\nc");
        assert_eq!(
            run(LineEdit::MoveDown, "[a\nb]\nc\nd").unwrap(),
            "c\n[a\nb]\nd"
        );
        assert_eq!(run(LineEdit::MoveDown, "[a\n]b\nc").unwrap(), "b\n[a\n]c");
        assert_eq!(run(LineEdit::MoveDown, "[a\n]b").unwrap(), "b\n[a]");
        assert_eq!(
            run(LineEdit::MoveDown, "a\nb|"),
            Err("Already at the last line")
        );
    }

    #[test]
    fn a_selection_ending_at_a_line_start_follows_moved_lines_across_mixed_breaks() {
        let up = LineEdit::MoveUp;
        assert_eq!(run(up, "a\n[b\r\n]c").unwrap(), "[b\n]a\r\nc");
        assert_eq!(run(up, "a\r\n[b\n]c").unwrap(), "[b\r\n]a\nc");
        assert_eq!(run(up, "a\n[b\r\nc\r\n]d").unwrap(), "[b\r\nc\n]a\r\nd");
        let down = LineEdit::MoveDown;
        assert_eq!(run(down, "[a\r\n]b\nc").unwrap(), "b\r\n[a\n]c");
        assert_eq!(run(down, "[a\n]b\r\nc").unwrap(), "b\n[a\r\n]c");
        assert_eq!(run(down, "[a\r\n]b").unwrap(), "b\r\n[a]");
        assert_eq!(run(down, "[a\r\nb\n]c\r\nd").unwrap(), "c\n[a\r\nb\r\n]d");
    }

    #[test]
    fn deleting_keeps_the_column_on_the_line_that_takes_its_place() {
        assert_eq!(
            run(LineEdit::Delete, "ab\ncd|e\nfghi").unwrap(),
            "ab\nfg|hi"
        );
        assert_eq!(run(LineEdit::Delete, "[a\nb]\nxy").unwrap(), "|xy");
        assert_eq!(run(LineEdit::Delete, "a\nb\n[c\n]").unwrap(), "a\nb\n|");
    }

    #[test]
    fn deleting_the_last_line_goes_to_the_line_above() {
        assert_eq!(run(LineEdit::Delete, "ab\ncd|").unwrap(), "ab|");
        assert_eq!(run(LineEdit::Delete, "abc\nd|").unwrap(), "a|bc");
        assert_eq!(run(LineEdit::Delete, "only|").unwrap(), "|");
    }

    #[test]
    fn lines_are_joined_as_one_would_write_them() {
        let join = |marked| run(LineEdit::Join(Some(RUST)), marked);
        for (marked, expected) in [
            ("let a =|\n    1;\nb", "let a =| 1;\nb"),
            ("|call(\n    a,\n    b,\n)", "call(|a,\n    b,\n)"),
            ("[call(\n    a,\n    b\n)]\r\n;", "call(a, b|)\r\n;"),
            ("a|\n    .b()", "a|.b()"),
            ("|\n    a", "|    a"),
            ("a  |\n\nb", "a|\nb"),
            ("/// One|\n/// two\nfn a() {}", "/// One| two\nfn a() {}"),
            ("a; |\n// b", "a;| // b"),
        ] {
            assert_eq!(join(marked).unwrap(), expected);
        }
        assert_eq!(join("a\n|b"), Err("There is no line below"));
    }

    #[test]
    fn selected_lines_are_sorted() {
        let sort = |marked| run(LineEdit::Sort, marked);
        assert_eq!(
            sort("x\n[use c;\nuse B;\nuse a;\n]y").unwrap(),
            "x\n[use a;\nuse B;\nuse c;]\ny"
        );
        assert_eq!(sort("b\r\n[a]").unwrap_err(), "Select the lines to sort");
        assert!(sort("[a\nb]").unwrap_err().contains("in order"));
    }

    #[test]
    fn columns_count_characters_not_bytes() {
        assert_eq!(run(LineEdit::Delete, "é|x\nüüü\nabc").unwrap(), "ü|üü\nabc");
    }

    #[test]
    fn a_crlf_break_is_one_break_when_moving_lines() {
        assert_eq!(run(LineEdit::MoveUp, "a\r\n|b").unwrap(), "|b\r\na");
        assert_eq!(
            run(LineEdit::MoveUp, "a\r\nb|\r\nc").unwrap(),
            "b|\r\na\r\nc"
        );
        assert_eq!(run(LineEdit::MoveDown, "|a\r\nb").unwrap(), "b\r\n|a");
        assert_eq!(
            run(LineEdit::MoveDown, "[a\r\n]b\r\nc").unwrap(),
            "b\r\n[a\r\n]c"
        );
        assert_eq!(
            run(LineEdit::MoveDown, "a\r\nb|"),
            Err("Already at the last line")
        );
    }

    #[test]
    fn a_crlf_break_is_one_break_when_duplicating_lines() {
        assert_eq!(run(LineEdit::Duplicate, "a\r\nb|").unwrap(), "a\r\nb\r\nb|");
        assert_eq!(
            run(LineEdit::Duplicate, "a\r\n|b\r\nc").unwrap(),
            "a\r\nb\r\n|b\r\nc"
        );
        // A break added to a text that starts with a bare line feed is one.
        assert_eq!(
            run(LineEdit::Duplicate, "a|\nb\r\n").unwrap(),
            "a\na|\nb\r\n"
        );
    }

    #[test]
    fn a_crlf_break_is_one_break_when_deleting_lines() {
        assert_eq!(run(LineEdit::Delete, "a\r\nb|").unwrap(), "a|");
        assert_eq!(run(LineEdit::Delete, "a\r\n|b\r\nc").unwrap(), "a\r\n|c");
        assert_eq!(run(LineEdit::Delete, "[a\r\n]b").unwrap(), "|b");
        assert_eq!(run(LineEdit::Delete, "x\r\nab|\r\n").unwrap(), "x\r\n|");
    }

    #[test]
    fn a_crlf_break_is_not_part_of_a_commented_line() {
        assert_eq!(
            run(COMMENT, "[a\r\n  \r\nb]").unwrap(),
            "[// a\r\n  \r\n// b]"
        );
        assert_eq!(run(COMMENT, "[a\r\n]b").unwrap(), "[// a\r\n]b");
        assert_eq!(run(COMMENT, "[// a\r\n// b]").unwrap(), "[a\r\nb]");
    }

    #[test]
    fn offsets_outside_the_text_are_refused() {
        let message = Err("The selection is not inside the text");
        assert_eq!(LineEdit::Delete.apply("é", 1..1).map(drop), message);
        assert_eq!(LineEdit::Delete.apply("a", 0..2).map(drop), message);
        let reversed = Range { start: 1, end: 0 };
        assert_eq!(LineEdit::Delete.apply("a", reversed).map(drop), message);
    }
}
