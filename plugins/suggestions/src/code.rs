//! The struct around the caret, where the user defines it or writes a value of
//! it: what is there, and how one more field is added.

use std::ops::Range;

use ra_ap_syntax::{
    AstNode, Direction, Edition, SourceFile, SyntaxKind, SyntaxNode, SyntaxToken, TextSize,
    ast::{self, HasAttrs, HasName, HasVisibility},
};

/// The most code that a question has, in bytes.
const MAX_CODE: usize = 12 * 1024;

/// A struct with the caret between its braces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Struct {
    /// Its name. In a value of it, the path that stands before the braces.
    pub(crate) name: String,
    pub(crate) kind: Kind,
    /// The names of the fields that are there.
    pub(crate) fields: Vec<String>,
    /// The code that tells what it is for: the struct with what stands before
    /// and after it.
    pub(crate) code: String,
    room: Room,
}

/// What the braces are for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// They define the struct.
    Definition { docs: String, visibility: String },
    /// They make a value of it. They open before the byte `open`.
    Value { open: usize },
}

/// A field that the struct may need.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Field {
    pub(crate) name: String,
    /// Empty if it is not known.
    pub(crate) ty: String,
    pub(crate) docs: String,
    /// A Rust expression, or empty if none is known.
    pub(crate) value: String,
}

/// How one more field gets into a text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Addition {
    /// The bytes that `text` replaces.
    pub(crate) range: Range<usize>,
    pub(crate) text: String,
    /// The bytes of `text` that the user may want to change next.
    pub(crate) selected: Range<usize>,
}

/// The place for one more field.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Room {
    /// The bytes that go: the space before the closing brace, or before `..`.
    /// It can have a comment behind the last field, which `before` keeps.
    bytes: Range<usize>,
    before: String,
    /// What stands before the field on its line. `None` if the braces are on
    /// one line, which stays so.
    margin: Option<String>,
    after: String,
    /// Whether more follows, so that the field needs a comma on one line, too.
    has_next: bool,
}

/// The fields between two braces.
struct List {
    open: usize,
    close: usize,
    fields: Vec<(String, SyntaxNode)>,
    /// Where `..` is, which stays last.
    rest: Option<usize>,
}

impl Field {
    /// Its name with its type, if that is known.
    pub(crate) fn declaration(&self) -> String {
        match self.ty.as_str() {
            "" => self.name.clone(),
            ty => format!("{}: {ty}", self.name),
        }
    }

    /// Whether a struct is still Rust with this field.
    pub(crate) fn is_rust(&self) -> bool {
        let code = format!("struct S {{ {}: {} }}", self.name, self.ty);
        let parse = SourceFile::parse(&code, Edition::CURRENT);
        let first = (parse.tree().syntax().descendants()).find_map(ast::RecordField::cast);
        // More code can follow in the type and still be Rust.
        parse.errors().is_empty()
            && first.is_some_and(|field| {
                let has = |node: Option<&SyntaxNode>, text: &str| {
                    node.is_some_and(|node| node.text() == text.trim())
                };
                has(field.name().as_ref().map(AstNode::syntax), &self.name)
                    && has(field.ty().as_ref().map(AstNode::syntax), &self.ty)
            })
    }
}

/// Whether `value` is one Rust expression.
pub(crate) fn is_expression(value: &str) -> bool {
    let code = format!("const C: T = S {{ f: {value} }};");
    let parse = SourceFile::parse(&code, Edition::CURRENT);
    let first = (parse.tree().syntax().descendants()).find_map(ast::RecordExprField::cast);
    let first = first.and_then(|field| field.expr());
    parse.errors().is_empty()
        && first.is_some_and(|expression| expression.syntax().text() == value.trim())
}

impl List {
    fn new(
        braces: (Option<SyntaxToken>, Option<SyntaxToken>),
        fields: impl Iterator<Item = (Option<String>, SyntaxNode)>,
        rest: Option<SyntaxToken>,
    ) -> Option<Self> {
        let start = |token: SyntaxToken| usize::from(token.text_range().start());
        Some(Self {
            open: braces.0?.text_range().end().into(),
            close: start(braces.1?),
            fields: (fields.filter_map(|(name, field)| Some((name?, field)))).collect(),
            rest: rest.map(start),
        })
    }

    fn defined(list: &ast::RecordFieldList) -> Option<Self> {
        let fields = list.fields().map(|field| {
            let name = field.name().map(|name| name.text().to_string());
            (name, field.syntax().clone())
        });
        Self::new((list.l_curly_token(), list.r_curly_token()), fields, None)
    }

    fn written(list: &ast::RecordExprFieldList) -> Option<Self> {
        let fields = list.fields().map(|field| {
            let name = field.field_name().map(|name| name.text().to_string());
            (name, field.syntax().clone())
        });
        let braces = (list.l_curly_token(), list.r_curly_token());
        Self::new(braces, fields, list.dotdot_token())
    }

    fn names(&self) -> Vec<String> {
        self.fields.iter().map(|(name, _)| name.clone()).collect()
    }

    /// The place behind the last field. `item` is where the struct starts.
    /// The field gets a line of its own if `in_lines`.
    fn room(&self, text: &str, item: usize, in_lines: bool) -> Room {
        let last = self.fields.last().map(|(_, field)| field);
        let comma = last.and_then(|field| {
            (field.siblings_with_tokens(Direction::Next))
                .find(|next| next.kind() == SyntaxKind::COMMA)
        });
        let start: usize = match (&comma, last) {
            (Some(comma), _) => comma.text_range().end().into(),
            (None, Some(field)) => field.text_range().end().into(),
            (None, None) => self.open,
        };
        let end = self.rest.unwrap_or(self.close).max(start);
        let missing = if last.is_some() && comma.is_none() {
            ","
        } else {
            ""
        };
        let kept = format!("{missing}{}", text[start..end].trim_end());
        let has_next = self.rest.is_some();
        if !in_lines {
            return Room {
                bytes: start..end,
                before: format!("{kept} "),
                margin: None,
                after: " ".into(),
                has_next,
            };
        }
        let outside = indentation(text, item);
        let first_on_line = |at: usize| {
            let line = text[..at].trim_end_matches([' ', '\t']);
            (line.ends_with('\n')).then(|| text[line.len()..at].to_owned())
        };
        let nearest = last.map(|field| usize::from(field.text_range().start()));
        let margin = (nearest.or(self.rest))
            .and_then(first_on_line)
            .unwrap_or_else(|| format!("{outside}    "));
        let next = if has_next { &margin } else { &outside };
        Room {
            bytes: start..end,
            before: format!("{kept}\n{margin}"),
            after: format!("\n{next}"),
            margin: Some(margin),
            has_next,
        }
    }
}

impl Struct {
    /// The innermost struct with the byte `offset` of `text` between its
    /// braces. Code in a block between them is about something else.
    pub(crate) fn at(text: &str, offset: usize) -> Option<Self> {
        let (source, at) = syntax_around(text, offset)?;
        source.token_at_offset(at).find_map(|token| {
            (token.parent_ancestors())
                .take_while(|node| !ast::BlockExpr::can_cast(node.kind()))
                .find_map(|node| Self::listed_in(text, offset, node))
        })
    }

    /// The struct whose list of fields is `node`, if `offset` is in there.
    fn listed_in(text: &str, offset: usize, node: SyntaxNode) -> Option<Self> {
        let (list, item, name, kind) = if let Some(list) = ast::RecordFieldList::cast(node.clone())
        {
            let item = ast::Struct::cast(node.parent()?)?;
            let list = List::defined(&list)?;
            let visibility = match list.fields.last() {
                Some((_, field)) => ast::RecordField::cast(field.clone())?.visibility(),
                None => item.visibility(),
            };
            let docs = item.doc_comments().map(|comment| format!("{comment}\n"));
            let kind = Kind::Definition {
                docs: docs.collect(),
                visibility: visibility.map_or_else(String::new, |shown| format!("{shown} ")),
            };
            // The item starts with the comments above it.
            let start = item.struct_token()?.text_range().start();
            (list, start, item.name()?.text().to_string(), kind)
        } else {
            let list = List::written(&ast::RecordExprFieldList::cast(node.clone())?)?;
            let path = ast::RecordExpr::cast(node.parent()?)?.path()?;
            let kind = Kind::Value { open: list.open };
            let start = path.syntax().text_range().start();
            (list, start, path.syntax().text().to_string(), kind)
        };
        if offset < list.open || offset > list.close {
            return None;
        }
        let item: usize = item.into();
        let in_lines = match kind {
            Kind::Definition { .. } => true,
            Kind::Value { .. } => text[list.open..list.close].contains('\n'),
        };
        Some(Self {
            name,
            kind,
            fields: list.names(),
            code: around(text, item..list.close + 1),
            room: list.room(text, item, in_lines),
        })
    }

    pub(crate) fn has(&self, field: &str) -> bool {
        self.fields.iter().any(|name| name == field)
    }

    /// The code of `field` as it stands between the braces, and the part of it
    /// that the user may want to change.
    pub(crate) fn code_of(&self, field: &Field) -> (String, Range<usize>) {
        let Field {
            name,
            ty,
            docs,
            value,
        } = field;
        match &self.kind {
            Kind::Definition { visibility, .. } => {
                let docs = docs.lines().map(|line| format!("/// {}\n", line.trim()));
                let code = format!("{}{visibility}{name}: {ty},", docs.collect::<String>());
                let end = code.len() - usize::from(ty.is_empty());
                (code, end..end)
            }
            Kind::Value { .. } => {
                let comma = if self.room.margin.is_some() || self.room.has_next {
                    ","
                } else {
                    ""
                };
                // A variable of the name of the field is not written twice.
                let start = if value == name { 0 } else { name.len() + 2 };
                let head = if value == name {
                    String::new()
                } else {
                    format!("{name}: ")
                };
                (format!("{head}{value}{comma}"), start..start + value.len())
            }
        }
    }

    /// What adds `field` behind the others.
    pub(crate) fn add(&self, field: &Field) -> Addition {
        let Room {
            bytes,
            before,
            margin,
            after,
            ..
        } = &self.room;
        let (code, selected) = self.code_of(field);
        let margin = margin.as_deref().unwrap_or_default();
        let place = |at: usize| before.len() + at + margin.len() * code[..at].matches('\n').count();
        Addition {
            range: bytes.clone(),
            selected: place(selected.start)..place(selected.end),
            text: format!(
                "{before}{}{after}",
                code.replace('\n', &format!("\n{margin}"))
            ),
        }
    }
}

/// The syntax of `text`, and its byte `offset` in there. The macro calls around
/// it are read as plain code: without its name, what a macro gets looks like a
/// tuple, an array or a block. All else stays in its place.
fn syntax_around(text: &str, offset: usize) -> Option<(SyntaxNode, TextSize)> {
    let place = u32::try_from(offset).ok();
    let at = TextSize::from(place.filter(|_| offset <= text.len())?);
    let mut text = text.to_owned();
    loop {
        let source = SourceFile::parse(&text, Edition::CURRENT).tree();
        let mut calls = (source.syntax().token_at_offset(at))
            .filter_map(|token| token.parent_ancestors().find_map(ast::MacroCall::cast));
        let name = calls.next().and_then(|call| {
            let start = call.path()?.syntax().text_range().start();
            Some(usize::from(start)..usize::from(call.excl_token()?.text_range().end()))
        });
        let Some(name) = name else {
            return Some((source.syntax().clone(), at));
        };
        text.replace_range(name.clone(), &" ".repeat(name.len()));
    }
}

/// The fields of the value that opens at `open` in `text`, each with the code
/// of what it gets.
pub(crate) fn values(text: &str, open: usize) -> Option<Vec<(String, String)>> {
    let (source, _) = syntax_around(text, open)?;
    let list = (source.descendants())
        .filter_map(ast::RecordExprFieldList::cast)
        .find(|list| {
            let brace = list.l_curly_token();
            brace.is_some_and(|brace| usize::from(brace.text_range().end()) == open)
        })?;
    let value = |field: ast::RecordExprField| {
        let value = field.expr()?.syntax().text().to_string();
        Some((field.field_name()?.text().to_string(), value))
    };
    Some(list.fields().filter_map(value).collect())
}

/// The blank start of the line that has the byte `at`.
fn indentation(text: &str, at: usize) -> String {
    let line = text[..at].rfind('\n').map_or(0, |end| end + 1);
    (text[line..at].chars())
        .take_while(|character| character.is_whitespace())
        .collect()
}

/// Whole lines of `text` around the lines `item`. What stands before them tells
/// more than what follows, because code is mostly written downwards.
fn around(text: &str, item: Range<usize>) -> String {
    let spare = MAX_CODE.saturating_sub(item.len());
    let after = (text.len() - item.end).min(spare / 4);
    let before = item.start.min(spare - after);
    let mut start = text.floor_char_boundary(item.start - before);
    if start > 0 {
        let line = text[start..item.start]
            .find('\n')
            .map(|end| start + end + 1);
        start = line.unwrap_or(item.start);
    }
    let mut end = text.floor_char_boundary(item.end + after);
    if end < text.len() {
        let line = text[item.end..end]
            .rfind('\n')
            .map(|start| item.end + start);
        end = line.unwrap_or(item.end);
    }
    text[start..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text without the `|` that stands for the caret, and its byte.
    fn caret(text: &str) -> (String, usize) {
        let at = text.find('|').expect("the text has a caret");
        (text.replacen('|', "", 1), at)
    }

    fn field(name: &str, ty: &str, docs: &str) -> Field {
        Field {
            name: name.into(),
            ty: ty.into(),
            docs: docs.into(),
            value: "0".into(),
        }
    }

    /// The text with `field` added at its caret, with `|` around what is
    /// selected then, or at the caret if nothing is.
    fn with(text: &str, field: &Field) -> String {
        let (text, at) = caret(text);
        let Addition {
            range,
            text: mut added,
            selected,
        } = Struct::at(&text, at).unwrap().add(field);
        added.insert(selected.end, '|');
        if !selected.is_empty() {
            added.insert(selected.start, '|');
        }
        [&text[..range.start], &added, &text[range.end..]].concat()
    }

    #[test]
    fn a_field_goes_behind_the_others_in_their_style() {
        let size = field("size", "u32", "How large it is.");
        for (before, after) in [
            (
                "/// A box.\npub struct Crate {|}\n",
                "/// A box.\npub struct Crate {\n    /// How large it is.\n    pub size: u32,|\n}\n",
            ),
            (
                "mod a {\n  struct Crate {\n    pub(crate) one: u8 // Why.\n    |\n  }\n}",
                "mod a {\n  struct Crate {\n    pub(crate) one: u8, // Why.\n    \
                 /// How large it is.\n    pub(crate) size: u32,|\n  }\n}",
            ),
            (
                "struct Crate { one: u8 /* Why. */ |}",
                "struct Crate { one: u8, /* Why. */\n    /// How large it is.\n    size: u32,|\n}",
            ),
        ] {
            assert_eq!(with(before, &size), after);
        }
        assert_eq!(
            with(
                "struct Crate {\n    one|: u8,\n\n\n}",
                &field("two", "", "")
            ),
            "struct Crate {\n    one: u8,\n    two: |,\n}"
        );
    }

    #[test]
    fn a_value_keeps_its_lines_and_its_rest_stays_last() {
        let size = field("size", "u32", "How large it is.");
        for (before, after) in [
            ("let a = Crate {|};", "let a = Crate { size: |0| };"),
            (
                "let a = b::Crate { one: 1| };",
                "let a = b::Crate { one: 1, size: |0| };",
            ),
            (
                "let a = Crate { one, |};",
                "let a = Crate { one, size: |0| };",
            ),
            (
                "assert_eq!(a, std::vec![Crate { one| }; 2]);",
                "assert_eq!(a, std::vec![Crate { one, size: |0| }; 2]);",
            ),
            (
                "let a = Crate { |..b };",
                "let a = Crate { size: |0|, ..b };",
            ),
            (
                "let a = Crate { one, ..b| };",
                "let a = Crate { one, size: |0|, ..b };",
            ),
            (
                "    let a = Crate {\n    |\n    };",
                "    let a = Crate {\n        size: |0|,\n    };",
            ),
            (
                "let a = Crate {\n  one: 1 // Why.\n|\n};",
                "let a = Crate {\n  one: 1, // Why.\n  size: |0|,\n};",
            ),
            (
                "let a = Crate {\n  one,\n  |..b\n};",
                "let a = Crate {\n  one,\n  size: |0|,\n  ..b\n};",
            ),
        ] {
            let main = |code: &str| format!("fn main() {{\n{code}\n}}");
            assert_eq!(with(&main(before), &size), main(after));
        }
        // A variable of the same name is enough.
        let size = Field {
            value: "size".into(),
            ..size
        };
        assert_eq!(
            with("const A: Crate = Crate { one: 1| };", &size),
            "const A: Crate = Crate { one: 1, |size| };"
        );
    }

    #[test]
    fn the_innermost_struct_around_the_caret_counts() {
        for text in [
            "struct Crate| {}",
            "struct Crate {}|",
            "struct Crate(u8|);",
            "enum Kind { One { size|: u8 } }",
            "const A: Crate = Crate { size: { 1| } };",
            "macro_rules! new { () => { Crate { size| } } }",
            "|",
        ] {
            let (text, at) = caret(text);
            assert_eq!(Struct::at(&text, at), None, "{text}");
        }
        assert_eq!(Struct::at("struct A {}", 100), None);
        let (text, at) = caret("// One.\n/// Two.\nstruct Crate<T> {\n    one: T,\n    two|\n}");
        let found = Struct::at(&text, at).unwrap();
        let docs = "/// Two.\n".to_owned();
        let visibility = String::new();
        assert_eq!(found.kind, Kind::Definition { docs, visibility });
        assert_eq!(
            (&*found.name, &*found.fields),
            ("Crate", &["one".into(), "two".into()][..])
        );
        for (text, name) in [
            ("const A: B = B { one: C { two| } };", "C"),
            ("const A: B = B { one: C { two }| };", "B"),
            ("const A: B = d::B::<u8> { one: |C { two } };", "d::B::<u8>"),
        ] {
            let (text, at) = caret(text);
            let found = Struct::at(&text, at).unwrap();
            let open = text.find(&format!("{name} {{")).unwrap() + name.len() + 2;
            assert_eq!((&*found.name, found.kind), (name, Kind::Value { open }));
        }
    }

    #[test]
    fn a_question_has_whole_lines_around_the_struct() {
        let many = "// äöü\n".repeat(4000);
        let text = format!("{many}struct Crate {{\n}}\n{many}");
        let found = Struct::at(&text, many.len() + 14).unwrap();
        assert!(found.code.len() <= MAX_CODE);
        let (before, after) = found.code.split_once("struct Crate {\n}").unwrap();
        assert!(before.len() > 3 * after.len() - 20 && !after.is_empty());
        assert!(
            before
                .lines()
                .chain(after.lines().skip(1))
                .all(|line| line == "// äöü")
        );
        assert_eq!(around("a\nb\nc", 2..3), "a\nb\nc");
    }

    #[test]
    fn only_rust_is_suggested() {
        for (ty, is_rust) in [
            ("Option<&'static [u8]>", true),
            ("", false),
            ("u8, more: u8", false),
            ("u8 } fn evil() {", false),
        ] {
            assert_eq!(field("size", ty, "").is_rust(), is_rust, "{ty}");
        }
        assert!(!field("the size", "u8", "").is_rust());
        for (value, is_rust) in [
            ("Vec::new()", true),
            ("|x| x + 1", true),
            ("", false),
            ("1, more: 2", false),
            ("1 } }; fn evil() {", false),
        ] {
            assert_eq!(is_expression(value), is_rust, "{value}");
        }
    }

    #[test]
    fn values_are_read_field_by_field() {
        let text = "fn main() { a(B { c: 1 }, D { e, f: Vec::new(), ..g }) }";
        let open = text.find("D {").unwrap() + 3;
        let found = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        assert_eq!(
            values(text, open).unwrap(),
            [found("e", "e"), found("f", "Vec::new()")]
        );
        assert_eq!(values(text, open + 1), None);
        let in_macro = text.replace("a(", "a![").replace(") }", "] }");
        assert_eq!(values(&in_macro, open + 1).unwrap().len(), 2);
    }
}
