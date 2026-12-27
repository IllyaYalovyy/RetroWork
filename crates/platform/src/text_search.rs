//! Searching and replacing text, and reading a place typed by the user.

use crate::TextPoint;
use regex_automata::{
    Input, PatternID,
    meta::{BuildError, Regex},
    util::{captures::Captures, interpolate, syntax},
};
use std::ops::Range;

/// The most matches [`Pattern::matches`] returns. A document is at most a few
/// megabytes, but a pattern such as `.` could match every character of it.
pub const MAX_MATCHES: usize = 100_000;

/// The largest document Replace All may produce, in bytes. It is the size of
/// the largest source the editor opens, so a replacement cannot make a
/// document that could not be opened again.
pub const MAX_REPLACED_BYTES: usize = 4 * 1024 * 1024;

/// The largest size a replacement of a text of `text_len` bytes may produce
/// under `limit`. A text that already exceeds `limit` may not grow.
fn allowed_size(text_len: usize, limit: usize) -> usize {
    limit.max(text_len)
}

/// The largest compiled pattern, in bytes. A user-typed regular expression
/// cannot make the search use more memory than this.
const PATTERN_LIMIT: usize = 1 << 20;

/// How a query is read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    /// Upper and lower case letters differ.
    pub case_sensitive: bool,
    /// A match must not touch a word character (a letter, digit or
    /// underscore) on either side. The query itself may start or end with
    /// any character, as `C++` does.
    pub whole_word: bool,
    /// The query is a regular expression instead of literal text.
    pub regex: bool,
}

impl SearchOptions {
    /// The query that finds `text` as it is written.
    pub fn query_of(self, text: &str) -> String {
        if self.regex {
            regex::escape(text)
        } else {
            text.to_owned()
        }
    }
}

/// A compiled query for searching and replacing in text.
#[derive(Clone, Debug)]
pub struct Pattern {
    regex: Regex,
    /// Replacement text may use capture groups such as `$1`.
    expands: bool,
}

impl Pattern {
    /// Compiles `query`. In a regular expression `^` and `$` stand for the ends of
    /// a line. An invalid one is an error that names the problem in one line.
    pub fn new(query: &str, options: SearchOptions) -> Result<Self, String> {
        let source = if options.regex {
            query.to_owned()
        } else {
            regex::escape(query)
        };
        let source = if options.whole_word {
            // The half-boundaries look at one side only, so they do not
            // demand a word character inside the match as `\b` does.
            format!(r"\b{{start-half}}(?:{source})\b{{end-half}}")
        } else {
            source
        };
        let syntax = syntax::Config::new()
            .case_insensitive(!options.case_sensitive)
            .multi_line(true)
            .crlf(true);
        let regex = Regex::builder()
            .syntax(syntax)
            .configure(Regex::config().nfa_size_limit(Some(PATTERN_LIMIT)))
            .build(&source)
            .map_err(|error| format!("Invalid regular expression: {}", reason(&error)))?;
        Ok(Self {
            regex,
            expands: options.regex,
        })
    }

    /// The byte ranges of the non-empty matches that lie in the bytes `area` of
    /// `text`, in order, at most [`MAX_MATCHES`].
    pub fn matches(&self, text: &str, area: Range<usize>) -> Vec<Range<usize>> {
        self.regex
            .find_iter(Input::new(text).range(area))
            .filter(|found| !found.is_empty())
            .take(MAX_MATCHES)
            .map(|found| found.range())
            .collect()
    }

    /// What `template` stands for when it replaces the match `found` of
    /// `text`. A regular expression expands `$1` and `${name}`; any other
    /// pattern uses the template as it is. `None` when the document would
    /// then be larger than `limit` bytes (or than `text`, if that is larger
    /// already); the expansion is not built past that.
    pub fn replacement(
        &self,
        text: &str,
        found: &Range<usize>,
        template: &str,
        limit: usize,
    ) -> Option<String> {
        let room = allowed_size(text.len(), limit) - (text.len() - found.len());
        let mut captures = self.regex.create_captures();
        if self.expands {
            let match_only = Input::new(text).range(found.clone());
            self.regex.captures(match_only, &mut captures);
        }
        match captures.get_match() {
            Some(all) if all.range() == *found => self.expand(text, &captures, template, room),
            _ => (template.len() <= room).then(|| template.to_owned()),
        }
    }

    /// `text` with every non-empty match in the bytes `area` replaced as
    /// [`Self::replacement`] says, and how many matches that was. `None` when the
    /// result would be larger than `limit` bytes (or than `text`, if that is
    /// larger already). Memory use follows `limit` and `text`, not the number of
    /// capture references in `template`.
    pub fn replace_all(
        &self,
        text: &str,
        area: Range<usize>,
        template: &str,
        limit: usize,
    ) -> Option<(String, usize)> {
        let limit = allowed_size(text.len(), limit);
        let mut result = String::new();
        let (mut copied, mut count) = (0, 0);
        for captures in self.regex.captures_iter(Input::new(text).range(area)) {
            let all = captures.get_match().expect("a match has group zero");
            if all.is_empty() {
                continue;
            }
            result.push_str(&text[copied..all.start()]);
            let room = limit.checked_sub(result.len())?;
            result.push_str(&self.expand(text, &captures, template, room)?);
            copied = all.end();
            count += 1;
        }
        if result.len() + (text.len() - copied) > limit {
            return None;
        }
        result.push_str(&text[copied..]);
        Some((result, count))
    }

    /// What `template` stands for in the match `captures` of `text`, or `None` if
    /// that is longer than `room` bytes. A capture that would pass `room` is not
    /// copied, so the text built stays small however often it is referenced.
    fn expand(
        &self,
        text: &str,
        captures: &Captures,
        template: &str,
        room: usize,
    ) -> Option<String> {
        if !self.expands {
            return (template.len() <= room).then(|| template.to_owned());
        }
        expand_captures(
            template,
            room,
            |index| captures.get_group(index).map(|found| &text[found.range()]),
            |name| self.regex.group_info().to_index(PatternID::ZERO, name),
        )
    }
}

/// Expands a regex replacement template using the matcher's own captures.
/// Returns no text when the expansion exceeds the byte budget.
pub fn expand_captures<'a>(
    template: &str,
    room: usize,
    capture: impl Fn(usize) -> Option<&'a str>,
    name_to_index: impl FnMut(&str) -> Option<usize>,
) -> Option<String> {
    let (mut expanded, mut too_long) = (String::new(), false);
    interpolate::string(
        template,
        |index, dst| {
            let piece = capture(index).unwrap_or_default();
            if dst.len() + piece.len() > room {
                too_long = true;
            } else {
                dst.push_str(piece);
            }
        },
        name_to_index,
        &mut expanded,
    );
    (!too_long && expanded.len() <= room).then_some(expanded)
}

/// Why an expression was refused. The last line of a syntax error tells that.
fn reason(error: &BuildError) -> String {
    let Some(error) = error.syntax_error() else {
        return "it is too large".into();
    };
    let text = error.to_string();
    let last = text.lines().last().unwrap_or_default().trim();
    last.strip_prefix("error: ").unwrap_or(last).to_owned()
}

/// Reads `line` or `line:column`, both counted from one, for a document of
/// `lines` lines. `line_chars(n)` is the number of characters of the zero-based
/// line `n`, without its line ending. A missing column is the start of the
/// line. A place behind the end of the line or the document is the end of it.
/// The error says what to type.
pub fn locate(
    input: &str,
    lines: usize,
    line_chars: impl Fn(usize) -> usize,
) -> Result<TextPoint, String> {
    let (line, column) = match input.trim().split_once(':') {
        Some((line, column)) => (number(line)?, Some(number(column)?)),
        None => (number(input)?, None),
    };
    let line = line.min(lines.max(1));
    let column = column.map_or(1, |column| column.min(line_chars(line - 1) + 1));
    Ok(TextPoint::new(line, column))
}

/// A number of at least one that is only digits.
fn number(text: &str) -> Result<usize, String> {
    let text = text.trim();
    match text.parse::<usize>() {
        Ok(number) if number >= 1 && text.bytes().all(|byte| byte.is_ascii_digit()) => Ok(number),
        _ => Err("Enter a line number, or line:column, counting from 1".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORDS: SearchOptions = SearchOptions {
        case_sensitive: false,
        whole_word: true,
        regex: false,
    };
    const REGEX: SearchOptions = SearchOptions {
        case_sensitive: true,
        whole_word: false,
        regex: true,
    };

    fn pattern(query: &str, options: SearchOptions) -> Pattern {
        Pattern::new(query, options).expect("valid pattern")
    }

    impl Pattern {
        fn replaced(&self, text: &str, template: &str, limit: usize) -> Option<(String, usize)> {
            self.replace_all(text, 0..text.len(), template, limit)
        }
    }

    /// The matches of `query` in `text` as start and end offsets.
    fn spans(query: &str, options: SearchOptions, text: &str) -> Vec<(usize, usize)> {
        spans_in(0..text.len(), query, options, text)
    }

    fn spans_in(
        area: Range<usize>,
        query: &str,
        options: SearchOptions,
        text: &str,
    ) -> Vec<(usize, usize)> {
        let found = pattern(query, options).matches(text, area);
        (found.into_iter())
            .map(|found| (found.start, found.end))
            .collect()
    }

    #[test]
    fn a_selected_text_is_found_as_it_is_written() {
        for options in [WORDS, REGEX] {
            let query = options.query_of("a.c");
            assert_eq!(spans(&query, options, "abc a.c"), [(4, 7)]);
        }
    }

    #[test]
    fn whole_words_skip_longer_words() {
        let found = spans("cat", WORDS, "cat concat Cat, cat_ cat");
        assert_eq!(found, [(0, 3), (11, 14), (21, 24)]);
    }

    #[test]
    fn literal_text_is_not_a_regular_expression() {
        assert_eq!(spans("a.c", WORDS, "a.c abc"), [(0, 3)]);
    }

    #[test]
    fn case_follows_the_option() {
        let sensitive = SearchOptions {
            case_sensitive: true,
            ..WORDS
        };
        assert_eq!(spans("cat", sensitive, "Cat cat"), [(4, 7)]);
        assert_eq!(spans("cat", WORDS, "Cat cat").len(), 2);
    }

    #[test]
    fn regular_expressions_skip_empty_matches() {
        assert_eq!(spans("o*", REGEX, "foo bar"), [(1, 3)]);
    }

    #[test]
    fn a_line_starts_and_ends_at_its_breaks() {
        let text = "use a;\r\nuse b;\nend use";
        assert_eq!(spans("^use", REGEX, text), [(0, 3), (8, 11)]);
        assert_eq!(spans(";$", REGEX, text), [(5, 6), (13, 14)]);
    }

    /// What stands around the area counts, but nothing outside is found.
    #[test]
    fn a_part_of_a_text_is_searched_and_replaced() {
        let text = "one two\none twofold\none";
        let area = 4..15;
        assert_eq!(&text[area.clone()], "two\none two");
        let found = |query, options| spans_in(area.clone(), query, options, text);
        assert_eq!(found("one", WORDS), [(8, 11)]);
        assert_eq!(found("two", WORDS), [(4, 7)]);
        assert_eq!(found("^.+", REGEX), [(8, 15)]);
        let regex = pattern("(o)(.+)", REGEX);
        let (changed, count) = regex.replace_all(text, area.clone(), "$2$1", 100).unwrap();
        assert_eq!((&*changed, count), ("one two\nne twoofold\none", 1));
        let one = regex.replacement(text, &(8..15), "$2$1", 100);
        assert_eq!(one.as_deref(), Some("ne twoo"));
    }

    #[test]
    fn an_empty_query_matches_nothing() {
        assert!(spans("", REGEX, "text").is_empty());
        assert!(spans("", WORDS, "text").is_empty());
    }

    #[test]
    fn matches_are_limited() {
        let text = "a".repeat(MAX_MATCHES + 10);
        assert_eq!(spans("a", REGEX, &text).len(), MAX_MATCHES);
    }

    #[test]
    fn an_invalid_expression_is_one_readable_line() {
        let error = Pattern::new("(open", REGEX).unwrap_err();
        assert_eq!(error, "Invalid regular expression: unclosed group");
        let error = Pattern::new("a{2,1}", REGEX).unwrap_err();
        assert!(error.starts_with("Invalid regular expression: "), "{error}");
        assert_eq!(error.lines().count(), 1);
    }

    #[test]
    fn a_huge_expression_is_refused() {
        let error = Pattern::new(r"(\w{500}){500}", REGEX).unwrap_err();
        assert_eq!(error, "Invalid regular expression: it is too large");
    }

    #[test]
    fn invalid_text_is_fine_when_it_is_literal() {
        assert_eq!(spans("(open", WORDS, "(open) x(open"), [(0, 5)]);
        let plain = SearchOptions {
            whole_word: false,
            ..WORDS
        };
        assert_eq!(spans("(open", plain, "a (open)"), [(2, 7)]);
    }

    #[test]
    fn replacement_expands_groups_only_for_regular_expressions() {
        let text = "key=value";
        let regex = pattern(r"(\w+)=(\w+)", REGEX);
        assert_eq!(
            regex.replacement(text, &(0..9), "$2=$1", 100).as_deref(),
            Some("value=key")
        );
        let words = pattern("key", WORDS);
        assert_eq!(
            words.replacement(text, &(0..3), "$1", 100).as_deref(),
            Some("$1")
        );
    }

    #[test]
    fn replacement_of_a_range_that_is_not_a_match_is_the_template() {
        let regex = pattern("o", REGEX);
        assert_eq!(
            regex.replacement("foo", &(0..2), "$0$0", 100).as_deref(),
            Some("$0$0")
        );
    }

    #[test]
    fn replace_all_counts_and_expands() {
        let regex = pattern(r"(\d+)", REGEX);
        let (text, count) = regex.replaced("a1 b22 c", "<$1>", 100).unwrap();
        assert_eq!((text.as_str(), count), ("a<1> b<22> c", 2));
        let words = pattern("a", WORDS);
        let (text, count) = words.replaced("a ab a", "$&", 100).unwrap();
        assert_eq!((text.as_str(), count), ("$& ab $&", 2));
    }

    #[test]
    fn replace_all_without_matches_keeps_the_text() {
        let regex = pattern("x*", REGEX);
        assert_eq!(regex.replaced("abc", "-", 0), Some(("abc".to_owned(), 0)));
    }

    #[test]
    fn whole_words_may_start_or_end_with_a_symbol() {
        let text = "C++ C++x xC++ (C++)";
        assert_eq!(spans("C++", WORDS, text), [(0, 3), (15, 18)]);
        let (changed, count) = pattern("C++", WORDS).replaced(text, "Rust", 100).unwrap();
        assert_eq!((changed.as_str(), count), ("Rust C++x xC++ (Rust)", 2));
        let one = pattern("C++", WORDS).replacement(text, &(15..18), "Rust", 100);
        assert_eq!(one.as_deref(), Some("Rust"));
    }

    #[test]
    fn whole_word_expressions_do_not_match_inside_words() {
        let options = SearchOptions {
            regex: true,
            ..WORDS
        };
        assert_eq!(spans(r"\d+", options, "a12 12 b_3 (4)"), [(4, 6), (12, 13)]);
    }

    #[test]
    fn replace_all_refuses_a_result_over_the_limit() {
        let words = pattern("a", WORDS);
        // "a a" becomes "bbb bbb": 7 bytes.
        assert_eq!(words.replaced("a a", "bbb", 7).map(|r| r.1), Some(2));
        assert_eq!(words.replaced("a a", "bbb", 6), None);
        let regex = pattern("(a)", REGEX);
        assert!(regex.replaced("aa", "$1$1$1", 6).is_some());
        assert_eq!(regex.replaced("aa", "$1$1$1", 5), None);
        // A text over the limit may shrink but not grow.
        assert!(words.replaced("a a", "", 1).is_some());
        assert_eq!(words.replaced("a a", "bb", 1), None);
    }

    #[test]
    fn a_capture_referenced_many_times_is_refused_before_it_is_built() {
        let regex = pattern("(.+)", REGEX);
        let text = "x".repeat(1000);
        let template = "${1}".repeat(1000);
        // A million bytes would be built; the budget is 2,000.
        assert_eq!(regex.replaced(&text, &template, 2000), None);
        assert_eq!(regex.replacement(&text, &(0..1000), &template, 2000), None);
        // Two copies fit exactly.
        let (changed, count) = regex.replaced(&text, "$1$1", 2000).unwrap();
        assert_eq!((changed.len(), count), (2000, 1));
        let one = regex.replacement(&text, &(0..1000), "${1}${1}", 2000);
        assert_eq!(one.map(|text| text.len()), Some(2000));
        assert_eq!(regex.replaced(&text, "$1$1$1", 2000), None);
    }

    #[test]
    fn expansion_follows_the_template_syntax_of_the_regex_crate() {
        let source = r"(?<key>\w+)=(\w+)";
        let regex = pattern(source, REGEX);
        let known = regex::Regex::new(source).unwrap();
        let text = "ab=cd";
        let found = 0..5;
        for template in [
            "${key}:$2",
            "$$1$2",
            "$key_x|$2",
            "$9",
            "${2}x",
            "$",
            "${",
            "$2$2",
        ] {
            let mut expected = String::new();
            let captures = known.captures(text).unwrap();
            captures.expand(template, &mut expected);
            assert_eq!(
                regex.replacement(text, &found, template, 100).as_deref(),
                Some(expected.as_str()),
                "{template}"
            );
        }
    }

    #[test]
    fn replace_all_counts_the_text_it_makes_not_a_projection() {
        let regex = pattern("a|b+", REGEX);
        // The first match grows the text; the second shrinks it again.
        let (changed, count) = regex.replaced("abbbbb", "XX", 6).unwrap();
        assert_eq!((changed.as_str(), count), ("XXXX", 2));
        assert_eq!(regex.replaced("abbbbb", "XXXX", 6), None);
    }

    fn lengths(lines: &'static [usize]) -> impl Fn(usize) -> usize {
        move |line| lines[line]
    }

    #[test]
    fn locate_reads_line_and_column() {
        let at = |input| locate(input, 3, lengths(&[4, 0, 2]));
        assert_eq!(at("2"), Ok(TextPoint::new(2, 1)));
        assert_eq!(at(" 1:5 "), Ok(TextPoint::new(1, 5)));
        assert_eq!(at("3 : 3"), Ok(TextPoint::new(3, 3)));
        assert_eq!(at("2:1"), Ok(TextPoint::new(2, 1)));
    }

    #[test]
    fn locate_ends_at_the_end_of_the_line_and_the_document() {
        let at = |input| locate(input, 3, lengths(&[4, 0, 2]));
        assert_eq!(at("4"), Ok(TextPoint::new(3, 1)));
        assert_eq!(at("99:99"), Ok(TextPoint::new(3, 3)));
        assert_eq!(at("1:6"), Ok(TextPoint::new(1, 5)));
        assert_eq!(at("2:2"), Ok(TextPoint::new(2, 1)));
    }

    #[test]
    fn locate_rejects_text_that_is_not_a_number() {
        for input in [
            "", "0", "x", "1:", ":1", "1:0", "-1", "+1", "1:2:3", "1.5", " ",
        ] {
            let error = locate(input, 3, lengths(&[1, 1, 1])).unwrap_err();
            assert_eq!(
                error, "Enter a line number, or line:column, counting from 1",
                "{input:?}"
            );
        }
    }
}
