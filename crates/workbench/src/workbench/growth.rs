//! Growing the selection of a source to the code around it, and going back: a
//! word, an expression, what is between two brackets, a statement, a block, a
//! function with its comment. The grammar of the language says what belongs
//! together. A text without one has words, lines and paragraphs.

use std::ops::Range;

use gpui::{
    Context,
    component::{highlighter::SyntaxHighlighter, input::EditorState},
};
use retrowork_platform::word_at;

/// The longest text whose structure is read, in bytes. The first press waits for
/// that.
const MAX_READ: usize = 1 << 20;

/// The selections of an editor, the main one first, and whether the caret is at
/// the start of each.
type Selections = Vec<(Range<usize>, bool)>;

/// How the selections grew that an editor has now, and what is known about its
/// text.
#[derive(Default)]
pub(super) struct Growth {
    /// The selections after each step. The editor has the last ones.
    steps: Vec<Selections>,
    read: Option<SyntaxHighlighter>,
}

impl Growth {
    /// Grows each selection of `editor` to the next larger piece of its text. The
    /// page stays where it is.
    pub(super) fn grow(
        &mut self,
        editor: &mut EditorState,
        cx: &mut Context<EditorState>,
    ) -> Result<(), &'static str> {
        let rope = editor.text().clone();
        if rope.len() > MAX_READ {
            return Err("The file is too large for that");
        }
        let language = editor.language_name();
        let mut read = (self.read.take())
            .filter(|read| *read.language() == language)
            .unwrap_or_else(|| SyntaxHighlighter::new(&language));
        let now = editor.selections();
        if *read.text() != rope || self.steps.last() != Some(&now) {
            self.steps = vec![now.clone()];
        }
        read.update(None, &rope, None);
        let text = rope.to_string();
        let larger: Selections = (now.iter())
            .map(|(selected, reversed)| (larger(&read, &text, selected), *reversed))
            .collect();
        self.read = Some(read);
        if larger == now {
            return Err("The whole text is selected");
        }
        select(larger, editor, cx);
        // Selections that met are one now.
        self.steps.push(editor.selections());
        Ok(())
    }

    /// Takes back the last step of growing.
    pub(super) fn shrink(
        &mut self,
        editor: &mut EditorState,
        cx: &mut Context<EditorState>,
    ) -> Result<(), &'static str> {
        let is_same_text = (self.read.as_ref()).is_some_and(|read| read.text() == editor.text());
        if !is_same_text || self.steps.last() != Some(&editor.selections()) {
            self.steps.clear();
        }
        self.steps.pop();
        let before = (self.steps.last()).ok_or("The selection did not grow before")?;
        select(before.clone(), editor, cx);
        Ok(())
    }
}

fn select(selections: Selections, editor: &mut EditorState, cx: &mut Context<EditorState>) {
    let page = editor.scroll_offset();
    editor.set_selections(selections, cx);
    editor.set_scroll_offset(page, cx);
    cx.notify();
}

/// The smallest piece of `text` with all that is `selected` and more, or all of
/// the text.
fn larger(read: &SyntaxHighlighter, text: &str, selected: &Range<usize>) -> Range<usize> {
    let is_larger = |piece: &Range<usize>| {
        piece.start <= selected.start && selected.end <= piece.end && piece != selected
    };
    (word_at(text, selected.start).into_iter())
        .chain(pieces(read, text, selected))
        .find(is_larger)
        .unwrap_or(0..text.len())
}

/// `range` without the white space at its ends.
fn trimmed(text: &str, range: Range<usize>) -> Range<usize> {
    let piece = &text[range.clone()];
    let start = range.start + piece.len() - piece.trim_start().len();
    start..start.max(range.start + piece.trim_end().len())
}

/// The pieces of `text` that have a meaning around `selected`, from small to
/// large.
fn pieces(read: &SyntaxHighlighter, text: &str, selected: &Range<usize>) -> Vec<Range<usize>> {
    let Some(tree) = read.tree() else {
        return ["\n", "\n\n"]
            .map(|end| between(text, end, selected))
            .into();
    };
    let starts_line = |at: usize| {
        let before = text[..at].trim_end_matches([' ', '\t']);
        before.is_empty() || before.ends_with('\n')
    };
    // Whether nothing is between two places, not even an empty line.
    let is_close = |from: usize, to: usize| {
        let between = &text[from..to];
        between.trim().is_empty() && between.matches('\n').count() < 2
    };
    let is_note = |kind: &str| kind.contains("comment") || kind == "attribute_item";
    let mut pieces = Vec::new();
    // All that has the whole selection is around its start, too. Several comments
    // that are selected lead to what is below them that way.
    let mut node = (tree.root_node()).descendant_for_byte_range(selected.start, selected.start);
    while let Some(here) = node
        && let Some(parent) = here.parent()
    {
        if let (Some(first), Some(last)) =
            (here.child(0), here.child(here.child_count().max(1) - 1))
            && are_brackets(&text[first.byte_range()], &text[last.byte_range()])
        {
            pieces.push(trimmed(text, first.end_byte()..last.start_byte()));
        }
        if here.is_named() {
            let own = trimmed(text, here.byte_range());
            pieces.push(own.clone());
            // The comments and attributes above something belong to it.
            let mut all = own;
            let mut above = here.prev_sibling();
            while let Some(note) = above
                && is_note(note.kind())
                && starts_line(note.start_byte())
                && is_close(note.end_byte().min(all.start), all.start)
            {
                all.start = note.start_byte();
                above = note.prev_sibling();
            }
            let mut last = here;
            while is_note(last.kind())
                && starts_line(last.start_byte())
                && let Some(below) = last.next_sibling()
                && is_close(all.end, below.start_byte())
            {
                if !is_note(below.kind()) {
                    pieces.push(all.clone());
                }
                all.end = trimmed(text, below.byte_range()).end;
                last = below;
            }
            pieces.push(all);
        }
        node = Some(parent);
    }
    pieces
}

/// The part of `text` around `selected` up to the next `end` on both sides.
fn between(text: &str, end: &str, selected: &Range<usize>) -> Range<usize> {
    let start = text[..selected.start]
        .rfind(end)
        .map_or(0, |at| at + end.len());
    let after = text[selected.end..].find(end);
    trimmed(
        text,
        start..after.map_or(text.len(), |at| selected.end + at),
    )
}

/// Whether `first` opens what `last` closes.
fn are_brackets(first: &str, last: &str) -> bool {
    const PAIRS: [(char, char); 8] = [
        ('(', ')'),
        ('[', ']'),
        ('{', '}'),
        ('<', '>'),
        ('|', '|'),
        ('"', '"'),
        ('\'', '\''),
        ('`', '`'),
    ];
    (PAIRS.iter()).any(|(open, close)| first.ends_with(*open) && last.starts_with(*close))
}

#[cfg(test)]
mod tests {
    use gpui::component::Rope;

    use super::*;

    /// All that the caret at `|` in `marked` grows to.
    fn grown(language: &str, marked: &str) -> Vec<String> {
        let at = marked.find('|').unwrap();
        let text = marked.replacen('|', "", 1);
        let mut read = SyntaxHighlighter::new(language);
        read.update(None, &Rope::from(&*text), None);
        let mut selected = at..at;
        let mut grown = Vec::new();
        while selected != (0..text.len()) {
            selected = larger(&read, &text, &selected);
            grown.push(text[selected.clone()].to_owned());
        }
        grown
    }

    #[test]
    fn a_selection_grows_to_the_code_around_it() {
        let function = "\
fn add(a: usize, b: usize) -> usize {
    // The larger one.
    let sum = a.max(b) + 1;
    call(sum, \"two words\")
}";
        let item = format!("/// Adds.\n#[inline]\n{function}");
        let text = format!("use std::fmt;\n\n{item}\n");
        assert_eq!(
            grown("rust", &text.replacen("max", "m|ax", 1)),
            [
                "max",
                "a.max",
                "a.max(b)",
                "a.max(b) + 1",
                "let sum = a.max(b) + 1;",
                "// The larger one.\n    let sum = a.max(b) + 1;",
                "// The larger one.\n    let sum = a.max(b) + 1;\n    call(sum, \"two words\")",
                &function[function.find('{').unwrap()..],
                function,
                &item,
                &text,
            ]
        );
        let inside = grown("rust", &text.replacen("words", "wo|rds", 1));
        assert_eq!(
            inside[..5],
            [
                "words",
                "two words",
                "\"two words\"",
                "sum, \"two words\"",
                "(sum, \"two words\")",
            ]
        );
    }

    #[test]
    fn a_comment_grows_to_what_it_is_about() {
        let text = "fn a() {}\n\n/// One |line.\n/// And another.\nfn b() {}\n";
        let all = text.replacen('|', "", 1);
        assert_eq!(
            grown("rust", text)[1..],
            [
                "One line.",
                "/// One line.",
                "/// One line.\n/// And another.",
                "/// One line.\n/// And another.\nfn b() {}",
                &all
            ]
        );
    }

    #[test]
    fn a_plain_text_has_words_lines_and_paragraphs() {
        assert_eq!(
            grown("text", "one\n\ntwo th|ree\nfour\n\nfive"),
            [
                "three",
                "two three",
                "two three\nfour",
                "one\n\ntwo three\nfour\n\nfive"
            ]
        );
    }
}
