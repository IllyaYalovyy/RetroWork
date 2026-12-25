//! Tells code from its tests.

use ra_ap_syntax::{
    AstNode, Edition, NodeOrToken, SourceFile, SyntaxKind, SyntaxNode, WalkEvent, ast,
};

use crate::{modules::reader::is_test_code, test_code::is_test};

/// The code in `text` that its tests can check, word by word. Comments, imports,
/// visibility and the tests are left out, and the layout makes no difference.
pub(crate) fn tested_code(text: &str) -> String {
    let source = SourceFile::parse(text, Edition::CURRENT).tree();
    let mut code = String::with_capacity(text.len());
    let mut events = source.syntax().preorder_with_tokens();
    while let Some(event) = events.next() {
        match event {
            WalkEvent::Enter(NodeOrToken::Node(node)) if !is_tested(&node) => {
                events.skip_subtree();
            }
            WalkEvent::Enter(NodeOrToken::Token(token)) if !token.kind().is_trivia() => {
                code.push_str(token.text());
                code.push(' ');
            }
            _ => {}
        }
    }
    code
}

/// Whether a test could notice what is in `node`.
fn is_tested(node: &SyntaxNode) -> bool {
    match node.kind() {
        SyntaxKind::DOC_COMMENT | SyntaxKind::USE | SyntaxKind::VISIBILITY => false,
        SyntaxKind::MODULE => {
            ast::Module::cast(node.clone()).is_some_and(|module| !is_test_code(&module))
        }
        SyntaxKind::FN => ast::Fn::cast(node.clone()).is_some_and(|function| !is_test(&function)),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_code_that_a_test_can_check_makes_a_difference() {
        let code = "fn half(n: u32) -> u32 {\n    n / 2\n}\n";
        let same = [
            "/// Rounds down.\nfn half(n: u32) -> u32 { n / 2 }\n",
            "fn half(n: u32) -> u32 {\n    // Rounds down.\n    n / 2\n}\n\n\
             #[cfg(test)]\nmod tests {\n    fn two() -> u32 {\n        2\n    }\n}\n",
            "fn half(n: u32) -> u32 {\n    n / 2\n}\n#[test]\nfn four() {\n    half(4);\n}\n",
            "use std::fmt;\n\npub(crate) fn half(n: u32) -> u32 {\n    n / 2\n}\n",
        ];
        for text in same {
            assert_eq!(tested_code(text), tested_code(code), "{text}");
        }
        for text in [
            "fn half(n: u32) -> u32 {\n    n / 3\n}\n",
            "fn half(n: u32) -> u32 {\n    n / 2\n}\nmod tests {\n    fn two() {}\n}\n",
        ] {
            assert_ne!(tested_code(text), tested_code(code), "{text}");
        }
    }
}
