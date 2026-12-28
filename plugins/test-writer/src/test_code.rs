//! Finds the function that needs tests, and puts new tests into its file.

use std::{
    collections::HashSet,
    ops::Range,
    path::{Path, PathBuf},
};

use ra_ap_syntax::{
    AstNode, Edition, NodeOrToken, SourceFile, SyntaxKind, SyntaxNode, TextSize,
    ast::{self, HasModuleItem, HasName},
};
use retrowork_host::files::Files;
use retrowork_rust::{is_test, is_test_code, module_file};
use serde::{Deserialize, Serialize};

const MARGIN: &str = "    ";

/// A function in a file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Function {
    pub(crate) name: String,
    /// Its bytes with its attributes and its documentation.
    pub(crate) range: Range<usize>,
}

/// Where the tests are in their file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Section {
    /// In a module between braces, which is made if there is none.
    Braces,
    /// All of the file is their module.
    File,
}

/// A file with new tests in it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Added {
    pub(crate) text: String,
    /// The bytes of each new test.
    pub(crate) ranges: Vec<Range<usize>>,
}

impl Added {
    /// The new test that is on `line` of the text, counted from one.
    pub(crate) fn test_on(&self, line: usize) -> Option<usize> {
        let before = self.text.split_inclusive('\n').take(line.saturating_sub(1));
        let start = before.map(str::len).sum();
        self.ranges.iter().position(|range| range.contains(&start))
    }
}

/// The outermost function around the byte `offset` of `file`, unless it is a
/// test.
pub(crate) fn function_at(file: &str, offset: usize) -> Option<Function> {
    let tree = SourceFile::parse(file, Edition::CURRENT).tree();
    let offset = TextSize::try_from(offset.min(file.len())).ok()?;
    let function = (tree.syntax().token_at_offset(offset))
        .flat_map(|token| token.parent_ancestors())
        .filter_map(ast::Fn::cast)
        .last()?;
    let is_for_tests =
        |node: SyntaxNode| ast::Module::cast(node).is_some_and(|module| is_test_code(&module));
    if is_test(&function) || function.syntax().ancestors().any(is_for_tests) {
        return None;
    }
    let range = function.syntax().text_range();
    Some(Function {
        name: function.name()?.text().to_string(),
        range: range.start().into()..range.end().into(),
    })
}

/// The file with the tests of `file`, which has this `text`, if they are in a
/// file of their own. Other modules that only tests use, such as `test_util`,
/// are known by their names.
pub(crate) fn tests_file(files: &Files, file: &Path, text: &str) -> Option<PathBuf> {
    let tree = SourceFile::parse(text, Edition::CURRENT).tree();
    let module = test_modules(&tree).last()?;
    let name = module.name()?.text().to_string();
    let name = name.trim_end_matches('s');
    let has_tests = name == "test" || name.ends_with("_test");
    has_tests.then(|| module_file(files, file, text, &module))?
}

/// The imports of the module that new tests go into.
pub(crate) fn imports(file: &str, section: Section) -> Vec<String> {
    let tree = SourceFile::parse(file, Edition::CURRENT).tree();
    match module(&tree, section) {
        Ok(Some(module)) => (module.items.iter())
            .filter(|item| is_import(item))
            .map(|item| item.syntax().text().to_string())
            .collect(),
        _ => vec![WITH_THE_REST.into()],
    }
}

/// Lets tests use all that is in the module around theirs.
const WITH_THE_REST: &str = "use super::*;";

/// Adds `tests` to a file, each of which is a whole function or several. They
/// go to the end of its last test module, or into a new one at the end of the
/// file. Those of `imports` that the module lacks go to its other ones. The
/// error says what does not fit.
pub(crate) fn add(
    file: &str,
    section: Section,
    imports: &[String],
    tests: &[&str],
) -> Result<Added, String> {
    let margin = match section {
        Section::Braces => MARGIN,
        Section::File => "",
    };
    let new = (tests.iter())
        .map(|test| functions(test))
        .collect::<Result<Vec<_>, _>>()?;
    let imports = (imports.iter())
        .map(|import| only_import(import))
        .collect::<Result<Vec<_>, _>>()?;
    let tree = SourceFile::parse(file, Edition::CURRENT).tree();
    let mut text;
    let rest;
    if let Some(Module { items: had, inside }) = module(&tree, section)? {
        let mut names: HashSet<_> = had.iter().filter_map(name).collect();
        let mut added = new.iter().flat_map(|new| new.items().collect::<Vec<_>>());
        if let Some(taken) =
            added.find_map(|item| name(&item).filter(|name| !names.insert(name.clone())))
        {
            return Err(format!("There is a `{taken}` already"));
        }
        let used: HashSet<_> = (had.iter().filter(|item| is_import(item)))
            .map(|item| code(item.syntax()))
            .collect();
        let imports: Vec<_> = (imports.iter())
            .filter(|import| !used.contains(&code(import.syntax())))
            .map(|import| import.syntax().text().to_string())
            .collect();
        let end = file[..inside.end].trim_end().len();
        let lines = imports.join(&format!("\n{margin}"));
        let (at, lines) = if imports.is_empty() {
            (end, lines)
        } else if let Some(last) = had.iter().rfind(|item| is_import(item)) {
            let at = last.syntax().text_range().end().into();
            (at, format!("\n{margin}{lines}"))
        } else if let Some(first) = had.first() {
            let at = first.syntax().text_range().start().into();
            (at, format!("{lines}\n\n{margin}"))
        } else {
            (end, format!("\n{margin}{lines}"))
        };
        text = [&file[..at], &lines, &file[at..end]].concat();
        if !text.is_empty() {
            text.push('\n');
        }
        if !(had.is_empty() && imports.is_empty()) {
            text.push('\n');
        }
        rest = &file[inside.end..];
    } else {
        text = file.trim_end().to_owned();
        text.push_str("\n\n#[cfg(test)]\nmod tests {\n");
        text.push_str(&format!("{MARGIN}{WITH_THE_REST}\n"));
        for import in imports
            .iter()
            .filter(|import| import.syntax().text() != WITH_THE_REST)
        {
            text.push_str(&format!("{MARGIN}{}\n", import.syntax().text()));
        }
        text.push('\n');
        rest = "}\n";
    }
    let mut ranges = Vec::new();
    for new in &new {
        if !ranges.is_empty() {
            text.push('\n');
        }
        let start = text.len();
        text.push_str(&indented(new.syntax(), margin));
        ranges.push(start..text.len());
        text.push('\n');
    }
    text.push_str(rest);
    Ok(Added { text, ranges })
}

fn test_modules(tree: &SourceFile) -> impl Iterator<Item = ast::Module> {
    tree.items().filter_map(|item| match item {
        ast::Item::Module(module) if is_test_code(&module) => Some(module),
        _ => None,
    })
}

/// The module that tests go into, and the bytes of the file that it has for
/// its items.
struct Module {
    items: Vec<ast::Item>,
    inside: Range<usize>,
}

/// The module that tests go into, if there is one yet.
fn module(tree: &SourceFile, section: Section) -> Result<Option<Module>, String> {
    if section == Section::File {
        return Ok(Some(Module {
            items: tree.items().collect(),
            inside: 0..tree.syntax().text_range().end().into(),
        }));
    }
    let last = test_modules(tree)
        .filter_map(|module| module.item_list())
        .last();
    let Some(list) = last else {
        return Ok(None);
    };
    let open = list.l_curly_token().ok_or("The test module has no `{`")?;
    let close = list.r_curly_token().ok_or("The test module has no `}`")?;
    Ok(Some(Module {
        items: list.items().collect(),
        inside: open.text_range().end().into()..close.text_range().start().into(),
    }))
}

/// The functions in `code`, which has nothing else and at least one test.
fn functions(code: &str) -> Result<SourceFile, String> {
    let parse = SourceFile::parse(code.trim(), Edition::CURRENT);
    if let Some(error) = parse.errors().first() {
        return Err(format!("A test is not Rust: {error}"));
    }
    let tree = parse.tree();
    let is_function = |item: ast::Item| matches!(item, ast::Item::Fn(_));
    if !tree.items().all(is_function) {
        return Err("There is more than functions in a test".into());
    }
    if !(tree.items()).any(|item| matches!(item, ast::Item::Fn(function) if is_test(&function))) {
        return Err("There is code without a test".into());
    }
    Ok(tree)
}

/// Whether `code` is one `use` declaration.
pub(crate) fn is_import_code(code: &str) -> bool {
    only_import(code).is_ok()
}

/// The names of the tests in `code`.
pub(crate) fn test_names(code: &str) -> Vec<String> {
    (SourceFile::parse(code, Edition::CURRENT).tree().items())
        .filter(|item| matches!(item, ast::Item::Fn(function) if is_test(function)))
        .filter_map(|item| name(&item))
        .collect()
}

/// What the names of tests end with while they are tried.
const TRIED: &str = "_in_a_trial";

/// `code` with the names that its tests have while they are tried. No other test
/// of the project can be taken for one of them.
pub(crate) fn for_trial(code: &str) -> String {
    let tree = SourceFile::parse(code, Edition::CURRENT).tree();
    let ends: Vec<usize> = (tree.items())
        .filter_map(|item| match item {
            ast::Item::Fn(function) if is_test(&function) => function.name(),
            _ => None,
        })
        .map(|name| name.syntax().text_range().end().into())
        .collect();
    let mut code = code.to_owned();
    for end in ends.into_iter().rev() {
        code.insert_str(end, TRIED);
    }
    code
}

/// `text` about tests that were tried, with their own names.
pub(crate) fn after_trial(text: &str) -> String {
    text.replace(TRIED, "")
}

fn is_import(item: &ast::Item) -> bool {
    matches!(item, ast::Item::Use(_))
}

/// `code` if it is one `use` declaration.
fn only_import(code: &str) -> Result<ast::Use, String> {
    let parse = SourceFile::parse(code.trim(), Edition::CURRENT);
    let mut items = parse.tree().items();
    match (items.next(), items.next()) {
        (Some(ast::Item::Use(import)), None) if parse.errors().is_empty() => Ok(import),
        _ => Err(format!("`{}` is no import", code.trim())),
    }
}

/// Those of `imports` that the `chosen` ones of `tests` need. An import whose
/// names no test has is always needed: it can be a trait, or stand for many
/// names.
pub(crate) fn needed(imports: &[String], tests: &[&str], chosen: &[&str]) -> Vec<String> {
    let words = |tests: &[&str]| -> HashSet<String> {
        let trees = tests
            .iter()
            .map(|test| SourceFile::parse(test, Edition::CURRENT).tree());
        (trees.flat_map(|tree| tree.syntax().descendants_with_tokens().collect::<Vec<_>>()))
            .filter_map(NodeOrToken::into_token)
            .filter(|token| token.kind() == SyntaxKind::IDENT)
            .map(|token| token.text().to_owned())
            .collect()
    };
    let (all, used) = (words(tests), words(chosen));
    let is_needed = |import: &&String| {
        let names = only_import(import).map_or_else(|_| Vec::new(), |import| names(&import));
        let has = |words: &HashSet<String>| names.iter().any(|name| words.contains(name));
        has(&used) || !has(&all)
    };
    imports.iter().filter(is_needed).cloned().collect()
}

/// The names that an import gives to what it brings.
fn names(import: &ast::Use) -> Vec<String> {
    (import.syntax().descendants())
        .filter_map(ast::UseTree::cast)
        .filter(|tree| tree.use_tree_list().is_none())
        .filter_map(|tree| match tree.rename() {
            Some(renamed) => Some(renamed.name()?.text().to_string()),
            None => Some(tree.path()?.segment()?.name_ref()?.text().to_string()),
        })
        .collect()
}

fn name(item: &ast::Item) -> Option<String> {
    match item {
        ast::Item::Fn(function) => Some(function.name()?.text().to_string()),
        _ => None,
    }
}

/// The code without its comments and its layout.
fn code(node: &SyntaxNode) -> String {
    let tokens: Vec<_> = (node.descendants_with_tokens())
        .filter_map(NodeOrToken::into_token)
        .filter(|token| !token.kind().is_trivia())
        .collect();
    let texts: Vec<_> = tokens.iter().map(|token| token.text()).collect();
    texts.join(" ")
}

/// The code with `margin` on each of its lines, but not inside of texts.
fn indented(code: &SyntaxNode, margin: &str) -> String {
    let mut text = margin.to_owned();
    for token in (code.descendants_with_tokens()).filter_map(NodeOrToken::into_token) {
        match token.text().rsplit_once('\n') {
            Some((lines, last)) if token.kind().is_trivia() => {
                text.push_str(lines);
                text.push('\n');
                text.push_str(margin);
                text.push_str(last);
            }
            _ => text.push_str(token.text()),
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST: &str = "#[test]\nfn it_adds() {\n    let text = \"a\n  b\";\n\n    // Why\n    assert_eq!(add(1, 2), Rc::new(3));\n}\n";
    const INDENTED: &str = "    #[test]\n    fn it_adds() {\n        let text = \"a\n  b\";\n\n        // Why\n        assert_eq!(add(1, 2), Rc::new(3));\n    }";

    fn texts(texts: &[&str]) -> Vec<String> {
        texts.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_file_without_tests_gets_a_module_for_them() {
        let file = "fn add(a: u8, b: u8) -> u8 {\n    a + b\n}\n\n\n";
        assert_eq!(imports(file, Section::Braces), ["use super::*;"]);
        let wanted = texts(&["use std::{rc::Rc};"]);
        let second = "#[tokio::test]\nasync fn two() {}";
        let added = add(file, Section::Braces, &wanted, &[TEST, second]).unwrap();
        let expected = format!(
            "fn add(a: u8, b: u8) -> u8 {{\n    a + b\n}}\n\n#[cfg(test)]\nmod tests {{\n    use super::*;\n    use std::{{rc::Rc}};\n\n{INDENTED}\n\n    #[tokio::test]\n    async fn two() {{}}\n}}\n"
        );
        assert_eq!(added.text, expected);
        assert_eq!(&added.text[added.ranges[0].clone()], INDENTED);
        let tests = [9, 10, 17, 18, 20].map(|line| added.test_on(line));
        assert_eq!(tests, [None, Some(0), Some(0), None, Some(1)]);
        assert_eq!(test_names(TEST), ["it_adds"]);
        assert!(added.text[added.ranges[1].clone()].ends_with("two() {}"));
    }

    #[test]
    fn tests_go_behind_the_others_and_imports_to_the_others() {
        let file = |import: &str, added: &str| {
            format!(
                "#[cfg(test)]\nmod tests {{\n    use super::{{a}};{import}\n\n    #[test]\n    fn one() {{}}\n{added}}}\n\nfn last() {{}}\n"
            )
        };
        assert_eq!(imports(&file("", ""), Section::Braces), ["use super::{a};"]);
        let wanted = texts(&["use  super::{ a };", "use std::rc::Rc;", "use a::b as Rc;"]);
        let added = add(&file("", ""), Section::Braces, &wanted, &[TEST]).unwrap();
        let expected = file(
            "\n    use std::rc::Rc;\n    use a::b as Rc;",
            &format!("\n{INDENTED}\n"),
        );
        assert_eq!(added.text, expected);
        let empty = "#[cfg(test)]\nmod tests {}\n";
        let empty = add(empty, Section::Braces, &[], &[TEST]).unwrap();
        assert_eq!(
            empty.text,
            format!("#[cfg(test)]\nmod tests {{\n{INDENTED}\n}}\n")
        );
    }

    #[test]
    fn a_file_can_be_all_for_tests() {
        let (one, two) = ("#[test]\nfn one() {}\n", "#[test]\nfn two() {\n    2;\n}\n");
        let add = |file: &str, imports: &[&str]| {
            add(file, Section::File, &texts(imports), &[two])
                .unwrap()
                .text
        };
        assert_eq!(
            add(
                &format!("//! About.\n\nuse super::*;\n\n{one}"),
                &["use a::b;"]
            ),
            format!("//! About.\n\nuse super::*;\nuse a::b;\n\n{one}\n{two}")
        );
        assert_eq!(
            add(&format!("//! About.\n\n{one}"), &["use a::b;", "use c::d;"]),
            format!("//! About.\n\nuse a::b;\nuse c::d;\n\n{one}\n{two}")
        );
        assert_eq!(add("", &[]), two);
    }

    #[test]
    fn tests_in_a_file_of_their_own_are_found() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        for name in ["tests.rs", "test_util.rs"] {
            std::fs::write(root.join(name), "").unwrap();
        }
        let files = retrowork_platform::here().files().clone();
        let found = |text: &str| tests_file(&files, &root.join("lib.rs"), text);
        let tests = Some(root.join("tests.rs"));
        assert_eq!(found("#[cfg(test)]\nmod tests;"), tests);
        assert_eq!(
            found("#[cfg(test)]\n#[path = \"tests.rs\"]\nmod lib_test;"),
            tests
        );
        for elsewhere in ["mod test_util;", "mod tests {}", "mod gone_tests;"] {
            assert_eq!(found(&format!("#[cfg(test)]\n{elsewhere}")), None);
        }
    }

    #[test]
    fn only_tests_and_imports_are_added() {
        let file = "#[cfg(test)]\nmod tests {\n    fn it_adds() {}\n}\n";
        let refused = |imports: &[&str], test: &str| {
            add(file, Section::Braces, &texts(imports), &[test]).unwrap_err()
        };
        assert_eq!(refused(&[], TEST), "There is a `it_adds` already");
        assert_eq!(
            refused(&[], "fn helper() {}"),
            "There is code without a test"
        );
        assert_eq!(
            refused(&[], "struct S;"),
            "There is more than functions in a test"
        );
        assert!(refused(&[], "#[test]\nfn a() {\n}\n}").contains("not Rust"));
        let other = TEST.replace("it", "x");
        assert_eq!(
            refused(&["fn evil() {}"], &other),
            "`fn evil() {}` is no import"
        );
        assert!(!is_import_code("fn evil() {}") && is_import_code("use a::b;"));
        let twice = add(file, Section::Braces, &[], &[&other, &other]).unwrap_err();
        assert_eq!(twice, "There is a `x_adds` already");
    }

    #[test]
    fn a_test_has_a_name_of_its_own_while_it_is_tried() {
        let code = "#[test]\nfn one() { helper(\"one\") }\n\nfn helper(_: &str) {}\n\n#[tokio::test]\nasync fn two() {}";
        let tried = for_trial(code);
        assert_eq!(test_names(&tried), ["one_in_a_trial", "two_in_a_trial"]);
        assert!(tried.contains("fn helper(") && tried.contains("(\"one\")"));
        assert_eq!(after_trial(&tried), code);
    }

    #[test]
    fn a_test_gets_the_imports_that_it_needs() {
        let imports = texts(&[
            "use std::{rc::Rc, sync::Arc as Shared};",
            "use std::cell::Cell;",
            "use std::io::Write;",
            "use crate::shapes::*;",
        ]);
        let other = "#[test]\nfn b() { Cell::new(1); }";
        let needed = |chosen: &str| {
            let needed = needed(&imports, &[TEST, other], &[chosen]);
            let words = needed.iter().map(|import| import.replace("use ", ""));
            words.collect::<Vec<_>>().join(" ")
        };
        let always = "std::io::Write; crate::shapes::*;";
        assert_eq!(
            needed(TEST),
            format!("std::{{rc::Rc, sync::Arc as Shared}}; {always}")
        );
        assert_eq!(needed(other), format!("std::cell::Cell; {always}"));
    }

    #[test]
    fn the_whole_function_around_the_caret_gets_tests() {
        let file = "/// Adds.\nfn add() {\n    fn inner() {}\n}\n\n#[test]\nfn a() { 1 }\n\n#[cfg(test)]\nmod tests {\n    fn b() { 2 }\n}\n";
        let at = |text: &str| function_at(file, file.find(text).unwrap());
        let found = at("inner").unwrap();
        assert_eq!(found.name, "add");
        assert_eq!(
            &file[found.range],
            "/// Adds.\nfn add() {\n    fn inner() {}\n}"
        );
        assert_eq!(at("1 }"), None);
        assert_eq!(at("2 }"), None);
    }
}
