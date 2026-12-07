//! Searching and replacing text, and reading a place typed by the user.
//!
//! Plain searches (no whole-word or regular-expression option) are the
//! editor component's own search. A [`Pattern`] covers what it lacks: whole
//! words and regular expressions, with the same case option.

use crate::TextPoint;
use regex::{Captures, Regex, RegexBuilder};
use regex_automata::util::interpolate;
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

/// Whether replacing `count` matches that cover `matched` bytes of a text of
/// `text_len` bytes with `template_len` bytes each stays within `limit`.
/// Used for searches that do not build the new text here.
pub fn fits_after_replacing(
    text_len: usize,
    matched: usize,
    count: usize,
    template_len: usize,
    limit: usize,
) -> bool {
    let size = count
        .checked_mul(template_len)
        .and_then(|added| text_len.checked_sub(matched)?.checked_add(added));
    size.is_some_and(|size| size <= allowed_size(text_len, limit))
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
    /// A literal query, found anywhere, which the editor component searches.
    pub fn is_plain(self) -> bool {
        !self.whole_word && !self.regex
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
    /// Compiles `query`. An invalid regular expression is an error that names
    /// the problem in one line.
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
        let regex = RegexBuilder::new(&source)
            .case_insensitive(!options.case_sensitive)
            .size_limit(PATTERN_LIMIT)
            .build()
            .map_err(|error| format!("Invalid regular expression: {}", reason(&error)))?;
        Ok(Self {
            regex,
            expands: options.regex,
        })
    }

    /// The byte ranges of the non-empty matches in `text`, in order, at most
    /// [`MAX_MATCHES`].
    pub fn matches(&self, text: &str) -> Vec<Range<usize>> {
        self.regex
            .find_iter(text)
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
        let captures = self
            .expands
            .then(|| self.regex.captures_at(text, found.start))
            .flatten()
            .filter(|captures| captures.get(0).is_some_and(|all| all.range() == *found));
        match captures {
            Some(captures) => self.expand(&captures, template, room),
            None => (template.len() <= room).then(|| template.to_owned()),
        }
    }

    /// `text` with every non-empty match replaced as [`Self::replacement`]
    /// says, and how many matches that was. `None` when the result would be
    /// larger than `limit` bytes (or than `text`, if that is larger already).
    /// Memory use follows `limit` and `text`, not the number of capture
    /// references in `template`.
    pub fn replace_all(&self, text: &str, template: &str, limit: usize) -> Option<(String, usize)> {
        let limit = allowed_size(text.len(), limit);
        let mut result = String::new();
        let (mut copied, mut count) = (0, 0);
        for captures in self.regex.captures_iter(text) {
            let all = captures.get(0).expect("a match has group zero");
            if all.is_empty() {
                continue;
            }
            result.push_str(&text[copied..all.start()]);
            let room = limit.checked_sub(result.len())?;
            result.push_str(&self.expand(&captures, template, room)?);
            copied = all.end();
            count += 1;
        }
        if result.len() + (text.len() - copied) > limit {
            return None;
        }
        result.push_str(&text[copied..]);
        Some((result, count))
    }

    /// What `template` stands for in the match `captures`, or `None` if that
    /// is longer than `room` bytes. A capture that would pass `room` is not
    /// copied, so the text built stays small however often it is referenced.
    fn expand(&self, captures: &Captures<'_>, template: &str, room: usize) -> Option<String> {
        if !self.expands {
            return (template.len() <= room).then(|| template.to_owned());
        }
        expand_captures(
            template,
            room,
            |index| captures.get(index).map(|found| found.as_str()),
            |name| {
                self.regex
                    .capture_names()
                    .position(|found| found == Some(name))
            },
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

/// The last line of a regular-expression error, which holds its reason.
fn reason(error: &regex::Error) -> String {
    let text = error.to_string();
    let last = text.lines().last().unwrap_or_default().trim();
    last.strip_prefix("error: ").unwrap_or(last).to_owned()
}

/// Reads `line` or `line:column`, both counted from one, and checks them
/// against a document of `lines` lines. `line_chars(n)` is the number of
/// characters of the zero-based line `n`, without its line ending. A missing
/// column is the start of the line. The error says what to correct.
pub fn locate(
    input: &str,
    lines: usize,
    line_chars: impl Fn(usize) -> usize,
) -> Result<TextPoint, String> {
    let (line, column) = match input.trim().split_once(':') {
        Some((line, column)) => (number(line)?, Some(number(column)?)),
        None => (number(input)?, None),
    };
    if line > lines {
        return Err(format!(
            "Line {line} is outside the document, which has {lines} {}",
            if lines == 1 { "line" } else { "lines" }
        ));
    }
    let last = line_chars(line - 1) + 1;
    let column = column.unwrap_or(1);
    if column > last {
        return Err(format!(
            "Column {column} is outside line {line}, which has columns 1 to {last}"
        ));
    }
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

    /// The matches of `query` in `text` as start and end offsets.
    fn spans(query: &str, options: SearchOptions, text: &str) -> Vec<(usize, usize)> {
        let found = pattern(query, options).matches(text);
        found.iter().map(|found| (found.start, found.end)).collect()
    }

    #[test]
    fn plain_options_are_the_editor_components_search() {
        assert!(SearchOptions::default().is_plain());
        assert!(!WORDS.is_plain());
        assert!(!REGEX.is_plain());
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
        assert_eq!(pattern("cat", WORDS).matches("Cat cat").len(), 2);
    }

    #[test]
    fn regular_expressions_skip_empty_matches() {
        assert_eq!(spans("o*", REGEX, "foo bar"), [(1, 3)]);
    }

    #[test]
    fn an_empty_query_matches_nothing() {
        assert!(pattern("", REGEX).matches("text").is_empty());
        assert!(pattern("", WORDS).matches("text").is_empty());
    }

    #[test]
    fn matches_are_limited() {
        let text = "a".repeat(MAX_MATCHES + 10);
        assert_eq!(pattern("a", REGEX).matches(&text).len(), MAX_MATCHES);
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
        assert!(error.starts_with("Invalid regular expression: "), "{error}");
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
        let (text, count) = regex.replace_all("a1 b22 c", "<$1>", 100).unwrap();
        assert_eq!((text.as_str(), count), ("a<1> b<22> c", 2));
        let words = pattern("a", WORDS);
        let (text, count) = words.replace_all("a ab a", "$&", 100).unwrap();
        assert_eq!((text.as_str(), count), ("$& ab $&", 2));
    }

    #[test]
    fn replace_all_without_matches_keeps_the_text() {
        let regex = pattern("x*", REGEX);
        assert_eq!(
            regex.replace_all("abc", "-", 0),
            Some(("abc".to_owned(), 0))
        );
    }

    #[test]
    fn whole_words_may_start_or_end_with_a_symbol() {
        let text = "C++ C++x xC++ (C++)";
        assert_eq!(spans("C++", WORDS, text), [(0, 3), (15, 18)]);
        let (changed, count) = pattern("C++", WORDS)
            .replace_all(text, "Rust", 100)
            .unwrap();
        assert_eq!((changed.as_str(), count), ("Rust C++x xC++ (Rust)", 2));
        let found = pattern("C++", WORDS).matches(text);
        let one = pattern("C++", WORDS).replacement(text, &found[1], "Rust", 100);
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
        assert_eq!(words.replace_all("a a", "bbb", 7).map(|r| r.1), Some(2));
        assert_eq!(words.replace_all("a a", "bbb", 6), None);
        let regex = pattern("(a)", REGEX);
        assert!(regex.replace_all("aa", "$1$1$1", 6).is_some());
        assert_eq!(regex.replace_all("aa", "$1$1$1", 5), None);
        // A text over the limit may shrink but not grow.
        assert!(words.replace_all("a a", "", 1).is_some());
        assert_eq!(words.replace_all("a a", "bb", 1), None);
    }

    #[test]
    fn a_capture_referenced_many_times_is_refused_before_it_is_built() {
        let regex = pattern("(.+)", REGEX);
        let text = "x".repeat(1000);
        let template = "${1}".repeat(1000);
        // A million bytes would be built; the budget is 2,000.
        assert_eq!(regex.replace_all(&text, &template, 2000), None);
        assert_eq!(regex.replacement(&text, &(0..1000), &template, 2000), None);
        // Two copies fit exactly.
        let (changed, count) = regex.replace_all(&text, "$1$1", 2000).unwrap();
        assert_eq!((changed.len(), count), (2000, 1));
        let one = regex.replacement(&text, &(0..1000), "${1}${1}", 2000);
        assert_eq!(one.map(|text| text.len()), Some(2000));
        assert_eq!(regex.replace_all(&text, "$1$1$1", 2000), None);
    }

    #[test]
    fn expansion_follows_the_template_syntax_of_the_regex_crate() {
        let regex = pattern(r"(?<key>\w+)=(\w+)", REGEX);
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
            regex
                .regex
                .captures(text)
                .unwrap()
                .expand(template, &mut expected);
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
        let (changed, count) = regex.replace_all("abbbbb", "XX", 6).unwrap();
        assert_eq!((changed.as_str(), count), ("XXXX", 2));
        assert_eq!(regex.replace_all("abbbbb", "XXXX", 6), None);
    }

    #[test]
    fn the_size_after_replacing_is_checked_without_overflow() {
        assert!(fits_after_replacing(10, 4, 2, 3, 12));
        assert!(!fits_after_replacing(10, 4, 2, 3, 11));
        assert!(fits_after_replacing(10, 10, 5, 0, 0));
        assert!(!fits_after_replacing(10, 2, usize::MAX, 2, usize::MAX));
        assert!(!fits_after_replacing(10, 11, 1, 1, 100));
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
    fn locate_rejects_places_outside_the_document() {
        let at = |input| locate(input, 3, lengths(&[4, 0, 2]));
        assert_eq!(
            at("4").unwrap_err(),
            "Line 4 is outside the document, which has 3 lines"
        );
        assert_eq!(
            locate("2", 1, lengths(&[0])).unwrap_err(),
            "Line 2 is outside the document, which has 1 line"
        );
        assert_eq!(
            at("1:6").unwrap_err(),
            "Column 6 is outside line 1, which has columns 1 to 5"
        );
        assert!(at("2:2").is_err());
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
