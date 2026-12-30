//! The functions of a file.

use std::collections::HashMap;

use ra_ap_syntax::{
    AstNode, SourceFile, SyntaxKind, SyntaxNode, WalkEvent,
    ast::{self, HasName},
};
use retrowork_rust::{is_test, is_test_code};

/// Tells a function from the others in its file: what it is in, its name, and
/// how many with the same names are above it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Key(pub(crate) String, pub(crate) usize);

/// Calls `visit` with each function in `tree` that has a name, from the first to
/// the last, and with whether it is or serves a test. Those inside of others are
/// left out.
pub(crate) fn each(tree: &SourceFile, mut visit: impl FnMut(&ast::Fn, Key, bool)) {
    let mut same: HashMap<String, usize> = HashMap::new();
    // What is around the node, with whether it is only for tests.
    let mut around: Vec<(String, bool)> = Vec::new();
    let mut nodes = tree.syntax().preorder();
    while let Some(event) = nodes.next() {
        match event {
            WalkEvent::Enter(node) => {
                if let Some(function) = ast::Fn::cast(node.clone()) {
                    nodes.skip_subtree();
                    let Some(name) = function.name() else {
                        continue;
                    };
                    let names = around.iter().map(|(name, _)| format!("{name}::"));
                    let path = names.collect::<String>() + name.text();
                    let count = same.entry(path.clone()).or_default();
                    let key = Key(path, *count);
                    *count += 1;
                    let in_tests = around.iter().any(|(_, is_test)| *is_test);
                    visit(&function, key, in_tests || is_test(&function));
                } else if let Some(name) = container(&node) {
                    around.push(name);
                } else if ast::Item::can_cast(node.kind()) && !is_block(&node) {
                    nodes.skip_subtree();
                }
            }
            WalkEvent::Leave(node) => {
                if container(&node).is_some() {
                    around.pop();
                }
            }
        }
    }
}

/// The name of an item that has functions, and whether it is only for tests.
fn container(node: &SyntaxNode) -> Option<(String, bool)> {
    let text = |node: &SyntaxNode| node.text().to_string();
    if let Some(module) = ast::Module::cast(node.clone()) {
        Some((module.name()?.text().to_string(), is_test_code(&module)))
    } else if let Some(item) = ast::Trait::cast(node.clone()) {
        Some((item.name()?.text().to_string(), false))
    } else {
        let item = ast::Impl::cast(node.clone())?;
        let of = item.trait_().map(|of| text(of.syntax()));
        let ty = item.self_ty().map(|ty| text(ty.syntax()));
        let name = format!("{} for {}", of.unwrap_or_default(), ty.unwrap_or_default());
        Some((name, false))
    }
}

/// Whether functions can be deeper in this item, such as in a constant.
fn is_block(node: &SyntaxNode) -> bool {
    matches!(node.kind(), SyntaxKind::CONST | SyntaxKind::STATIC)
}
