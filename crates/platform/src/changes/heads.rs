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

/// The words that can stand before those, apart from `pub` and `const`.
const QUALIFIERS: [&str; 5] = ["async", "default", "extern", "safe", "unsafe"];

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

/// The words that start a line which is no declaration in those languages, even if
/// one of the words above follows.
const STATEMENTS: [&str; 10] = [
    "case", "elif", "else", "for", "if", "let", "match", "return", "switch", "while",
];

/// What a line ends with that opens a block.
const OPENERS: [char; 4] = ['{', '(', '[', ':'];

/// A line that starts the part of a file that some code is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Head<'a> {
    /// The zero-based line.
    pub line: usize,
    /// What it says, without the bracket at its end.
    pub text: &'a str,
}

impl<'a> Head<'a> {
    /// The head that the zero-based `line` of `file` is, which says `code`.
    fn of(file: &Path, line: usize, code: &'a str) -> Option<Self> {
        if has_extension(file, "md") {
            return title(code).map(|(_, text)| Self { line, text });
        }
        let is_rust = has_extension(file, "rs");
        let content = code.trim();
        if has_extension(file, "toml") && code.starts_with('[') {
            return Some(Self {
                line,
                text: content,
            });
        }
        if is_comment(content) || content.starts_with(['}', ')', ']']) {
            return None;
        }
        let head = Self {
            line,
            text: said(content),
        };
        let is_head = head.is_declaration(is_rust)
            || !is_rust && content.ends_with(OPENERS) && !head.text.is_empty();
        is_head.then_some(head)
    }

    /// What it declares in Rust, without who can see it, what it takes and what it
    /// gives: `fn find` for `pub(crate) fn find<N>(&self, name: N) -> Option<&T>`. For
    /// an implementation also its types, and in other languages all of it.
    pub fn name(&self, file: &Path) -> &'a str {
        let declared = (self.declared()).filter(|_| has_extension(file, "rs"));
        let Some(declared) = declared else {
            return self.text;
        };
        if declared.starts_with("impl") {
            return declared.split(" where").next().unwrap_or(declared);
        }
        let mut rest = declared.split_once(' ').map_or("", |(_, rest)| rest);
        for word in ["mut ", "ref "] {
            rest = rest.strip_prefix(word).unwrap_or(rest);
        }
        let after = rest.trim_start_matches(|letter| is_name_letter(letter) || letter == '#');
        &declared[..declared.len() - after.len()]
    }

    /// Whether it starts a declaration.
    fn is_declaration(&self, is_rust: bool) -> bool {
        if is_rust {
            return self.declared().is_some();
        }
        let start = self.text.split('=').next().unwrap_or_default();
        let mut words = (start.split(|letter| !is_name_letter(letter)))
            .filter(|word| !word.is_empty())
            .take(6)
            .peekable();
        !(words.peek()).is_some_and(|word| STATEMENTS.contains(word))
            && words.any(|word| RUST.contains(&word) || OTHERS.contains(&word))
    }

    /// The declaration in Rust that it starts, from the word on that says what it is,
    /// such as the `fn` of `pub const unsafe fn`.
    fn declared(&self) -> Option<&'a str> {
        let mut rest = self.text;
        let attribute = rest.strip_prefix("#[");
        if let Some((_, item)) = attribute.and_then(|attribute| attribute.split_once("] ")) {
            rest = item;
        }
        if let Some(seen) = rest.strip_prefix("pub") {
            let limited = seen.strip_prefix('(').and_then(|by| by.split_once(')'));
            rest = limited.map_or(seen, |(_, item)| item).trim_start();
        }
        let mut constant = None;
        loop {
            let word = rest.split([' ', '<']).next()?;
            if word == "const" {
                constant = Some(rest);
            } else if !QUALIFIERS.contains(&word) && !word.starts_with('"') {
                return if RUST.contains(&word) {
                    Some(rest)
                } else {
                    constant
                };
            }
            rest = rest[word.len()..].trim_start();
        }
    }
}

fn has_extension(file: &Path, extension: &str) -> bool {
    file.extension().is_some_and(|it| it == extension)
}

/// Whether `letter` can be in a name, or in the word that declares a macro.
fn is_name_letter(letter: char) -> bool {
    letter.is_alphanumeric() || letter == '_' || letter == '!'
}

/// Whether a line that says `content` is a comment, or what stands before a declaration.
fn is_comment(content: &str) -> bool {
    let declares = content.starts_with("#[") && content.contains("] ");
    content.starts_with(['/', '#']) && !declares
}

/// What a line says without the bracket at its end.
fn said(line: &str) -> &str {
    line.trim_end_matches(['{', '(', '[', ':', '=', ' '])
}

/// Like [`heads`], with the head that `line` is itself.
pub fn heads_at<'a>(file: &Path, text: &'a str, line: usize) -> Vec<Head<'a>> {
    if has_extension(file, "md") {
        return titles(text, line + 1);
    }
    let own = (text.split('\n').nth(line)).and_then(|code| Head::of(file, line, code));
    let is_table = has_extension(file, "toml") && own.is_some_and(|own| own.text.starts_with('['));
    if is_table {
        return own.into_iter().collect();
    }
    let mut found = heads(file, text, line);
    // A block in a function is no part of the file of its own.
    let is_rust = has_extension(file, "rs");
    let in_declaration = found.iter().any(|head| head.is_declaration(is_rust));
    found.extend(own.filter(|own| !in_declaration || own.is_declaration(is_rust)));
    found
}

/// The heads that stand beside the one at the zero-based `line`, with itself: those as
/// deep as it is that nothing less deep separates from it. `goes_on` tells whether a
/// line is in the middle of a text or a comment.
pub fn beside<'a>(
    file: &Path,
    text: &'a str,
    line: usize,
    goes_on: impl Fn(usize) -> bool,
) -> Vec<Head<'a>> {
    let is_document = has_extension(file, "md");
    let has_tables = has_extension(file, "toml");
    let depth = |code: &str| {
        if is_document {
            return title(code).map(|(level, _)| level);
        }
        let content = code.trim();
        let is_in_table = has_tables && !code.starts_with('[');
        let is_code = !content.is_empty() && !is_comment(content);
        is_code.then(|| indentation(code) + usize::from(is_in_table))
    };
    let Some(own) = text.split('\n').nth(line).and_then(depth) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut is_example = false;
    for (at, code) in text.split('\n').enumerate() {
        is_example ^= is_document && code.trim_start().starts_with("```");
        let Some(depth) = depth(code).filter(|depth| *depth <= own && !is_example) else {
            continue;
        };
        if goes_on(at) {
            continue;
        }
        if depth == own {
            found.extend(Head::of(file, at, code));
        } else if at > line {
            break;
        } else {
            found.clear();
        }
    }
    found
}

/// The heads of what is around the zero-based `line` of the `text` of `file`, the
/// outermost first. In code these are the declarations, in a file without any all
/// blocks. A blank line counts as the next one with text.
pub fn heads<'a>(file: &Path, text: &'a str, line: usize) -> Vec<Head<'a>> {
    if has_extension(file, "md") {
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
    let is_rust = has_extension(file, "rs");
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
            text: said(content),
        };
        let closes = content.starts_with(['}', ')', ']']);
        let opens = content.ends_with(OPENERS)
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
    } else if has_extension(file, "toml") {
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
        let Some((level, text)) = title(text).filter(|_| !is_code) else {
            continue;
        };
        found.retain(|(above, _)| *above < level);
        found.push((level, Head { line, text }));
    }
    found.into_iter().map(|(_, head)| head).collect()
}

/// The level and the text of the title that a line of a Markdown document is.
fn title(line: &str) -> Option<(usize, &str)> {
    let title = line.trim_start_matches('#');
    let level = line.len() - title.len();
    ((1..=6).contains(&level) && title.starts_with(' ')).then(|| (level, title.trim()))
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

    /// The names around the line of `text` with `§` and in it.
    fn place(file: &str, text: &str) -> Vec<String> {
        let line = text[..text.find('§').unwrap()].matches('\n').count();
        let (file, text) = (Path::new(file), text.replace('§', ""));
        (heads_at(file, &text, line).iter())
            .map(|head| head.name(file).to_owned())
            .collect()
    }

    #[test]
    fn a_line_that_starts_something_is_a_part_of_its_place() {
        let code = "\
mod tests {
    impl<T: Clone> Read for Shelf<T> where T: Book {
        §pub(crate) async fn read<N>(&self, name: N) -> Option<&T> {
";
        assert_eq!(
            place("a.rs", code),
            ["mod tests", "impl<T: Clone> Read for Shelf<T>", "fn read"]
        );
        for (code, name) in [
            ("pub const unsafe fn new() -> Self {", "fn new"),
            ("pub(in crate::shelf) extern \"C\" fn r#type(", "fn r#type"),
            ("const NAMES: [&str; 2] = [", "const NAMES"),
            ("static mut COUNT: u8 = 0;", "static mut COUNT"),
            ("macro_rules! row {", "macro_rules! row"),
            ("#[test] fn a() {}", "fn a"),
        ] {
            assert_eq!(place("a.rs", &format!("§{code}\n")), [name]);
        }
        for code in [
            "/// The fn of a type",
            "#[derive(Clone)]",
            "if type_of(fn_name) {",
            "text: impl Into<String>,",
            "text as *const u8,",
            "union.insert(text);",
            "unsafe { read(text as *const u8) }",
        ] {
            assert_eq!(
                place("a.rs", &format!("fn a() {{\n    §{code}\n")),
                ["fn a"]
            );
        }
        assert_eq!(place("a.toml", "[a]\nb = 1\n§[c]\n"), ["[c]"]);
        assert_eq!(place("a.toml", "[a]\n§b = [\n"), ["[a]", "b"]);
        assert_eq!(place("a.json", "§{\n"), [""; 0]);
        assert_eq!(
            place("a.md", "# One\n## Two\n§## A type\n"),
            ["One", "A type"]
        );
        assert_eq!(
            place("a.py", "class A(B):\n    §def b(self):\n"),
            ["class A(B)", "def b(self)"]
        );
    }

    #[test]
    fn a_head_stands_beside_those_of_the_same_block() {
        /// The names beside the line with `§`. A line with `|` goes on with a text.
        fn beside(file: &str, text: &str) -> Vec<String> {
            let lines: Vec<_> = text.split('\n').collect();
            let line = lines.iter().position(|line| line.contains('§')).unwrap();
            let goes_on = |line: usize| lines[line].contains('|');
            let (file, text) = (Path::new(file), text.replace('§', ""));
            (super::beside(file, &text, line, goes_on).iter())
                .map(|head| head.name(file).to_owned())
                .collect()
        }
        let code = "\
impl Shelf {
    fn other() {}
}

impl Read for Shelf {
    const SIZE: usize = 2;

    #[inline]
    §fn read(
        &self,
    ) -> Self {
        fn inner() {}
        let text = \"
fn text() { |
    fn text() { |
\"; // |
    }

    // fn old() {}
//  fn old() {}
    pub fn close() {}
}

fn last() {}
";
        let methods = ["const SIZE", "fn read", "fn close"];
        assert_eq!(beside("a.rs", code), methods);
        let code = code.replace('§', "").replace("fn last", "§fn last");
        let items = ["impl Shelf", "impl Read for Shelf", "fn last"];
        assert_eq!(beside("a.rs", &code), items);

        let document = "# A\n## B\n### C\n§## D\n```\n## E\n```\n## F\n# G\n## H\n";
        assert_eq!(beside("a.md", document), ["B", "D", "F"]);
        let tables = "[a]\nb = [\n]\n# c\n§[[d]]\ne = [\n]\n";
        assert_eq!(beside("a.toml", tables), ["[a]", "[[d]]"]);
        let table = "[a]\nb = [\n]\nc = 1\n§d = [\n]\n[e]\nf = [\n";
        assert_eq!(beside("a.toml", table), ["b", "d"]);
        let map = "a:\n  §b:\n    c:\n  d:\ne:\n  f:\n";
        assert_eq!(beside("a.yaml", map), ["b", "d"]);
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
