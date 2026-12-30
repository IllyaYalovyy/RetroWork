//! Finds tests in the code.

use std::path::Path;

use ra_ap_syntax::{
    AstNode, Edition, SourceFile, SyntaxNode, SyntaxToken,
    ast::{self, HasAttrs, HasName},
};
use retrowork_host::files::Files;
use retrowork_projects::{Location, ReadSource};

use crate::reader::{module_file, point};

/// Whether `function` is a test by its attributes. That of another crate counts,
/// too, such as `#[tokio::test]`.
pub fn is_test(function: &ast::Fn) -> bool {
    (function.attrs())
        .filter_map(|attribute| attribute.path())
        .any(|path| path.syntax().text().to_string().ends_with("test"))
}

/// Where the crate with the root `main` declares the test `name`, such as
/// `shapes::tests::area`. A macro can make several tests of one function, which
/// have its name before their own.
pub(crate) fn test_place(
    files: &Files,
    main: &Path,
    name: &str,
    read: ReadSource<'_>,
) -> Option<Location> {
    let parse = |text: &str| SourceFile::parse(text, Edition::CURRENT).tree();
    let mut file = main.to_owned();
    let mut text = read(&file)?;
    let mut items = parse(&text).syntax().clone();
    let mut names = name.split("::").peekable();
    while let Some(name) = names.next() {
        let module = (items.children().filter_map(ast::Module::cast))
            .filter(|_| names.peek().is_some())
            .find(|module| module.name().is_some_and(|found| found.text() == name));
        let Some(module) = module else {
            let place = point(&text, function_named(name, &items)?);
            return Some(Location {
                file,
                line: place.line,
                column: place.column,
            });
        };
        if let Some(inside) = module.item_list() {
            items = inside.syntax().clone();
        } else {
            file = module_file(files, &file, &text, &module)?;
            text = read(&file)?;
            items = parse(&text).syntax().clone();
        }
    }
    None
}

/// The place of the name of a function among `items`, also of one that is written
/// inside a macro, but not of one in another module. One that is an item itself
/// comes before one inside others.
fn function_named(name: &str, items: &SyntaxNode) -> Option<usize> {
    let before = |token: &SyntaxToken| {
        std::iter::successors(token.prev_token(), SyntaxToken::prev_token)
            .find(|token| !token.kind().is_trivia())
    };
    let is_in_module = |token: &SyntaxToken| {
        (token.parent_ancestors().take_while(|node| node != items))
            .any(|node| ast::Module::can_cast(node.kind()))
    };
    (items.descendants_with_tokens())
        .filter_map(|element| element.into_token())
        .filter(|token| token.text() == name)
        .filter(|token| before(token).is_some_and(|before| before.text() == "fn"))
        .filter(|token| !is_in_module(token))
        .min_by_key(|token| token.parent_ancestors().count())
        .map(|token| token.text_range().start().into())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn a_test_is_found_by_its_full_name() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        fs::create_dir(root.join("shapes")).unwrap();
        for (name, text) in [
            ("lib.rs", "mod shapes;\n#[test]\nfn top() {}\n"),
            (
                "shapes.rs",
                "mod tests {\nmod inner { fn area() {} }\nfn area() {}\nmade! { fn by_macro() {} }\n}\nmod round;\n",
            ),
            ("shapes/round.rs", "fn area() {}\n"),
        ] {
            fs::write(root.join(name), text).unwrap();
        }
        let find = |name: &str| {
            let read = |file: &Path| fs::read_to_string(file).ok();
            let files = retrowork_platform::here().files().clone();
            let place = test_place(&files, &root.join("lib.rs"), name, &read)?;
            let file = place.file.strip_prefix(&root).unwrap().to_str()?.to_owned();
            Some((file, place.line, place.column))
        };
        for (name, file, line, column) in [
            ("top", "lib.rs", 3, 4),
            ("shapes::tests::inner::area", "shapes.rs", 2, 16),
            ("shapes::tests::area", "shapes.rs", 3, 4),
            ("shapes::tests::area::case_1", "shapes.rs", 3, 4),
            ("shapes::tests::by_macro", "shapes.rs", 4, 12),
            ("shapes::round::area", "shapes/round.rs", 1, 4),
        ] {
            assert_eq!(find(name), Some((file.into(), line, column)), "{name}");
        }
        for name in ["area", "shapes::area::gone", "gone::area", ""] {
            assert_eq!(find(name), None, "{name}");
        }
    }
}
