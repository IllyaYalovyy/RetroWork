//! Goes from the code at the caret to its test, and back.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
};

use ra_ap_syntax::{
    AstNode, Edition, SourceFile, SyntaxKind, SyntaxNode, SyntaxToken,
    ast::{self, HasAttrs, HasModuleItem, HasName},
};
use retrowork_editor::MENU_GO;
use retrowork_host::files::Files;
use retrowork_language_server::COMMAND_DEFINITION;
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    DocumentId, MenuId, Shell, TextPoint, document_session::DocumentSession,
};
use retrowork_projects::{Location, ReadSource};
use serde_json::json;

use crate::modules::reader::{is_test_code, module_file, point};

const SWITCH: &str = "rust.switch-test-code";
const TITLE: &str = "Go to Test or Tested Code";

/// Where the caret was in both parts of a source when it left them.
#[derive(Default)]
struct Places {
    code: Option<TextPoint>,
    /// Its line counts from the start of the tests, which move with the code
    /// above them.
    tests: Option<TextPoint>,
}

pub(super) fn contribute(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let command = CommandId::literal(SWITCH);
    let places = RefCell::default();
    cx.register_command(
        CommandDefinition::new(command.clone(), TITLE, move |cx| {
            switch(&mut places.borrow_mut(), cx).map_err(CommandError::failed)
        })
        .available_when(|shell, _, _| source(shell).map(drop)),
    )?;
    let menu = MenuId::literal(MENU_GO);
    cx.menu_item(menu, "test", TITLE, command.clone(), None, 210)?;
    cx.key_binding("ctrl-shift-t", command, None)
}

fn source(shell: &Shell) -> Result<(DocumentId, PathBuf, DocumentSession), String> {
    (shell.active_document())
        .and_then(|document| {
            let file = document.backing_file()?;
            let session = document.provider.analysis_session()?;
            let is_rust = file.extension().is_some_and(|extension| extension == "rs");
            is_rust.then(|| (document.id, file.to_owned(), session))
        })
        .ok_or_else(|| "open a saved Rust source file".into())
}

fn switch(
    places: &mut HashMap<DocumentId, Places>,
    cx: &mut CommandContext<'_>,
) -> Result<(), String> {
    let (document, file, session) = source(cx.shell)?;
    places.retain(|id, _| cx.shell.document(*id).is_some());
    let places = places.entry(document).or_default();

    let text = session.text().to_string();
    let caret = session.cursor();
    let offset = (session.selection()).map_or_else(|| offset(&text, caret), |range| range.end);
    let parts = Parts::of(&text);
    if let Some(tests) = parts.tests_around(offset) {
        let start = point(&text, tests.start).line;
        places.tests = Some(TextPoint::new(caret.line - start + 1, caret.column));
        let code = (places.code).or_else(|| Some(point(&text, parts.tested_at(offset)?)));
        let code = code.unwrap_or(TextPoint::new(1, 1));
        retrowork_editor::open_source(cx.shell, &file, code);
        return Ok(());
    }

    let tests = (parts.tests.first()).ok_or("this file has no module with #[cfg(test)]")?;
    places.code = Some(caret);
    if tests.item_list().is_none() {
        // They have a file of their own, which the language server finds.
        let name = tests.name().map_or(0, |name| start(name.syntax()));
        let name = json!(point(&text, name));
        (cx.shell).run_command(CommandId::literal(COMMAND_DEFINITION), Some(name));
        return Ok(());
    }
    let first_line = point(&text, start(tests.syntax())).line;
    let left = (places.tests).map(|left| TextPoint::new(first_line + left.line - 1, left.column));
    let name = parts.name_at(offset);
    let about = |test: &ast::Fn| name.as_ref().is_some_and(|name| mentions(test, name));
    let still_there = left.filter(|left| {
        let test = parts.function_at(self::offset(&text, *left));
        name.is_none() || test.is_some_and(|test| about(&test))
    });
    let test = || {
        let test = parts.test_functions().find(about)?;
        Some(point(&text, start(test.name()?.syntax())))
    };
    let target = still_there
        .or_else(test)
        .or(left)
        .unwrap_or(TextPoint::new(first_line, 1));
    retrowork_editor::open_source(cx.shell, &file, target);
    Ok(())
}

/// A source and its modules that only tests use.
struct Parts {
    source: SourceFile,
    tests: Vec<ast::Module>,
}

impl Parts {
    fn of(text: &str) -> Self {
        let source = SourceFile::parse(text, Edition::CURRENT).tree();
        let tests = (source.items())
            .filter_map(|item| match item {
                ast::Item::Module(module) => Some(module),
                _ => None,
            })
            .filter(is_test_code)
            .collect();
        Self { source, tests }
    }

    fn tests_around(&self, offset: usize) -> Option<Range<usize>> {
        (self.tests.iter())
            .map(|module| module.syntax().text_range().into())
            .find(|range: &Range<usize>| range.contains(&offset))
    }

    fn token_at(&self, offset: usize) -> Option<SyntaxToken> {
        let offset = u32::try_from(offset).ok()?.into();
        (self.source.syntax().token_at_offset(offset)).right_biased()
    }

    /// The name of the innermost function, type or other item at `offset`.
    fn name_at(&self, offset: usize) -> Option<String> {
        (self.token_at(offset)?.parent_ancestors())
            .find_map(|node| item_name(&node))
            .map(|name| name.text().to_string())
    }

    /// The outermost function at `offset`.
    fn function_at(&self, offset: usize) -> Option<ast::Fn> {
        (self.token_at(offset)?.parent_ancestors())
            .filter_map(ast::Fn::cast)
            .last()
    }

    fn test_functions(&self) -> impl Iterator<Item = ast::Fn> {
        (self.tests.iter())
            .flat_map(|module| module.syntax().descendants())
            .filter_map(ast::Fn::cast)
            .filter(is_test)
    }

    /// Where the first item of the code is declared that the test at `offset`
    /// mentions.
    fn tested_at(&self, offset: usize) -> Option<usize> {
        let mentioned: HashSet<_> = names_in(&self.function_at(offset)?).collect();
        (self.source.syntax().descendants())
            .filter_map(|node| item_name(&node))
            .filter(|name| mentioned.contains(name.text()))
            .map(|name| start(name.syntax()))
            .find(|place| self.tests_around(*place).is_none())
    }
}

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

/// The name of `node` if it is a function, a type or another item. A module is
/// not one of them.
fn item_name(node: &SyntaxNode) -> Option<ast::Name> {
    let named = ast::Item::can_cast(node.kind()) && node.kind() != SyntaxKind::MODULE;
    named.then(|| node.children().find_map(ast::Name::cast))?
}

fn names_in(function: &ast::Fn) -> impl Iterator<Item = String> {
    (function.syntax().descendants_with_tokens())
        .filter_map(|element| element.into_token())
        .filter(|token| token.kind() == SyntaxKind::IDENT)
        .map(|token| token.text().to_owned())
}

fn mentions(test: &ast::Fn, name: &str) -> bool {
    names_in(test).any(|found| found == name)
}

fn start(node: &SyntaxNode) -> usize {
    node.text_range().start().into()
}

/// The byte offset of `point`, or of the end of its line if that is shorter.
fn offset(text: &str, point: TextPoint) -> usize {
    let mut lines = text.split_inclusive('\n');
    let before: usize = lines.by_ref().take(point.line - 1).map(str::len).sum();
    let line = lines
        .next()
        .unwrap_or_default()
        .trim_end_matches(['\r', '\n']);
    let column = line.char_indices().nth(point.column - 1);
    before + column.map_or(line.len(), |(column, _)| column)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    const TEXT: &str = "\
fn area(side: u32) -> u32 { side * side }
struct Shape;
impl Shape { fn grow(&self) { let _ = area(2); } }
#[cfg(test)]
mod tests {
    use super::*;
    fn helper() { area(1); }
    #[test]
    fn a_shape_grows() { Shape.grow(); }
    #[tokio::test]
    async fn squares() { assert_eq!(area(2), 4); }
}
";

    fn at(text: &str) -> usize {
        TEXT.find(text).unwrap()
    }

    #[test]
    fn a_test_is_found_by_what_it_mentions() {
        let parts = Parts::of(TEXT);
        let test_of = |place: &str| {
            let name = parts.name_at(at(place))?;
            let test = parts.test_functions().find(|test| mentions(test, &name))?;
            Some(test.name()?.text().to_string())
        };
        assert_eq!(test_of("side * side").as_deref(), Some("squares"));
        assert_eq!(test_of("let _").as_deref(), Some("a_shape_grows"));
        assert_eq!(test_of("Shape;").as_deref(), Some("a_shape_grows"));
        assert_eq!(parts.tested_at(at("assert_eq!")), Some(at("area(side")));
        assert_eq!(parts.tested_at(at("Shape.grow")), Some(at("Shape;")));
        assert!(parts.tests_around(at("helper")).is_some());
        assert!(parts.tests_around(at("let _")).is_none());
    }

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

    #[test]
    fn an_offset_stays_in_its_line() {
        let text = "ab\r\nüx\n";
        for (line, column, expected) in [(1, 2, 1), (1, 9, 2), (2, 2, 6), (2, 9, 7), (9, 1, 8)] {
            assert_eq!(offset(text, TextPoint::new(line, column)), expected);
        }
    }
}
