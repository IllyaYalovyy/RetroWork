//! The code around the caret that can lack something: a struct, a value of one, a
//! `match`, or an `impl` of a trait. It tells which parts are there, and how one
//! more is added.

use std::ops::Range;

use ra_ap_syntax::{
    AstNode, Direction, Edition, SourceFile, SyntaxKind, SyntaxNode, SyntaxToken, TextSize,
    ast::{self, HasAttrs, HasGenericParams, HasName, HasVisibility},
};

/// The most code that a question has, in bytes.
const MAX_CODE: usize = 12 * 1024;
/// The longest name that is shown whole, in characters.
const MAX_NAME: usize = 40;
/// What stands for code that is still to be written.
const TODO: &str = "todo!()";
/// How many pieces of code around the caret are looked at.
const MAX_AROUND: usize = 4;

/// Code with a list of parts between its braces, and the caret among them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Code {
    /// What it is called: the name of a struct, the path before the braces of a
    /// value, or the beginning of a `match` or an `impl`.
    pub(crate) name: String,
    pub(crate) kind: Kind,
    /// The names of the parts that are there.
    pub(crate) parts: Vec<String>,
    /// Its bytes in the text.
    pub(crate) range: Range<usize>,
    room: Room,
}

/// What the braces are for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// They define a struct.
    Definition { docs: String, visibility: String },
    /// They make a value of a struct. They open before the byte `open`.
    Value { open: usize },
    /// They have the arms of the `match` at the byte `start`.
    Match { start: usize, open: usize },
    /// They have the items of the `impl` at the byte `start`, which is one of a
    /// trait.
    Impl { start: usize, open: usize },
}

/// Something that code may need: a field, an arm, or an item of a trait.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Part {
    /// The name of a field or an item, or the pattern of an arm.
    pub(crate) name: String,
    /// The type of a field, or the signature of an item. Empty if it is not
    /// known.
    pub(crate) ty: String,
    pub(crate) docs: String,
    /// The expression that a field or an arm gets, or empty if none is known. Of
    /// an item it is the whole code.
    pub(crate) value: String,
}

/// How one more part gets into a text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Addition {
    /// The bytes that `text` replaces.
    pub(crate) range: Range<usize>,
    pub(crate) text: String,
    /// The bytes of `text` that the user may want to change next.
    pub(crate) selected: Range<usize>,
}

/// The place for one more part.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Room {
    /// The bytes that go: the space before the closing brace, or before `..`.
    /// It can have a comment behind the last part, which `before` keeps.
    bytes: Range<usize>,
    before: String,
    /// What stands before the part on its line. `None` if the braces are on
    /// one line, which stays so.
    margin: Option<String>,
    after: String,
    /// Whether more follows, so that the part needs a comma on one line, too.
    has_next: bool,
}

/// The parts between two braces.
struct List {
    open: usize,
    close: usize,
    parts: Vec<(String, SyntaxNode)>,
    /// Where `..` is, which stays last.
    rest: Option<usize>,
}

/// How the parts of a list stand.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// All on one line.
    Line,
    /// Each on a line of its own.
    Lines,
    /// With an empty line between them.
    Apart,
}

/// A list of parts with what it is for.
struct Found {
    /// Where the code starts whose parts these are.
    item: usize,
    name: String,
    kind: Kind,
    list: List,
}

impl Kind {
    fn is_struct(&self) -> bool {
        matches!(self, Self::Definition { .. } | Self::Value { .. })
    }
}

impl Part {
    /// Whether a struct is still Rust with this field.
    pub(crate) fn is_field(&self) -> bool {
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

    /// What the `node` in a list is, and what it gets.
    fn written(text: &str, name: &str, node: &SyntaxNode) -> Self {
        let value = |expr: Option<ast::Expr>| {
            expr.map_or_else(String::new, |expr| expr.syntax().text().to_string())
        };
        let (ty, value) = if let Some(field) = ast::RecordExprField::cast(node.clone()) {
            (String::new(), value(field.expr()))
        } else if let Some(arm) = ast::MatchArm::cast(node.clone()) {
            (String::new(), value(arm.expr()))
        } else if let Some(item) = ast::AssocItem::cast(node.clone()) {
            item_code(text, &item)
        } else {
            Default::default()
        };
        Self {
            name: name.to_owned(),
            ty,
            docs: String::new(),
            value,
        }
    }
}

/// The signature of an item that an `impl` needs, and its code. A trait has no
/// types and values for its items, so these get something to replace.
fn item_code(text: &str, item: &ast::AssocItem) -> (String, String) {
    let node = item.syntax();
    let start: usize = (node.children_with_tokens())
        .find(|child| {
            let kind = child.kind();
            !(kind.is_trivia() || matches!(kind, SyntaxKind::ATTR | SyntaxKind::DOC_COMMENT))
        })
        .map_or(node.text_range(), |child| child.text_range())
        .start()
        .into();
    let end: usize = node.text_range().end().into();
    let whole = text[start..end].trim_end_matches(';');
    let (signature, code) = match item {
        ast::AssocItem::TypeAlias(alias) if alias.eq_token().is_none() => {
            let bounds = alias
                .where_clause()
                .map(|bounds| usize::from(bounds.syntax().text_range().start()));
            let head = text[start..bounds.unwrap_or(start + whole.len())].trim_end();
            let bounds = bounds.map_or(String::new(), |at| {
                format!(" {}", one_line(text[at..end].trim_end_matches(';')))
            });
            (head, format!("{head} = (){bounds};"))
        }
        ast::AssocItem::Const(constant) if constant.eq_token().is_none() => {
            (whole, format!("{whole} = {TODO};"))
        }
        ast::AssocItem::Fn(function) => {
            let body = function
                .body()
                .map(|body| body.syntax().text_range().start());
            let head = body.map_or(whole, |body| &text[start..usize::from(body)]);
            (head, text[start..end].to_owned())
        }
        _ => (whole, text[start..end].to_owned()),
    };
    let margin = format!("\n{}", indentation(text, start));
    (one_line(signature), code.replace(&margin, "\n"))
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
        parts: impl Iterator<Item = (Option<String>, SyntaxNode)>,
        rest: Option<SyntaxToken>,
    ) -> Option<Self> {
        let start = |token: SyntaxToken| usize::from(token.text_range().start());
        Some(Self {
            open: braces.0?.text_range().end().into(),
            close: start(braces.1?),
            parts: (parts.filter_map(|(name, part)| Some((name?, part)))).collect(),
            rest: rest.map(start),
        })
    }

    fn names(&self) -> Vec<String> {
        self.parts.iter().map(|(name, _)| name.clone()).collect()
    }

    /// The place behind the last part. `item` is where the code starts.
    fn room(&self, text: &str, item: usize, layout: Layout) -> Room {
        let last = self.parts.last().map(|(_, part)| part);
        let comma = last.and_then(|part| {
            (part.siblings_with_tokens(Direction::Next))
                .find(|next| next.kind() == SyntaxKind::COMMA)
        });
        let start: usize = match (&comma, last) {
            (Some(comma), _) => comma.text_range().end().into(),
            (None, Some(part)) => part.text_range().end().into(),
            (None, None) => self.open,
        };
        let end = self.rest.unwrap_or(self.close).max(start);
        let missing = if comma.is_some() || last.is_none_or(ends_itself) {
            ""
        } else {
            ","
        };
        let kept = format!("{missing}{}", text[start..end].trim_end());
        let has_next = self.rest.is_some();
        if layout == Layout::Line {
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
        let nearest = last.map(|part| usize::from(part.text_range().start()));
        let margin = (nearest.or(self.rest))
            .and_then(first_on_line)
            .unwrap_or_else(|| format!("{outside}    "));
        let next = if has_next { &margin } else { &outside };
        let gap = if layout == Layout::Apart && last.is_some() {
            "\n\n"
        } else {
            "\n"
        };
        Room {
            bytes: start..end,
            before: format!("{kept}{gap}{margin}"),
            after: format!("\n{next}"),
            margin: Some(margin),
            has_next,
        }
    }
}

/// Whether the next part can follow `part` without a comma between them.
fn ends_itself(part: &SyntaxNode) -> bool {
    match ast::MatchArm::cast(part.clone()) {
        Some(arm) => {
            arm.comma_token().is_some() || matches!(arm.expr(), Some(ast::Expr::BlockExpr(_)))
        }
        None => ast::AssocItem::can_cast(part.kind()),
    }
}

impl Found {
    /// What the list `node` belongs to, if something can be missing there.
    fn of(node: &SyntaxNode) -> Option<Self> {
        let text = |node: &SyntaxNode| node.text().to_string();
        let start = |token: SyntaxToken| usize::from(token.text_range().start());
        if let Some(list) = ast::RecordFieldList::cast(node.clone()) {
            let item = ast::Struct::cast(node.parent()?)?;
            let visibility = match list.fields().last() {
                Some(field) => field.visibility(),
                None => item.visibility(),
            };
            let docs = item.doc_comments().map(|comment| format!("{comment}\n"));
            let kind = Kind::Definition {
                docs: docs.collect(),
                visibility: visibility.map_or_else(String::new, |shown| format!("{shown} ")),
            };
            let fields = list.fields().map(|field| {
                let name = field.name().map(|name| name.text().to_string());
                (name, field.syntax().clone())
            });
            Some(Self {
                // The item starts with the comments above it.
                item: start(item.struct_token()?),
                name: item.name()?.text().to_string(),
                kind,
                list: List::new((list.l_curly_token(), list.r_curly_token()), fields, None)?,
            })
        } else if let Some(list) = ast::RecordExprFieldList::cast(node.clone()) {
            let path = ast::RecordExpr::cast(node.parent()?)?.path()?;
            let fields = list.fields().map(|field| {
                let name = field.field_name().map(|name| name.text().to_string());
                (name, field.syntax().clone())
            });
            let braces = (list.l_curly_token(), list.r_curly_token());
            let list = List::new(braces, fields, list.dotdot_token())?;
            Some(Self {
                item: path.syntax().text_range().start().into(),
                name: text(path.syntax()),
                kind: Kind::Value { open: list.open },
                list,
            })
        } else if let Some(list) = ast::MatchArmList::cast(node.clone()) {
            let item = ast::MatchExpr::cast(node.parent()?)?;
            let arms = list.arms().map(|arm| {
                let guard = arm
                    .guard()
                    .map(|guard| format!(" {}", text(guard.syntax())));
                let pattern = arm.pat().map(|pattern| text(pattern.syntax()));
                let name = pattern.map(|it| one_line(&(it + &guard.unwrap_or_default())));
                (name, arm.syntax().clone())
            });
            let list = List::new((list.l_curly_token(), list.r_curly_token()), arms, None)?;
            let start = start(item.match_token()?);
            Some(Self {
                item: start,
                name: shortened(&format!("match {}", text(item.expr()?.syntax()))),
                kind: Kind::Match {
                    start,
                    open: list.open,
                },
                list,
            })
        } else {
            let list = ast::AssocItemList::cast(node.clone())?;
            let item = ast::Impl::cast(node.parent()?)?;
            let (of, ty) = (item.trait_()?, item.self_ty()?);
            let items = list.assoc_items().map(|item| {
                let name = match &item {
                    ast::AssocItem::Const(item) => item.name(),
                    ast::AssocItem::Fn(item) => item.name(),
                    ast::AssocItem::TypeAlias(item) => item.name(),
                    ast::AssocItem::MacroCall(_) => None,
                };
                let name = name.map(|name| name.text().to_string());
                (name, item.syntax().clone())
            });
            let list = List::new((list.l_curly_token(), list.r_curly_token()), items, None)?;
            let start = start(item.impl_token()?);
            Some(Self {
                item: start,
                name: shortened(&format!(
                    "impl {} for {}",
                    text(of.syntax()),
                    text(ty.syntax())
                )),
                kind: Kind::Impl {
                    start,
                    open: list.open,
                },
                list,
            })
        }
    }

    fn code(self, text: &str) -> Code {
        let Self {
            item,
            name,
            kind,
            list,
        } = self;
        let layout = match kind {
            Kind::Value { .. } if !text[list.open..list.close].contains('\n') => Layout::Line,
            Kind::Definition { .. } | Kind::Value { .. } | Kind::Match { .. } => Layout::Lines,
            Kind::Impl { .. } => Layout::Apart,
        };
        Code {
            name,
            kind,
            parts: list.names(),
            range: item..list.close + 1,
            room: list.room(text, item, layout),
        }
    }
}

/// `text` with single blanks and no line breaks.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The beginning of `text` on one line.
fn shortened(text: &str) -> String {
    let line = one_line(text);
    match line.char_indices().nth(MAX_NAME) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line,
    }
}

impl Code {
    /// The code with the byte `offset` of `text` between its braces, the
    /// innermost first. A block inside of a struct is about something else.
    pub(crate) fn around(text: &str, offset: usize) -> Vec<Self> {
        let mut around: Vec<Found> = Vec::new();
        if let Some((source, at)) = syntax_around(text, offset) {
            for token in source.token_at_offset(at) {
                let mut in_block = false;
                for node in token.parent_ancestors() {
                    in_block |= ast::BlockExpr::can_cast(node.kind());
                    if let Some(found) = Found::of(&node)
                        && (found.list.open..=found.list.close).contains(&offset)
                        && !(in_block && found.kind.is_struct())
                        && !around.iter().any(|known| known.kind == found.kind)
                    {
                        around.push(found);
                    }
                }
            }
        }
        around.sort_by_key(|found| found.list.close - found.list.open);
        around.truncate(MAX_AROUND);
        around.into_iter().map(|found| found.code(text)).collect()
    }

    pub(crate) fn has(&self, part: &str) -> bool {
        self.parts.iter().any(|name| name == part)
    }

    /// What a list shows of `part`.
    pub(crate) fn title(&self, part: &Part) -> String {
        match (&self.kind, part.ty.as_str()) {
            (Kind::Match { .. }, _) | (_, "") => part.name.clone(),
            (Kind::Impl { .. }, signature) => signature.to_owned(),
            (Kind::Definition { .. } | Kind::Value { .. }, ty) => format!("{}: {ty}", part.name),
        }
    }

    /// The code of `part` as it stands between the braces, and the bytes of it
    /// that the user may want to change.
    pub(crate) fn code_of(&self, part: &Part) -> (String, Range<usize>) {
        let Part {
            name,
            ty,
            docs,
            value,
        } = part;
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
            Kind::Match { .. } => {
                let start = name.len() + " => ".len();
                (format!("{name} => {value},"), start..start + value.len())
            }
            Kind::Impl { .. } => {
                let place = |hole: &str| value.rfind(hole).map(|at| at..at + hole.len());
                let end = value.len();
                let no_type = || place("= ()").map(|hole| hole.start + 2..hole.end);
                (
                    value.clone(),
                    place(TODO).or_else(no_type).unwrap_or(end..end),
                )
            }
        }
    }

    /// What adds `part` behind the others.
    pub(crate) fn add(&self, part: &Part) -> Addition {
        let Room {
            bytes,
            before,
            margin,
            after,
            ..
        } = &self.room;
        let (code, selected) = self.code_of(part);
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

/// The parts that the code of this `kind` has in `text`, with what they get.
pub(crate) fn written(text: &str, kind: &Kind) -> Vec<Part> {
    let (Kind::Value { open } | Kind::Match { open, .. } | Kind::Impl { open, .. }) = kind else {
        return Vec::new();
    };
    let found = syntax_around(text, *open).and_then(|(source, _)| {
        let mut lists = source.descendants().filter_map(|node| Found::of(&node));
        lists.find(|found| found.kind == *kind)
    });
    let parts = found.map(|found| found.list.parts).unwrap_or_default();
    (parts.iter())
        .map(|(name, node)| Part::written(text, name, node))
        .collect()
}

/// The blank start of the line that has the byte `at`.
fn indentation(text: &str, at: usize) -> String {
    let line = text[..at].rfind('\n').map_or(0, |end| end + 1);
    (text[line..at].chars())
        .take_while(|character| character.is_whitespace())
        .collect()
}

/// Whole lines of `text` around the lines `item`, for a question. What stands
/// before them tells more than what follows, because code is mostly written
/// downwards.
pub(crate) fn lines_around(text: &str, item: Range<usize>) -> String {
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

    fn part(name: &str, ty: &str, docs: &str) -> Part {
        Part {
            name: name.into(),
            ty: ty.into(),
            docs: docs.into(),
            value: "0".into(),
        }
    }

    /// The innermost code around the caret of `text`.
    fn innermost(text: &str, at: usize) -> Option<Code> {
        Code::around(text, at).into_iter().next()
    }

    /// The text with `part` added at its caret, with `|` around what is
    /// selected then, or at the caret if nothing is.
    fn with(text: &str, part: &Part) -> String {
        let (text, at) = caret(text);
        let Addition {
            range,
            text: mut added,
            selected,
        } = innermost(&text, at).unwrap().add(part);
        added.insert(selected.end, '|');
        if !selected.is_empty() {
            added.insert(selected.start, '|');
        }
        [&text[..range.start], &added, &text[range.end..]].concat()
    }

    #[test]
    fn a_field_goes_behind_the_others_in_their_style() {
        let size = part("size", "u32", "How large it is.");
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
            with("struct Crate {\n    one|: u8,\n\n\n}", &part("two", "", "")),
            "struct Crate {\n    one: u8,\n    two: |,\n}"
        );
    }

    #[test]
    fn a_value_keeps_its_lines_and_its_rest_stays_last() {
        let size = part("size", "u32", "How large it is.");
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
        let size = Part {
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
            assert_eq!(innermost(&text, at), None, "{text}");
        }
        assert_eq!(innermost("struct A {}", 100), None);
        let (text, at) = caret("// One.\n/// Two.\nstruct Crate<T> {\n    one: T,\n    two|\n}");
        let found = innermost(&text, at).unwrap();
        let docs = "/// Two.\n".to_owned();
        let visibility = String::new();
        assert_eq!(found.kind, Kind::Definition { docs, visibility });
        assert_eq!(
            (&*found.name, &*found.parts),
            ("Crate", &["one".into(), "two".into()][..])
        );
        for (text, name) in [
            ("const A: B = B { one: C { two| } };", "C"),
            ("const A: B = B { one: C { two }| };", "B"),
            ("const A: B = d::B::<u8> { one: |C { two } };", "d::B::<u8>"),
        ] {
            let (text, at) = caret(text);
            let found = innermost(&text, at).unwrap();
            let open = text.find(&format!("{name} {{")).unwrap() + name.len() + 2;
            assert_eq!((&*found.name, found.kind), (name, Kind::Value { open }));
        }
    }

    #[test]
    fn a_question_has_whole_lines_around_the_struct() {
        let many = "// äöü\n".repeat(4000);
        let text = format!("{many}struct Crate {{\n}}\n{many}");
        let found = innermost(&text, many.len() + 14).unwrap();
        let shown = lines_around(&text, found.range);
        assert!(shown.len() <= MAX_CODE);
        let (before, after) = shown.split_once("struct Crate {\n}").unwrap();
        assert!(before.len() > 3 * after.len() - 20 && !after.is_empty());
        assert!(
            before
                .lines()
                .chain(after.lines().skip(1))
                .all(|line| line == "// äöü")
        );
        assert_eq!(lines_around("a\nb\nc", 2..3), "a\nb\nc");
    }

    #[test]
    fn only_rust_is_suggested() {
        for (ty, is_rust) in [
            ("Option<&'static [u8]>", true),
            ("", false),
            ("u8, more: u8", false),
            ("u8 } fn evil() {", false),
        ] {
            assert_eq!(part("size", ty, "").is_field(), is_rust, "{ty}");
        }
        assert!(!part("the size", "u8", "").is_field());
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

    /// The names and the values of the parts of a kind.
    fn read(text: &str, kind: &Kind) -> Vec<(String, String)> {
        let parts = written(text, kind).into_iter();
        parts.map(|part| (part.name, part.value)).collect()
    }

    fn pair(name: &str, value: &str) -> (String, String) {
        (name.to_owned(), value.to_owned())
    }

    #[test]
    fn values_are_read_field_by_field() {
        let text = "fn main() { a(B { c: 1 }, D { e, f: Vec::new(), ..g }) }";
        let open = text.find("D {").unwrap() + 3;
        assert_eq!(
            read(text, &Kind::Value { open }),
            [pair("e", "e"), pair("f", "Vec::new()")]
        );
        assert_eq!(read(text, &Kind::Value { open: open + 1 }), []);
        let in_macro = text.replace("a(", "a![").replace(") }", "] }");
        assert_eq!(read(&in_macro, &Kind::Value { open: open + 1 }).len(), 2);
    }

    #[test]
    fn code_inside_of_other_code_comes_first() {
        let text = "impl a::Store<u8> for Memory<'_> {\n    fn get() {\n        \
                    match kind.of(\n            1,\n        ) {\n            \
                    A => Crate { one| },\n        }\n    }\n}\n";
        let (text, at) = caret(text);
        let names = |around: Vec<Code>| around.into_iter().map(|code| (code.name, code.parts));
        let found: Vec<_> = names(Code::around(&text, at)).collect();
        let expected = [
            ("Crate", "one"),
            ("match kind.of( 1, )", "A"),
            ("impl a::Store<u8> for Memory<'_>", "get"),
        ];
        assert_eq!(
            found,
            expected.map(|(name, part)| (name.to_owned(), vec![part.to_owned()]))
        );
        // What is between the braces of the `match` counts, not what is before.
        let before = Code::around(&text, text.find("kind").unwrap());
        assert_eq!(names(before).count(), 1);
        let long = format!("fn f() {{ match {} {{}} }}", "a".repeat(50));
        let name = &Code::around(&long, long.find("{}").unwrap() + 1)[0].name;
        assert_eq!(*name, format!("match {}…", "a".repeat(34)));
        // Only an `impl` of a trait is known to lack something.
        assert_eq!(Code::around("impl Crate { }", 13), []);
        assert_eq!(Code::around("trait Store { }", 14), []);
    }

    #[test]
    fn an_arm_goes_behind_the_last_one() {
        let arm = Part {
            value: TODO.into(),
            ..part("Shape::Point", "", "")
        };
        for (before, after) in [
            (
                "match a {|}",
                "match a {\n        Shape::Point => |todo!()|,\n    }",
            ),
            (
                "match a {\n        B => 1|\n    }",
                "match a {\n        B => 1,\n        Shape::Point => |todo!()|,\n    }",
            ),
            (
                "match a {\n        B if |c => {}\n    }",
                "match a {\n        B if c => {}\n        Shape::Point => |todo!()|,\n    }",
            ),
            (
                "match a {\n        B => 1|, // Why.\n\n    }",
                "match a {\n        B => 1, // Why.\n        Shape::Point => |todo!()|,\n    }",
            ),
        ] {
            let main = |code: &str| format!("fn main() {{\n    {code}\n}}");
            assert_eq!(with(&main(before), &arm), main(after));
        }
        let (text, at) = caret("fn f() { match a { B if  c => 1, D { e } => {} | } }");
        let found = innermost(&text, at).unwrap();
        assert_eq!(found.parts, ["B if c", "D { e }"]);
        assert_eq!(found.title(&arm), "Shape::Point");
        assert_eq!(
            read(&text, &found.kind),
            [pair("B if c", "1"), pair("D { e }", "{}")]
        );
    }

    #[test]
    fn an_item_goes_behind_the_last_one_after_an_empty_line() {
        let text = "mod a {\n    impl Store for Memory {\n        type Key = u8;\n\n        \
                    #[inline]\n        fn get(\n            &self,\n        ) -> u8 {\n            \
                    todo!()\n        }\n\n        const N: usize;\n        type Item<'a>\n        \
                    where\n            Self: 'a;\n        fn put(&self);\n    }\n}\n";
        let kind = Code::around(text, text.find("type Key").unwrap())[0]
            .kind
            .clone();
        let items = written(text, &kind);
        let get = "fn get(\n    &self,\n) -> u8 {\n    todo!()\n}";
        let found: Vec<_> = (items.iter())
            .map(|item| (&*item.name, &*item.ty, &*item.value))
            .collect();
        assert_eq!(
            found,
            [
                ("Key", "type Key = u8", "type Key = u8;"),
                ("get", "fn get( &self, ) -> u8", get),
                ("N", "const N: usize", "const N: usize = todo!();"),
                (
                    "Item",
                    "type Item<'a>",
                    "type Item<'a> = () where Self: 'a;"
                ),
                ("put", "fn put(&self)", "fn put(&self);"),
            ]
        );
        for (item, before, after) in [
            (
                1,
                "impl A for B {|}",
                "impl A for B {\n    fn get(\n        &self,\n    ) -> u8 {\n        \
                 |todo!()|\n    }\n}",
            ),
            (
                3,
                "impl A for B {\n    fn one() {}| // Why.\n}",
                "impl A for B {\n    fn one() {} // Why.\n\n    \
                 type Item<'a> = |()| where Self: 'a;\n}",
            ),
            (
                4,
                "impl A for B {\n  const C: u8 = 1;|\n}",
                "impl A for B {\n  const C: u8 = 1;\n\n  fn put(&self);|\n}",
            ),
        ] {
            assert_eq!(with(before, &items[item]), after);
        }
        let code = &Code::around("impl A for B {}", 14)[0];
        assert_eq!(code.title(&items[1]), "fn get( &self, ) -> u8");
        assert_eq!(code.title(&part("get", "", "")), "get");
    }
}
