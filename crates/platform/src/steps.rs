//! Where the caret goes when it steps over words or to the start of a line, and
//! what is deleted together with a word.
//!
//! A word is a run of letters, digits and underscores. Other signs form words of
//! their own, a whole run of them at once. The dot in `self.lines` and the colons
//! in `std::fs` only link two words: the caret passes them on its way to the next
//! one. A step ends at the latest at the end of the line that it leads to.

use crate::line_edit::is_in_word;
use ropey::{LineType, Rope, iter::Chars};
use std::iter::Peekable;

/// What a letter is to a step.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    Sign,
    Blank,
    Break,
}

impl Kind {
    fn of(letter: char) -> Self {
        match letter {
            '\n' | '\r' => Kind::Break,
            letter if letter.is_whitespace() => Kind::Blank,
            letter if is_in_word(letter) => Kind::Word,
            _ => Kind::Sign,
        }
    }
}

/// The letters from a place in a text on, to one side of it.
struct Walk<'a> {
    letters: Peekable<Chars<'a>>,
    /// How the two letters of a long line break follow each other on the way.
    long_break: [char; 2],
    /// The bytes that were passed.
    passed: usize,
}

impl<'a> Walk<'a> {
    fn before(text: &'a Rope, at: usize) -> Self {
        Self {
            letters: text.chars_at(at).reversed().peekable(),
            long_break: ['\n', '\r'],
            passed: 0,
        }
    }

    fn after(text: &'a Rope, at: usize) -> Self {
        Self {
            letters: text.chars_at(at).peekable(),
            long_break: ['\r', '\n'],
            passed: 0,
        }
    }

    fn next_is(&mut self, kind: Kind) -> bool {
        (self.letters.peek()).is_some_and(|letter| Kind::of(*letter) == kind)
    }

    /// Passes a run of letters of this `kind` and returns them.
    fn pass(&mut self, kind: Kind) -> String {
        let run: String =
            std::iter::from_fn(|| self.letters.next_if(|letter| Kind::of(*letter) == kind))
                .collect();
        self.passed += run.len();
        run
    }

    /// Passes one line break, if there is one here.
    fn pass_break(&mut self) -> bool {
        let Some(first) = (self.letters).next_if(|letter| Kind::of(*letter) == Kind::Break) else {
            return false;
        };
        self.passed += 1;
        if first == self.long_break[0] && self.letters.next_if_eq(&self.long_break[1]).is_some() {
            self.passed += 1;
        }
        true
    }

    /// Passes what one key press deletes with the next word: a line break or
    /// several blanks alone, or else a word and the blank before it.
    fn pass_deleted(mut self) -> usize {
        if !self.pass_break()
            && self.pass(Kind::Blank).chars().count() < 2
            && self.pass(Kind::Sign).is_empty()
        {
            self.pass(Kind::Word);
        }
        self.passed
    }
}

/// Whether `signs` between two words only link them.
fn is_link(signs: &str) -> bool {
    signs == "::" || signs.chars().count() == 1
}

/// Where a step from `at` to the left ends: at the start of a word.
pub fn word_before(text: &Rope, at: usize) -> usize {
    let starts_word = Walk::after(text, at).next_is(Kind::Word);
    let mut walk = Walk::before(text, at);
    let is_apart = walk.pass_break() | !walk.pass(Kind::Blank).is_empty();
    let signs = walk.pass(Kind::Sign);
    if signs.is_empty() || starts_word && !is_apart && is_link(&signs) {
        walk.pass(Kind::Word);
    }
    at - walk.passed
}

/// Where a step from `at` to the right ends: at the end of a word.
pub fn word_after(text: &Rope, at: usize) -> usize {
    let mut walk = Walk::after(text, at);
    walk.pass_break();
    walk.pass(Kind::Blank);
    let signs = walk.pass(Kind::Sign);
    if signs.is_empty() || is_link(&signs) {
        walk.pass(Kind::Word);
    }
    at + walk.passed
}

/// Where the text starts that is deleted with the word before `at`.
pub fn deleted_before(text: &Rope, at: usize) -> usize {
    at - Walk::before(text, at).pass_deleted()
}

/// Where the text ends that is deleted with the word after `at`.
pub fn deleted_after(text: &Rope, at: usize) -> usize {
    at + Walk::after(text, at).pass_deleted()
}

/// Where the line with `at` starts: at its first letter, or from there before
/// its indentation.
pub fn line_start(text: &Rope, at: usize) -> usize {
    let start = text.line_to_byte_idx(text.byte_to_line_idx(at, LineType::LF), LineType::LF);
    let mut walk = Walk::after(text, start);
    walk.pass(Kind::Blank);
    let first = start + walk.passed;
    let is_blank = walk.letters.peek().is_none() || walk.next_is(Kind::Break);
    if at == first || is_blank {
        start
    } else {
        first
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The places where the caret stops on its way through `text`.
    fn stops(text: &str, from: usize, step: fn(&Rope, usize) -> usize) -> String {
        let rope = Rope::from(text);
        let mut stops = vec![from];
        loop {
            let at = step(&rope, *stops.last().unwrap());
            if at == *stops.last().unwrap() {
                break;
            }
            stops.push(at);
        }
        stops.sort_unstable();
        let mut marked = text.to_owned();
        for stop in stops.into_iter().rev() {
            marked.insert(stop, '|');
        }
        marked
    }

    fn to_the_right(text: &str) -> String {
        stops(text, 0, word_after)
    }

    fn to_the_left(text: &str) -> String {
        stops(text, text.len(), word_before)
    }

    #[test]
    fn the_caret_steps_over_the_names_in_code() {
        let code = "let known = !self.lines.iter().any(is_new) && *a == [1];";
        assert_eq!(
            to_the_right(code),
            "|let| known| =| !self|.lines|.iter|().|any|(is_new|)| &&| *a| ==| [1|];|"
        );
        assert_eq!(
            to_the_left(code),
            "|let |known |= |!|self.|lines.|iter|().|any(|is_new|) |&& |*|a |== |[|1|];|"
        );
        let path = "std::collections::HashMap<String, &'a u32>";
        assert_eq!(
            to_the_right(path),
            "|std|::collections|::HashMap|<String|,| &'|a| u32|>|"
        );
        assert_eq!(
            to_the_left(path),
            "|std::|collections::|HashMap<|String|, |&'|a |u32|>|"
        );
    }

    #[test]
    fn a_step_stops_at_the_ends_of_lines() {
        for (text, right, left) in [
            (
                "a;\n\n    b\n",
                "|a|;|\n|\n    b|\n|",
                "|a|;\n|\n|    |b\n|",
            ),
            ("a\r\n\r\nb", "|a|\r\n|\r\nb|", "|a\r\n|\r\n|b|"),
            ("größe += 1", "|größe| +=| 1|", "|größe |+= |1|"),
            ("", "|", "|"),
        ] {
            assert_eq!(to_the_right(text), right);
            assert_eq!(to_the_left(text), left);
        }
    }

    #[test]
    fn a_word_is_deleted_without_what_surrounds_it() {
        let deleted = |text: &str| {
            let at = text.find('|').unwrap();
            let text = Rope::from(text.replacen('|', "", 1));
            (
                (text.slice(deleted_before(&text, at)..at)).to_string(),
                (text.slice(at..deleted_after(&text, at))).to_string(),
            )
        };
        let expected = [
            ("self.lines|.iter_mut()", "lines", "."),
            ("self.|lines", ".", "lines"),
            ("a |b", "a ", "b"),
            ("a    |    b", "    ", "    "),
            ("a|\n    b", "a", "\n"),
            ("a\r\n|    b", "\r\n", "    "),
            ("find();|", "();", ""),
            ("|", "", ""),
        ];
        for (text, before, after) in expected {
            assert_eq!(deleted(text), (before.into(), after.into()), "{text}");
        }
    }

    #[test]
    fn a_line_starts_at_its_first_letter_and_then_before_it() {
        let text = Rope::from("a\n    let b;\n    \n\tc");
        let start = |at| line_start(&text, at);
        assert_eq!([start(12), start(6), start(3)], [6, 2, 6]);
        // The line of blanks has no first letter.
        assert_eq!(start(17), 13);
        assert_eq!([start(20), start(19), start(18)], [19, 18, 19]);
        assert_eq!([start(1), start(0)], [0, 0]);
    }
}
