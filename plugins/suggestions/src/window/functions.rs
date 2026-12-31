//! The functions of a file, and which of them read differently than before.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
};

use ra_ap_syntax::{
    AstNode, Edition, NodeOrToken, SourceFile, SyntaxKind, SyntaxNode, SyntaxToken,
    ast::{self, HasName},
};

use crate::functions::{Key, each};

/// Macros for code that is still to be written.
const UNFINISHED: [&str; 2] = ["todo", "unimplemented"];

/// A function with a body. The functions inside of it are a part of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Function {
    pub(crate) key: Key,
    pub(crate) name: String,
    /// Its bytes with its attributes and its documentation.
    pub(crate) range: Range<usize>,
    /// The byte at which its name starts.
    pub(crate) start: usize,
    /// Of its code and its comments. The layout makes no difference.
    pub(crate) digest: u64,
    /// How many words its body has.
    pub(crate) size: usize,
    /// Whether it is or serves a test.
    pub(crate) is_test: bool,
    /// Whether it is no Rust yet, or says that something is still to be done.
    pub(crate) is_unfinished: bool,
}

impl Function {
    /// Whether the caret at the byte `offset` is in it.
    pub(crate) fn has(&self, offset: usize) -> bool {
        (self.range.start..=self.range.end).contains(&offset)
    }

    /// Where it is in another `text` of its file, if it reads the same there.
    pub(crate) fn find_in(&self, text: &str) -> Option<Self> {
        let is_it = |it: &Self| it.key == self.key && it.digest == self.digest;
        functions(text).0.into_iter().find(is_it)
    }
}

/// The functions in the file with this `text`, from the first to the last, and
/// whether all of it is Rust. If not, some can be missing.
pub(crate) fn functions(text: &str) -> (Vec<Function>, bool) {
    let parse = SourceFile::parse(text, Edition::CURRENT);
    let errors: Vec<Range<usize>> = (parse.errors().iter())
        .map(|error| error.range().start().into()..error.range().end().into())
        .collect();
    let mut functions = Vec::new();
    each(&parse.tree(), |function, key, is_test| {
        functions.extend(read(function, key, is_test, &errors));
    });
    (functions, errors.is_empty())
}

fn read(function: &ast::Fn, key: Key, is_test: bool, errors: &[Range<usize>]) -> Option<Function> {
    let body = function.body()?;
    let name = function.name()?;
    let start = name.syntax().text_range().start().into();
    let name = name.text().to_string();
    let range = function.syntax().text_range();
    let range: Range<usize> = range.start().into()..range.end().into();
    let is_unfinished = errors
        .iter()
        .any(|error| error.start <= range.end && range.start <= error.end)
        || body.syntax().descendants().any(|node| is_todo(&node));
    Some(Function {
        key,
        digest: digest(function.syntax()),
        size: (words(body.syntax()))
            .filter(|word| !word.kind().is_trivia())
            .count(),
        is_test,
        is_unfinished,
        name,
        range,
        start,
    })
}

fn is_todo(node: &SyntaxNode) -> bool {
    ast::MacroCall::cast(node.clone())
        .and_then(|call| call.path()?.segment()?.name_ref())
        .is_some_and(|name| UNFINISHED.contains(&name.text()))
}

/// The words, signs and comments in `node`.
fn words(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> {
    (node.descendants_with_tokens())
        .filter_map(NodeOrToken::into_token)
        .filter(|token| token.kind() != SyntaxKind::WHITESPACE)
}

/// A number for the code and the comments in `node`. A comma before a closing bracket belongs to
/// the layout.
fn digest(node: &SyntaxNode) -> u64 {
    let mut hasher = DefaultHasher::new();
    let mut has_comma = false;
    for word in words(node) {
        let word = word.text().trim();
        if std::mem::take(&mut has_comma) && !matches!(word, ")" | "]" | "}" | ">") {
            ",".hash(&mut hasher);
        }
        if word == "," {
            has_comma = true;
        } else {
            word.hash(&mut hasher);
        }
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn functions_are_told_apart_by_what_they_are_in() {
        let text = "\
/// Of the file.
fn new() { inner() }

mod a {
    impl Store for Memory { fn get(&self) { fn new() {} } }
    impl Memory { fn get(&self) {} fn get(&self) {} }
    #[cfg(test)]
    mod tests { fn helper() {} }
}
trait Store { fn get(&self); fn put(&self) {} }
#[tokio::test]
async fn works() {}
const C: u8 = { fn in_block() -> u8 { 1 } in_block() };
struct S;
";
        let (functions, is_rust) = functions(text);
        assert!(is_rust);
        let found: Vec<_> = (functions.iter())
            .map(|function| (&*function.key.0, function.key.1, function.is_test))
            .collect();
        assert_eq!(
            found,
            [
                ("new", 0, false),
                ("a::Store for Memory::get", 0, false),
                ("a:: for Memory::get", 0, false),
                ("a:: for Memory::get", 1, false),
                ("a::tests::helper", 0, true),
                ("Store::put", 0, false),
                ("works", 0, true),
                ("in_block", 0, false),
            ]
        );
        let first = &functions[0];
        assert_eq!(
            &text[first.range.clone()],
            "/// Of the file.\nfn new() { inner() }"
        );
        assert!(first.has(0) && first.has(first.range.end) && !first.has(first.range.end + 1));
        assert_eq!((&*first.name, first.size), ("new", 5));
        assert!(text[first.start..].starts_with("new() { inner"));
    }

    #[test]
    fn the_layout_makes_no_difference() {
        let digest = |text: &str| functions(text).0[0].digest;
        let code = "fn half(n: u32) -> u32 { call(n, 2) }";
        for same in [
            "fn half(n: u32) -> u32 {\n    call(n, 2)\n}",
            "fn half(\n    n: u32,\n) -> u32 {\n    call(\n        n,\n        2,\n    )\n}",
        ] {
            assert_eq!(digest(same), digest(code), "{same}");
        }
        for other in [
            "fn half(n: u32) -> u32 { call(n, 3) }",
            "fn half(n: u32) -> u32 { call(n 2) }",
            "/// Rounds down.\nfn half(n: u32) -> u32 { call(n, 2) }",
            "fn half(n: u32) -> u32 { /* Why. */ call(n, 2) }",
            "#[inline]\nfn half(n: u32) -> u32 { call(n, 2) }",
        ] {
            assert_ne!(digest(other), digest(code), "{other}");
        }
    }

    #[test]
    fn unfinished_functions_are_known() {
        for (text, is_unfinished) in [
            ("fn a() { todo!() }", true),
            ("fn a() { std::unimplemented!(\"later\") }", true),
            ("fn a() { let b = ; }", true),
            ("fn a() { b( }", true),
            ("fn a() { todo() }", false),
            ("fn a() {}\nfn b() { let c = ; }", false),
        ] {
            assert_eq!(functions(text).0[0].is_unfinished, is_unfinished, "{text}");
        }
        assert!(!functions("fn a() {} }").1);
    }
}
