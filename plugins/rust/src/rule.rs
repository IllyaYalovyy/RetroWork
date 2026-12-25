//! A rule for replacing code, made from one example of a change.

use std::{collections::HashSet, ops::Range};

use ra_ap_syntax::{
    AstNode, Edition, NodeOrToken, SourceFile, SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken,
    WalkEvent,
    ast::{self, Expr},
};

/// The rule that does to other places what was done to one, in the notation
/// of rust-analyzer: `open($path, true) ==>> open_new($path)`.
///
/// `old` and `new` are texts of one file that differ in this place only. There
/// is no rule if more than one expression, type or pattern changed, if a value
/// is in one side twice, or if the old code has nothing that tells it from
/// other code.
pub(crate) fn from_example(old: &str, new: &str) -> Option<String> {
    let parse = |text: &str| SourceFile::parse(text, Edition::CURRENT).syntax_node();
    let mut texts = [old.to_owned(), new.to_owned()];
    let mut arguments = None;
    let (mut old, mut new) = loop {
        let (old, new) = changed_nodes(parse(&texts[0]), parse(&texts[1]));
        // What a macro gets is not parsed. Without its name, it looks like a
        // tuple, an array or a block.
        let name = macro_around(&old).filter(|name| macro_around(&new).as_ref() == Some(name));
        let Some(name) = name else {
            break (old, new);
        };
        for text in &mut texts {
            text.replace_range(name.clone(), &" ".repeat(name.len()));
        }
        arguments = Some(name.end);
    };
    loop {
        let start = usize::from(old.text_range().start());
        let is_all_arguments = arguments.is_some_and(|arguments| start <= arguments);
        if old.kind() == SyntaxKind::BLOCK_EXPR || is_all_arguments {
            return None;
        }
        if is_same_sort(&old, &new) {
            let open = open_values(&old, &new)?;
            if is_specific(&old, &open) {
                let rule = format!("{} ==>> {}", written(&old, &open), written(&new, &open));
                return (!has_twice(&new, &open)).then_some(rule);
            }
        }
        (old, new) = (old.parent()?, new.parent()?);
    }
}

/// The smallest nodes that contain all that differs.
fn changed_nodes(mut old: SyntaxNode, mut new: SyntaxNode) -> (SyntaxNode, SyntaxNode) {
    while old.kind() == new.kind()
        && let Some(inner) = only_difference(&old, &new)
    {
        (old, new) = inner;
    }
    (old, new)
}

/// The name of the macro that gets `node`, in bytes of the file.
fn macro_around(node: &SyntaxNode) -> Option<Range<usize>> {
    let arguments = node.ancestors().filter_map(ast::TokenTree::cast).last()?;
    let call = ast::MacroCall::cast(arguments.syntax().parent()?)?;
    let start = call.path()?.syntax().text_range().start();
    Some(start.into()..arguments.syntax().text_range().start().into())
}

/// The child that differs, if only one does.
fn only_difference(old: &SyntaxNode, new: &SyntaxNode) -> Option<(SyntaxNode, SyntaxNode)> {
    let parts = |node: &SyntaxNode| {
        (node.children_with_tokens())
            .filter(|part| !part.kind().is_trivia())
            .collect::<Vec<_>>()
    };
    let is_same = |(old, new): &(&SyntaxElement, &SyntaxElement)| code(old) == code(new);
    let (old, new) = (parts(old), parts(new));
    let before = old.iter().zip(&new).take_while(is_same).count();
    let (old, new) = (&old[before..], &new[before..]);
    let after = (old.iter().rev().zip(new.iter().rev()))
        .take_while(is_same)
        .count();
    match (&old[..old.len() - after], &new[..new.len() - after]) {
        ([NodeOrToken::Node(old)], [NodeOrToken::Node(new)]) => Some((old.clone(), new.clone())),
        _ => None,
    }
}

/// The code without its comments and its layout.
fn code(part: &SyntaxElement) -> String {
    let tokens: Vec<_> = match part {
        NodeOrToken::Token(token) => vec![token.clone()],
        NodeOrToken::Node(node) => (node.descendants_with_tokens())
            .filter_map(NodeOrToken::into_token)
            .filter(|token| !token.kind().is_trivia())
            .collect(),
    };
    let texts: Vec<_> = tokens.iter().map(|token| token.text()).collect();
    texts.join(" ")
}

/// Whether one can stand where the other one stands, and a rule can have both.
fn is_same_sort(old: &SyntaxNode, new: &SyntaxNode) -> bool {
    let both = |is: fn(SyntaxKind) -> bool| is(old.kind()) && is(new.kind());
    both(Expr::can_cast) || both(ast::Type::can_cast) || both(ast::Pat::can_cast)
}

/// A value that can be another one elsewhere, with the name it has in a rule.
struct Value {
    code: String,
    name: String,
}

/// What can be another value elsewhere: the largest values that both sides have,
/// and the variables of the old side. `None` if the old side has one of them
/// twice, as a rule cannot ask for equal values.
fn open_values(old: &SyntaxNode, new: &SyntaxNode) -> Option<Vec<Value>> {
    let there: HashSet<_> = (new.descendants())
        .filter_map(value)
        .map(|value| code(&value.syntax().clone().into()))
        .collect();
    let mut open: Vec<Value> = Vec::new();
    let mut walk = old.preorder();
    walk.next();
    while let Some(event) = walk.next() {
        let WalkEvent::Enter(node) = event else {
            continue;
        };
        let Some(value) = value(node) else { continue };
        let code = code(&value.syntax().clone().into());
        if !there.contains(&code) && !is_variable(&value) {
            continue;
        }
        walk.skip_subtree();
        if open.iter().any(|other| other.code == code) {
            return None;
        }
        let name = name(&value);
        let is_taken = |name: &str| open.iter().any(|other| other.name == name);
        let name = (1..)
            .map(|n| {
                if n == 1 {
                    name.clone()
                } else {
                    format!("{name}{n}")
                }
            })
            .find(|name| !is_taken(name))?;
        open.push(Value { code, name });
    }
    Some(open)
}

/// Whether `value` is a local variable or one of its fields, by its name.
fn is_variable(value: &Expr) -> bool {
    match value {
        Expr::PathExpr(path) => path.path().is_some_and(|path| {
            let name = path.syntax().text().to_string();
            path.qualifier().is_none() && name.starts_with(|c: char| c.is_lowercase() || c == '_')
        }),
        Expr::FieldExpr(field) => field.expr().is_some_and(|owner| is_variable(&owner)),
        _ => false,
    }
}

/// The expression at `node`, unless it says which function is called.
fn value(node: SyntaxNode) -> Option<Expr> {
    let value = Expr::cast(node)?;
    (!is_callee(value.syntax())).then_some(value)
}

fn is_callee(node: &SyntaxNode) -> bool {
    (node.parent().and_then(ast::CallExpr::cast))
        .and_then(|call| call.expr())
        .is_some_and(|callee| callee.syntax() == node)
}

/// What a value is called in a rule: like the variable, field or method.
fn name(value: &Expr) -> String {
    let name = match value {
        Expr::RefExpr(reference) => {
            return reference
                .expr()
                .map_or("value".into(), |value| name(&value));
        }
        Expr::PathExpr(path) => (path.path())
            .and_then(|path| path.segment())
            .and_then(|segment| segment.name_ref()),
        Expr::FieldExpr(field) => field.name_ref(),
        Expr::MethodCallExpr(call) => call.name_ref(),
        _ => None,
    };
    match name.map(|name| name.text().to_lowercase()) {
        Some(name) if name == "self" => "this".into(),
        Some(name) if name.starts_with(|c: char| c.is_alphabetic()) => name,
        _ => "value".into(),
    }
}

/// Whether the code names a function, a method, a type or a macro outside of
/// its `open` values. Otherwise it is like much other code.
fn is_specific(node: &SyntaxNode, open: &[Value]) -> bool {
    let mut walk = node.preorder();
    while let Some(event) = walk.next() {
        let WalkEvent::Enter(node) = event else {
            continue;
        };
        if open_value(&node, open).is_some() {
            walk.skip_subtree();
            continue;
        }
        let is_name = match node.kind() {
            SyntaxKind::METHOD_CALL_EXPR | SyntaxKind::MACRO_CALL => true,
            SyntaxKind::PATH_EXPR if is_callee(&node) => true,
            SyntaxKind::PATH => ast::Path::cast(node).is_some_and(|path| {
                let text = path.syntax().text().to_string();
                path.qualifier().is_some() || text.starts_with(char::is_uppercase)
            }),
            _ => false,
        };
        if is_name {
            return true;
        }
    }
    false
}

/// Whether the code has one of the `open` values twice. A rule cannot.
fn has_twice(node: &SyntaxNode, open: &[Value]) -> bool {
    let mut seen = HashSet::new();
    let mut walk = node.preorder();
    while let Some(event) = walk.next() {
        if let WalkEvent::Enter(node) = event
            && let Some(value) = open_value(&node, open)
        {
            if !seen.insert(&value.name) {
                return true;
            }
            walk.skip_subtree();
        }
    }
    false
}

/// The open value that stands at `node`.
fn open_value<'a>(node: &SyntaxNode, open: &'a [Value]) -> Option<&'a Value> {
    let value = value(node.clone())?;
    let code = code(&value.syntax().clone().into());
    open.iter().find(|open| open.code == code)
}

/// One side of the rule, on one line. A rule has a name in place of each `open`
/// value.
fn written(node: &SyntaxNode, open: &[Value]) -> String {
    let mut text = String::new();
    let mut walk = node.preorder_with_tokens();
    while let Some(event) = walk.next() {
        let part = match event {
            WalkEvent::Enter(part) => part,
            WalkEvent::Leave(_) => continue,
        };
        match part {
            NodeOrToken::Node(part) => {
                let Some(value) = open_value(&part, open) else {
                    continue;
                };
                // `Point { x }` is short for `Point { x: x }`.
                let is_short = (part.parent().and_then(ast::RecordExprField::cast))
                    .is_some_and(|field| field.colon_token().is_none());
                if is_short {
                    text.push_str(&format!("{}: ", part.text()));
                }
                text.push('$');
                text.push_str(&value.name);
                walk.skip_subtree();
            }
            NodeOrToken::Token(token) if token.kind() == SyntaxKind::COMMENT => {}
            NodeOrToken::Token(token)
                if token.text().contains('\n') && token.kind().is_trivia() =>
            {
                let next = std::iter::successors(token.next_token(), SyntaxToken::next_token)
                    .find(|next| !next.kind().is_trivia());
                let is_joined = text.ends_with(['(', ' '])
                    || next.is_some_and(|next| matches!(next.text(), "." | ")" | "?"));
                if !is_joined {
                    text.push(' ');
                }
            }
            NodeOrToken::Token(token) => text.push_str(token.text()),
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rule for a change from `old` to `new` in the middle of a function.
    fn rule(old: &str, new: &str) -> Option<String> {
        let file = |line: &str| format!("fn f() {{\n    first();\n    {line}\n    last()\n}}\n");
        from_example(&file(old), &file(new))
    }

    #[test]
    fn what_both_sides_have_can_be_anything() {
        for (old, new, expected) in [
            (
                "let a = open(path, true)?;",
                "let a = open_new(path)?;",
                "open($path, true) ==>> open_new($path)",
            ),
            (
                "copy(from, &to.path);",
                "copy(&to.path, from);",
                "copy($from, $path) ==>> copy($path, $from)",
            ),
            (
                "self.items.push(x);",
                "self.items.add(x);",
                "$items.push($x) ==>> $items.add($x)",
            ),
            (
                "if x.len() == 0 {}",
                "if x.is_empty() {}",
                "$x.len() == 0 ==>> $x.is_empty()",
            ),
            (
                "wait(10);",
                "wait(Duration::from_secs(10));",
                "wait($value) ==>> wait(Duration::from_secs($value))",
            ),
            (
                "self.log(a, b + 1);",
                "log(self, b + 1, a);",
                "$this.log($a, $value) ==>> log($this, $value, $a)",
            ),
            (
                "let p = Point { x, y: 0 };",
                "let p = Point::on_x(x);",
                "Point { x: $x, y: 0 } ==>> Point::on_x($x)",
            ),
            (
                "a.b.max(c.b);",
                "max(a.b, c.b);",
                "$b.max($b2) ==>> max($b, $b2)",
            ),
            (
                "connect(host, self.port);",
                "connect(address);",
                "connect($host, $port) ==>> connect(address)",
            ),
            (
                "load(path);",
                "load(path)?;",
                "load($path) ==>> load($path)?",
            ),
            // In what a macro gets, and in a macro in there.
            (
                "println!(\"{}\", load(path));",
                "println!(\"{}\", load(path.trim()));",
                "load($path) ==>> load($path.trim())",
            ),
            (
                "assert_eq!(all, vec![load(path), last]);",
                "assert_eq!(all, vec![read(path), last]);",
                "load ==>> read",
            ),
        ] {
            assert_eq!(rule(old, new).as_deref(), Some(expected), "{old}");
        }
    }

    #[test]
    fn a_rule_names_what_it_replaces() {
        for (old, new, expected) in [
            ("start(now);", "begin(now);", Some("start ==>> begin")),
            (
                "let a: Rc<str> = b;",
                "let a: Arc<str> = b;",
                Some("Rc<str> ==>> Arc<str>"),
            ),
            ("wait(1);", "wait(2);", Some("wait(1) ==>> wait(2)")),
            (
                "a\n        .b()\n        // Why\n        .c();",
                "a.b();",
                Some("$b.c() ==>> $b"),
            ),
            // Swapping any two values is no rule, and neither are statements.
            ("a + b;", "b + a;", None),
            ("a();", "a();\n    b();", None),
            ("assert_eq!(a(), 1);", "assert_eq!(b(), 2);", None),
            // A rule cannot have a value twice.
            ("max(a, a);", "same(a);", None),
            ("open(path);", "open(path, path.len());", None),
        ] {
            assert_eq!(rule(old, new).as_deref(), expected, "{old}");
        }
    }
}
