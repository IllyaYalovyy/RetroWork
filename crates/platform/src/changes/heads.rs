//! The lines that tell in which part of a file some code is: the heads of the
//! function and the type around it, or the titles above it.
//!
//! They are found by the indentation, so this is quick enough for each edit and
//! works for code that does not parse.

use std::path::Path;

/// The words that start a declaration in Rust.
const RUST: [&str; 11] = [
    "const",
    "enum",
    "fn",
    "impl",
    "macro_rules!",
    "mod",
    "static",
    "struct",
    "trait",
    "type",
    "union",
];

/// The words that do so in other usual languages, beside those of Rust.
const OTHERS: [&str; 10] = [
    "class",
    "def",
    "extension",
    "func",
    "function",
    "interface",
    "module",
    "namespace",
    "object",
    "protocol",
];

/// The words that start a line which is no declaration, even if one of the words
/// above follows.
const STATEMENTS: [&str; 10] = [
    "case", "elif", "else", "for", "if", "let", "match", "return", "switch", "while",
];

/// A line that starts the part of a file that some code is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Head<'a> {
    /// The zero-based line.
    pub line: usize,
    /// What it says, without the bracket at its end.
    pub text: &'a str,
}

impl Head<'_> {
    /// Whether one of its first words starts a declaration.
    fn is_declaration(&self, is_rust: bool) -> bool {
        let is_part = |letter: char| letter.is_alphanumeric() || letter == '_' || letter == '!';
        let start = self.text.split('=').next().unwrap_or_default();
        let mut words = (start.split(|letter| !is_part(letter)))
            .filter(|word| !word.is_empty())
            .take(6)
            .peekable();
        !(words.peek()).is_some_and(|word| STATEMENTS.contains(word))
            && words.any(|word| RUST.contains(&word) || !is_rust && OTHERS.contains(&word))
    }
}

/// The heads of what is around the zero-based `line` of the `text` of `file`, the
/// outermost first. In code these are the declarations, in a file without any all
/// blocks. A blank line counts as the next one with text.
pub fn heads<'a>(file: &Path, text: &'a str, line: usize) -> Vec<Head<'a>> {
    let is = |extension: &str| file.extension().is_some_and(|it| it == extension);
    if is("md") {
        return titles(text, line);
    }
    let start = match line.checked_sub(1) {
        Some(above) => text.match_indices('\n').nth(above).map(|(at, _)| at + 1),
        None => Some(0),
    };
    let own = start.and_then(|start| text[start..].lines().find(|line| !line.trim().is_empty()));
    let (Some(start), Some(own)) = (start, own) else {
        return Vec::new();
    };
    // Only lines with less indentation than this start what is around `line`. In
    // Rust each block has an end. This tells more than the indentation of `line`,
    // which may be in the middle of a string.
    let is_rust = is("rs");
    let mut depth = if is_rust {
        usize::MAX
    } else {
        indentation(own)
    };
    // The same for a block that ended before `line`.
    let mut ended = None;
    // Whether the bracket after a head was found, which starts further up then.
    let mut is_awaited = false;
    let mut found = Vec::new();
    let above = text[..start].strip_suffix('\n').unwrap_or_default();
    for (line, code) in (0..line).rev().zip(above.rsplit('\n')) {
        if depth == 0 {
            break;
        }
        let limit = ended.as_mut().unwrap_or(&mut depth);
        let (indent, content) = (indentation(code), code.trim());
        if indent >= *limit || content.is_empty() || content.starts_with("//") {
            continue;
        }
        let head = Head {
            line,
            text: content.trim_end_matches(['{', '(', '[', ':', '=', ' ']),
        };
        let closes = content.starts_with(['}', ')', ']']);
        let opens = content.ends_with(['{', '(', '[', ':'])
            || !is_rust && content.ends_with(',') && head.is_declaration(false);
        if closes && (opens || is_awaited) || content == "{" || content.starts_with("where") {
            *limit = indent + 1;
            is_awaited = true;
        } else if closes {
            ended = Some(indent + 1);
        } else if opens || is_awaited {
            is_awaited = false;
            if ended.take().is_none() && (!is_rust || head.is_declaration(true)) {
                depth = indent;
                found.push(head);
            }
        }
    }
    found.reverse();
    if found.iter().any(|head| head.is_declaration(is_rust)) {
        found.retain(|head| head.is_declaration(is_rust));
    } else if is("toml") {
        found.splice(0..0, table(above));
    }
    found
}

/// The last table that starts in some lines of a TOML file.
fn table(text: &str) -> Option<Head<'_>> {
    let (line, text) = (text.lines().enumerate())
        .filter(|(_, line)| line.starts_with('['))
        .last()?;
    let text = text.trim_end();
    Some(Head { line, text })
}

fn indentation(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The titles of the chapters around a line of a Markdown document.
fn titles(text: &str, line: usize) -> Vec<Head<'_>> {
    let mut found: Vec<(usize, Head)> = Vec::new();
    let mut is_code = false;
    for (line, text) in text.lines().enumerate().take(line) {
        if text.trim_start().starts_with("```") {
            is_code = !is_code;
        }
        let title = text.trim_start_matches('#');
        let level = text.len() - title.len();
        if is_code || !(1..=6).contains(&level) || !title.starts_with(' ') {
            continue;
        }
        found.retain(|(above, _)| *above < level);
        let text = title.trim();
        found.push((level, Head { line, text }));
    }
    found.into_iter().map(|(_, head)| head).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The heads around the line of `text` with `§`, which is not part of it.
    fn around(file: &str, text: &str) -> Vec<(usize, String)> {
        let line = text[..text.find('§').unwrap()].matches('\n').count();
        (heads(Path::new(file), &text.replace('§', ""), line).iter())
            .map(|head| (head.line, head.text.to_owned()))
            .collect()
    }

    fn texts(file: &str, text: &str) -> Vec<String> {
        (around(file, text).into_iter())
            .map(|(_, text)| text)
            .collect()
    }

    #[test]
    fn code_is_in_its_function_and_type() {
        let code = "\
impl<T> Shelf<T>
where
    T: Book,
{
    /// Finds one.
    pub(crate) fn find<N>(
        &self,
        name: N,
    ) -> Option<&T>
    where
        N: AsRef<str>,
    {
        // The first one:
        let found = |book: &T| {
            §book.name() == name
        };
        self.books.iter().find(found)
    }

    const NONE: usize = 0;
";
        assert_eq!(
            around("a.rs", code),
            [
                (0, "impl<T> Shelf<T>".to_owned()),
                (5, "pub(crate) fn find<N>".to_owned())
            ]
        );
        let code = code.replace('§', "");
        let after = code.replace("const", "§const");
        assert_eq!(texts("a.rs", &after), ["impl<T> Shelf<T>"]);
        let head = code.replace("pub(", "§pub(");
        assert_eq!(texts("a.rs", &head), ["impl<T> Shelf<T>"]);
        assert_eq!(texts("a.rs", "use a;\n§\nfn b() {\n}\n"), [""; 0]);
        assert_eq!(texts("a.rs", "fn a() {\n}\nuse b::{\n    §c,\n"), [""; 0]);
    }

    #[test]
    fn a_text_in_the_code_is_no_head() {
        let code = "\
mod tests {
    fn first() {
        call();
    }

    fn second() {
        let code = \"\\
fn inner(
    a: usize,
) {
    if a > 1 {
        one();
    }
}
two\";
        if code.is_empty() {
            §return;
        }
    }
}
";
        assert_eq!(texts("a.rs", code), ["mod tests", "fn second()"]);
        let text = code.replace('§', "").replace("two", "§two");
        assert_eq!(texts("a.rs", &text), ["mod tests", "fn second()"]);
    }

    #[test]
    fn data_and_documents_have_sections() {
        assert_eq!(
            texts(
                "a.toml",
                "[package]\nname = \"a\"\n\n[features]\nall = [\n    \"b\",\n    §\"c\",\n]\n"
            ),
            ["[features]", "all"]
        );
        assert_eq!(texts("a.toml", "[a]\nb = 1\n[c]\nd = 2\n§e = 3\n"), ["[c]"]);
        assert_eq!(
            texts("a.json", "{\n  \"a\": {\n    \"b\": {\n      §\"c\": 1\n"),
            ["\"a\"", "\"b\""]
        );
        assert_eq!(
            texts(
                "a.py",
                "class A:\n    def b(self,\n          c):\n        if type:\n            §d()\n"
            ),
            ["class A", "def b(self,"]
        );
        let document = "# One\n## Two\n### Three\n## Four\n```sh\n# no title\n```\n§text\n";
        assert_eq!(texts("a.md", document), ["One", "Four"]);
    }
}
