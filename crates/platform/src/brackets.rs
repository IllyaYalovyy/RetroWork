//! Finding the bracket that matches the one at the cursor in Rust source.
//!
//! The editor component has no bracket matching and keeps its syntax tree to
//! itself, so this reads the text directly. It skips what is not code in Rust:
//! comments, string and character literals, and the quote that starts a
//! lifetime. Only `()`, `[]` and `{}` count.

/// Documents longer than this many bytes are not scanned, so finding a match
/// stays fast on the largest sources.
pub const MAX_SCANNED_BYTES: usize = 1024 * 1024;

/// The offsets of the bracket at the cursor and of its partner, as
/// `(opening, closing)`.
///
/// `cursor` is a byte offset. The bracket just before the cursor is used
/// first, then the one just after it. `None` when neither is a bracket in
/// code, when it has no partner, or when `text` is longer than
/// [`MAX_SCANNED_BYTES`].
pub fn matching_bracket(text: &str, cursor: usize) -> Option<(usize, usize)> {
    if text.len() > MAX_SCANNED_BYTES || cursor > text.len() {
        return None;
    }
    let bytes = text.as_bytes();
    let before = cursor.checked_sub(1);
    [before, Some(cursor)]
        .into_iter()
        .flatten()
        .filter(|&at| bytes.get(at).is_some_and(|byte| is_bracket(*byte)))
        .find_map(|at| partner(text, at))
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
fn partner(text: &str, target: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut open: Vec<usize> = Vec::new();
    // Whether the target was pushed as an opener. It then stays on the stack
    // until its closer comes, which returns.
    let mut target_open = false;
    let mut at = 0;
    while at < bytes.len() {
        if at > target && !target_open {
            // The bracket was inside a comment or a literal, or is a closer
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
                at = skip_literal(bytes, at);
                continue;
            }
        }
        at += 1;
    }
    None
}

/// The offset of the byte after the comment or literal that starts at `at`,
/// or `at + 1` when `at` starts neither.
fn skip_literal(bytes: &[u8], at: usize) -> usize {
    let next = |offset: usize| bytes.get(at + offset).copied();
    match bytes[at] {
        b'/' if next(1) == Some(b'/') => line_end(bytes, at),
        b'/' if next(1) == Some(b'*') => block_comment_end(bytes, at),
        b'"' => string_end(bytes, at + 1),
        b'r' if starts_raw_string(bytes, at) => raw_string_end(bytes, at),
        b'\'' => character_end(bytes, at),
        _ => at + 1,
    }
}

fn line_end(bytes: &[u8], at: usize) -> usize {
    bytes[at..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(bytes.len(), |index| at + index)
}

/// Block comments nest in Rust.
fn block_comment_end(bytes: &[u8], at: usize) -> usize {
    let mut depth = 0;
    let mut index = at;
    while index + 1 < bytes.len() {
        match (bytes[index], bytes[index + 1]) {
            (b'/', b'*') => {
                depth += 1;
                index += 2;
            }
            (b'*', b'/') => {
                depth -= 1;
                index += 2;
                if depth == 0 {
                    return index;
                }
            }
            _ => index += 1,
        }
    }
    bytes.len()
}

/// The offset after the closing quote of a string whose contents start at `at`.
fn string_end(bytes: &[u8], mut at: usize) -> usize {
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'"' => return at + 1,
            _ => at += 1,
        }
    }
    bytes.len()
}

fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Whether the `r` at `at` opens a raw string such as `r"…"` or `br#"…"#`,
/// rather than ending an identifier.
fn starts_raw_string(bytes: &[u8], at: usize) -> bool {
    let after = &bytes[at + 1..];
    let hashes = after.iter().take_while(|byte| **byte == b'#').count();
    let prefix = match at {
        0 => None,
        _ => Some(bytes[at - 1]),
    };
    let standalone = |index: usize| index == 0 || !is_identifier_byte(bytes[index - 1]);
    let after_prefix = matches!(prefix, Some(b'b' | b'c')) && standalone(at - 1);
    after.get(hashes) == Some(&b'"') && (standalone(at) || after_prefix)
}

fn raw_string_end(bytes: &[u8], at: usize) -> usize {
    let hashes = bytes[at + 1..]
        .iter()
        .take_while(|byte| **byte == b'#')
        .count();
    let mut closing = vec![b'"'];
    closing.extend(std::iter::repeat_n(b'#', hashes));
    let contents = at + hashes + 2;
    bytes[contents..]
        .windows(closing.len())
        .position(|window| window == closing)
        .map_or(bytes.len(), |index| contents + index + closing.len())
}

/// The offset after the character literal at `at`, or after the lone quote of
/// a lifetime or label.
fn character_end(bytes: &[u8], at: usize) -> usize {
    if bytes.get(at + 1) == Some(&b'\\') {
        // The escaped character is skipped: it may itself be a quote.
        let rest = bytes.get(at + 3..).unwrap_or_default();
        return (rest.iter().position(|byte| *byte == b'\''))
            .map_or(at + 1, |index| at + 4 + index);
    }
    // A UTF-8 character is one lead byte and its continuation bytes.
    let width = bytes[at + 1..]
        .iter()
        .take(4)
        .enumerate()
        .skip(1)
        .find(|(_, byte)| (**byte & 0xC0) != 0x80)
        .map_or(1, |(index, _)| index);
    match bytes.get(at + 1 + width) {
        Some(b'\'') => at + width + 2,
        _ => at + 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pair for the cursor marked `|` in `marked`.
    fn pair(marked: &str) -> Option<(usize, usize)> {
        let cursor = marked.find('|').unwrap();
        matching_bracket(&marked.replacen('|', "", 1), cursor)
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
    fn a_deeply_nested_opener_is_matched_after_a_long_run_of_text() {
        let depth = 50_000;
        let text = format!(
            "{}{}{}",
            "(".repeat(depth),
            " ".repeat(MAX_SCANNED_BYTES - 2 * depth),
            ")".repeat(depth)
        );
        assert_eq!(matching_bracket(&text, 1), Some((0, text.len() - 1)));
        let innermost = (depth - 1, text.len() - depth);
        assert_eq!(matching_bracket(&text, depth), Some(innermost));
    }

    #[test]
    fn large_documents_are_not_scanned() {
        let text = format!("(){}", " ".repeat(MAX_SCANNED_BYTES));
        assert_eq!(matching_bracket(&text, 0), None);
        assert_eq!(matching_bracket("()", 3), None);
    }
}
