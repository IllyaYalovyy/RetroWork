//! Finding the bracket that matches the one at the cursor.
//!
//! The editor component has no bracket matching and keeps its syntax tree to
//! itself, so this reads the text directly. It skips what is not code by the rules
//! of the language: comments, strings and other quoted texts. Only `()`, `[]` and
//! `{}` count.

use crate::{BlockComment, Quoted, SourceLanguage};

/// Documents longer than this many bytes are not scanned, so finding a match
/// stays fast on the largest sources.
pub const MAX_SCANNED_BYTES: usize = 1024 * 1024;

/// The offsets of the bracket at the cursor and of its partner, as
/// `(opening, closing)`, in a text of `language`.
///
/// `cursor` is a byte offset. The bracket just before the cursor is used
/// first, then the one just after it. `None` when neither is a bracket in
/// code, when it has no partner, or when `text` is longer than
/// [`MAX_SCANNED_BYTES`].
pub fn matching_bracket(
    language: &SourceLanguage,
    text: &str,
    cursor: usize,
) -> Option<(usize, usize)> {
    if text.len() > MAX_SCANNED_BYTES || cursor > text.len() {
        return None;
    }
    let bytes = text.as_bytes();
    let code = Code::new(language, bytes);
    let before = cursor.checked_sub(1);
    [before, Some(cursor)]
        .into_iter()
        .flatten()
        .filter(|&at| bytes.get(at).is_some_and(|byte| is_bracket(*byte)))
        .find_map(|at| partner(&code, at))
}

fn is_bracket(byte: u8) -> bool {
    matches!(byte, b'(' | b')' | b'[' | b']' | b'{' | b'}')
}

fn opener_of(closer: u8) -> u8 {
    match closer {
        b')' => b'(',
        b']' => b'[',
        _ => b'{',
    }
}

/// The pair that contains the bracket at `target`, if it is one in code.
fn partner(code: &Code<'_>, target: usize) -> Option<(usize, usize)> {
    let bytes = code.bytes;
    let mut open: Vec<usize> = Vec::new();
    // Whether the target was pushed as an opener. It then stays on the stack
    // until its closer comes, which returns.
    let mut target_open = false;
    let mut at = 0;
    while at < bytes.len() {
        if at > target && !target_open {
            // The bracket was inside a comment or quotes, or is a closer
            // that matched nothing.
            return None;
        }
        let byte = bytes[at];
        match byte {
            b'(' | b'[' | b'{' => {
                target_open |= at == target;
                open.push(at);
            }
            b')' | b']' | b'}' => {
                if let Some(&start) = open.last()
                    && bytes[start] == opener_of(byte)
                {
                    open.pop();
                    if start == target || at == target {
                        return Some((start, at));
                    }
                } else if at == target {
                    return None;
                }
            }
            _ => {
                at = code.next(at);
                continue;
            }
        }
        at += 1;
    }
    None
}

/// A text with the rules of its language.
struct Code<'a> {
    language: &'a SourceLanguage,
    bytes: &'a [u8],
    /// The bytes that can start something else than code. All others are passed quickly.
    starts: [bool; 256],
}

impl<'a> Code<'a> {
    fn new(language: &'a SourceLanguage, bytes: &'a [u8]) -> Self {
        let mut starts = [false; 256];
        let signs = (language.quoted.iter().map(|quoted| quoted.open))
            .chain(language.line_comment.map(|comment| comment.sign))
            .chain(language.block_comment.map(|comment| comment.open))
            .chain(language.escapes_code.then_some("\\"));
        for first in signs.filter_map(|sign| sign.bytes().next()) {
            starts[usize::from(first)] = true;
        }
        Self {
            language,
            bytes,
            starts,
        }
    }

    fn has(&self, at: usize, sign: &str) -> bool {
        (self.bytes.get(at..)).is_some_and(|rest| rest.starts_with(sign.as_bytes()))
    }

    /// The offset after the comment or the quoted text that starts at `at`, or `at + 1`
    /// when neither does.
    fn next(&self, at: usize) -> usize {
        if !self.starts[usize::from(self.bytes[at])] {
            return at + 1;
        }
        if self.language.escapes_code && self.bytes[at] == b'\\' {
            return at + 2;
        }
        let block = (self.language.block_comment).filter(|comment| self.has(at, comment.open));
        if let Some(comment) = block {
            return self.after_block(at, &comment);
        }
        if let Some(end) =
            (self.language.quoted.iter()).find_map(|quoted| self.after_quoted(at, quoted))
        {
            return end;
        }
        let before = at.checked_sub(1).map(|before| self.bytes[before]);
        let line = self.language.line_comment.filter(|comment| {
            let is_apart = before.is_none_or(|byte| byte.is_ascii_whitespace());
            self.has(at, comment.sign) && (is_apart || !comment.after_space)
        });
        match line {
            Some(_) => self.find(at, "\n").unwrap_or(self.bytes.len()),
            None => at + 1,
        }
    }

    /// Where `sign` is next, from `at` on.
    fn find(&self, at: usize, sign: &str) -> Option<usize> {
        (at..self.bytes.len()).find(|at| self.has(*at, sign))
    }

    fn after_block(&self, start: usize, comment: &BlockComment) -> usize {
        let mut depth = 1;
        let mut at = start + comment.open.len();
        while at < self.bytes.len() {
            if self.has(at, comment.close) {
                depth -= 1;
                at += comment.close.len();
                if depth == 0 {
                    return at;
                }
            } else if comment.nests && self.has(at, comment.open) {
                depth += 1;
                at += comment.open.len();
            } else {
                at += 1;
            }
        }
        at
    }

    /// The offset after the text that `quoted` describes, if one starts at `at`. One
    /// without an end goes on to the end of the text.
    fn after_quoted(&self, at: usize, quoted: &Quoted) -> Option<usize> {
        let is_word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
        if is_word(quoted.open.as_bytes()[0]) && at > 0 && is_word(self.bytes[at - 1]) {
            return None;
        }
        let Some(fence) = quoted.fence else {
            return (self.has(at, quoted.open))
                .then(|| self.after_text(at + quoted.open.len(), quoted, quoted.close))
                .flatten();
        };
        let (last, _) = quoted.open.char_indices().next_back()?;
        let (prefix, sign) = quoted.open.split_at(last);
        if !self.has(at, prefix) {
            return None;
        }
        let fences = self.bytes[at + prefix.len()..].iter();
        let count = (fences.take_while(|byte| char::from(**byte) == fence)).count();
        let after = at + prefix.len() + count;
        if !self.has(after, sign) {
            return None;
        }
        let close = format!("{}{}", quoted.close, fence.to_string().repeat(count));
        self.after_text(after + sign.len(), quoted, &close)
    }

    /// The offset after `close` for the text that starts at `at`.
    fn after_text(&self, mut at: usize, quoted: &Quoted, close: &str) -> Option<usize> {
        let is_escaped = |at: usize| quoted.escapes && self.has(at, "\\");
        if quoted.is_character {
            if is_escaped(at) {
                // The escaped character is skipped: it may itself be a quote.
                return Some(self.find(at + 2, close)? + close.len());
            }
            // A UTF-8 character is one lead byte and its continuation bytes.
            at += 1;
            while (self.bytes.get(at)).is_some_and(|byte| byte & 0xC0 == 0x80) {
                at += 1;
            }
            return self.has(at, close).then_some(at + close.len());
        }
        while at < self.bytes.len() {
            if is_escaped(at) {
                at += 2;
            } else if self.has(at, close) {
                return Some(at + close.len());
            } else {
                at += 1;
            }
        }
        Some(self.bytes.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LineComment;

    /// A language with all kinds of quotes and comments, which are those of Rust.
    fn rust() -> SourceLanguage {
        const ESCAPED: Quoted = Quoted {
            escapes: true,
            ..Quoted::new("\"", "\"")
        };
        const RAW: Quoted = Quoted {
            fence: Some('#'),
            ..Quoted::new("r\"", "\"")
        };
        SourceLanguage {
            line_comment: Some(LineComment::new("//")),
            block_comment: Some(BlockComment {
                open: "/*",
                close: "*/",
                nests: true,
            }),
            quoted: &[
                ESCAPED,
                RAW,
                Quoted {
                    open: "br\"",
                    ..RAW
                },
                Quoted {
                    open: "'",
                    close: "'",
                    is_character: true,
                    ..ESCAPED
                },
            ],
            ..SourceLanguage::default()
        }
    }

    /// The pair for the cursor marked `|` in `marked`.
    fn pair_in(language: &SourceLanguage, marked: &str) -> Option<(usize, usize)> {
        let cursor = marked.find('|').unwrap();
        matching_bracket(language, &marked.replacen('|', "", 1), cursor)
    }

    /// The same in Rust.
    fn pair(marked: &str) -> Option<(usize, usize)> {
        pair_in(&rust(), marked)
    }

    #[test]
    fn the_bracket_after_or_before_the_cursor_finds_its_partner() {
        assert_eq!(pair("f|(a)"), Some((1, 3)));
        assert_eq!(pair("f(a|)"), Some((1, 3)));
        assert_eq!(pair("f(a)|"), Some((1, 3)));
        assert_eq!(pair("f(|a)"), Some((1, 3)));
        assert_eq!(pair("|(a)"), Some((0, 2)));
    }

    #[test]
    fn the_bracket_before_the_cursor_wins() {
        assert_eq!(pair("(a)|[b]"), Some((0, 2)));
    }

    #[test]
    fn nested_brackets_match_by_kind_and_depth() {
        assert_eq!(pair("{ [ ( ) ] |}"), Some((0, 10)));
        assert_eq!(pair("{ [ |( ) ] }"), Some((4, 6)));
        assert_eq!(pair("{ [| ( ) ] }"), Some((2, 8)));
    }

    #[test]
    fn a_bracket_without_a_partner_has_no_match() {
        assert_eq!(pair("|(a"), None);
        assert_eq!(pair("a)|"), None);
        assert_eq!(pair("(]|"), None);
        assert_eq!(pair("no brackets|"), None);
        assert_eq!(pair("|"), None);
    }

    #[test]
    fn comments_and_literals_hide_their_brackets() {
        assert_eq!(pair("(\"a)\"|)"), Some((0, 5)));
        assert_eq!(pair("(// )\n|)"), Some((0, 6)));
        assert_eq!(pair("(/* ) /* ) */ ) */|)"), Some((0, 18)));
        assert_eq!(pair("(r#\" \" ) \"#|)"), Some((0, 11)));
        assert_eq!(pair("(br\")\"|)"), Some((0, 6)));
        assert_eq!(pair("(')'|)"), Some((0, 4)));
        assert_eq!(pair("('\\''|)"), Some((0, 5)));
        assert_eq!(pair("('é'|)"), Some((0, 5)));
        assert_eq!(pair("(\"a\\\")\"|)"), Some((0, 7)));
    }

    #[test]
    fn a_bracket_inside_a_literal_or_comment_has_no_match() {
        assert_eq!(pair("\"(|)\""), None);
        assert_eq!(pair("// (|)\n"), None);
        assert_eq!(pair("/* ( */ |)"), None);
    }

    #[test]
    fn a_lifetime_is_not_a_character_literal() {
        assert_eq!(pair("fn f<'a>(x: &'a (u8))|"), Some((8, 20)));
        assert_eq!(pair("(&'static str|)"), Some((0, 13)));
        assert_eq!(pair("'outer: loop { |}"), Some((13, 15)));
    }

    #[test]
    fn identifiers_ending_in_r_do_not_start_raw_strings() {
        assert_eq!(pair("(bar\"x\"|)"), Some((0, 7)));
        assert_eq!(pair("(r|)"), Some((0, 2)));
    }

    #[test]
    fn unterminated_literals_run_to_the_end() {
        assert_eq!(pair("(\"abc|"), None);
        assert_eq!(pair("(/* abc|"), None);
        assert_eq!(pair("(r#\"abc|"), None);
        assert_eq!(pair("|('\\"), None);
    }

    #[test]
    fn each_language_has_its_own_comments_and_quotes() {
        const PLAIN: Quoted = Quoted::new("'", "'");
        let shell = SourceLanguage {
            line_comment: Some(LineComment {
                after_space: true,
                ..LineComment::new("#")
            }),
            quoted: &[PLAIN],
            escapes_code: true,
            ..SourceLanguage::default()
        };
        // A single quote surrounds any text, in which a backslash means nothing.
        assert_eq!(pair_in(&shell, "(echo 'a) \\'|)"), Some((0, 12)));
        assert_eq!(pair_in(&shell, "(\\' \\)|)"), Some((0, 6)));
        assert_eq!(pair_in(&shell, "{ # don't }\n|}"), Some((0, 12)));
        assert_eq!(pair_in(&shell, "{ $# ${#a} |}"), Some((0, 11)));
        assert_eq!(pair_in(&shell, "{ // }|"), Some((0, 5)));

        let style = SourceLanguage {
            block_comment: Some(BlockComment {
                open: "/*",
                close: "*/",
                nests: false,
            }),
            ..SourceLanguage::default()
        };
        assert_eq!(pair_in(&style, "{ /* } /* */ }|"), Some((0, 13)));

        let same_signs = SourceLanguage {
            block_comment: Some(BlockComment {
                open: "###",
                close: "###",
                nests: false,
            }),
            ..SourceLanguage::default()
        };
        assert_eq!(pair_in(&same_signs, "{ ### } ### }|"), Some((0, 12)));
    }

    #[test]
    fn a_deeply_nested_opener_is_matched_after_a_long_run_of_text() {
        let depth = 50_000;
        let text = format!(
            "{}{}{}",
            "(".repeat(depth),
            " ".repeat(MAX_SCANNED_BYTES - 2 * depth),
            ")".repeat(depth)
        );
        assert_eq!(
            matching_bracket(&rust(), &text, 1),
            Some((0, text.len() - 1))
        );
        let innermost = (depth - 1, text.len() - depth);
        assert_eq!(matching_bracket(&rust(), &text, depth), Some(innermost));
    }

    #[test]
    fn large_documents_are_not_scanned() {
        let text = format!("(){}", " ".repeat(MAX_SCANNED_BYTES));
        assert_eq!(matching_bracket(&rust(), &text, 0), None);
        assert_eq!(matching_bracket(&rust(), "()", 3), None);
    }
}
