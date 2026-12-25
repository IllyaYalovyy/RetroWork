//! Plain text as part of a formatted one.

/// `text` written so that Markdown shows exactly its words and lines, whatever
/// they contain.
pub fn markdown_text(text: &str) -> String {
    let mut written = String::with_capacity(text.len() * 2);
    let mut lines = text.lines().map(str::trim_end).peekable();
    while let Some(line) = lines.next() {
        let words = line.trim_start();
        // Spaces at the start of a line are dropped or make it a block of code.
        written.extend(line[..line.len() - words.len()].chars().map(|_| '\u{a0}'));
        for character in words.chars() {
            if character.is_ascii_punctuation() {
                written.push('\\');
            }
            written.push(character);
        }
        if let Some(next) = lines.peek() {
            let break_line = !line.is_empty() && !next.is_empty();
            written.push_str(if break_line { "\\\n" } else { "\n" });
        }
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_keeps_its_signs_lines_and_indentation() {
        assert_eq!(markdown_text("a *b* <c>"), "a \\*b\\* \\<c\\>");
        assert_eq!(
            markdown_text("1. x\n  # y  \n\nz"),
            "1\\. x\\\n\u{a0}\u{a0}\\# y\n\nz"
        );
        assert_eq!(markdown_text(""), "");
    }
}
