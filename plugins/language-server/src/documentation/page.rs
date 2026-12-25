//! Turns a server's answers about a place into formatted text.

use std::fmt::Write as _;

use lsp_types::{
    Documentation, HoverContents, Location, LocationLink, MarkedString, MarkupContent, MarkupKind,
    ParameterLabel, Position, Range, SignatureHelp, SignatureInformation, Uri,
};
use serde::Deserialize;
use serde_json::Value;

/// What a server says about a place.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Page {
    /// The module or type the item belongs to. Empty if the server names none.
    pub(super) owner: String,
    /// The signatures and the documentation, as Markdown.
    pub(super) text: String,
    /// The word the documentation is about.
    pub(super) word: Option<Range>,
}

/// An answer to `textDocument/hover`.
#[derive(Deserialize)]
struct Hover {
    contents: HoverContents,
    range: Option<Range>,
    /// rust-analyzer's offers beside the text.
    #[serde(default)]
    actions: Vec<Offers>,
}

/// A group of commands rust-analyzer offers for an item.
#[derive(Deserialize)]
struct Offers {
    commands: Vec<Offer>,
}

#[derive(Deserialize)]
struct Offer {
    title: String,
    command: String,
    #[serde(default)]
    arguments: Vec<Value>,
}

/// The offer to go to a type that the item mentions.
pub(crate) const GO_TO: &str = "rust-analyzer.gotoLocation";

impl Offer {
    /// A link to the place this offer goes to; `None` if it does something else.
    fn link(self) -> Option<String> {
        if self.command != GO_TO {
            return None;
        }
        let place = self.arguments.into_iter().next()?;
        let (file, start) = match serde_json::from_value::<LocationLink>(place.clone()) {
            Ok(link) => (link.target_uri, link.target_selection_range.start),
            Err(_) => {
                let location: Location = serde_json::from_value(place).ok()?;
                (location.uri, location.range.start)
            }
        };
        Some(place_link(&self.title, &file, start))
    }
}

/// A Markdown link named `title` to a place in a file.
fn place_link(title: &str, file: &Uri, start: Position) -> String {
    let (line, character) = (start.line, start.character);
    format!("[`{title}`](<{}#{line}:{character}>)", file.as_str())
}

/// The place in its file that the fragment of a link made by [`place_link`] names.
pub(super) fn linked_position(fragment: &str) -> Option<Position> {
    let (line, character) = fragment.split_once(':')?;
    Some(Position::new(line.parse().ok()?, character.parse().ok()?))
}

/// The page for the answers about a place, with code in `language`. `None` if
/// neither says anything.
pub(super) fn page(hover: Value, signature: Value, language: &str) -> Result<Option<Page>, String> {
    let hover: Option<Hover> = read(hover)?;
    let help: Option<SignatureHelp> = read(signature)?;
    let mut page = Page::default();
    let mut said = String::new();
    if let Some(hover) = hover {
        let links: Vec<_> = (hover.actions.into_iter())
            .flat_map(|offers| offers.commands)
            .filter_map(Offer::link)
            .collect();
        let text = contents(hover.contents);
        let (owner, text) = split_owner(&text);
        owner.clone_into(&mut page.owner);
        page.word = hover.range;
        said = with_links(text, &links);
    }
    if let Some(call) = help.and_then(|help| call(help, said.is_empty(), language)) {
        page.text = call;
        if !said.is_empty() {
            page.text.push_str("\n\n---\n\n");
        }
    }
    page.text.push_str(&said);
    Ok((!page.text.trim().is_empty()).then_some(page))
}

/// Reads `value` as a `T`; `null` means nothing.
fn read<T: serde::de::DeserializeOwned>(value: Value) -> Result<Option<T>, String> {
    serde_json::from_value(value)
        .map_err(|error| format!("The language server sent an invalid answer ({error})"))
}

fn contents(contents: HoverContents) -> String {
    let marked = |marked: MarkedString| match marked {
        MarkedString::String(text) => text,
        MarkedString::LanguageString(code) => fenced(&code.value, &code.language),
    };
    match contents {
        HoverContents::Scalar(text) => marked(text),
        HoverContents::Array(texts) => {
            let texts: Vec<_> = texts.into_iter().map(marked).collect();
            texts.join("\n\n")
        }
        HoverContents::Markup(text) => markup(text),
    }
}

/// `text` as Markdown.
fn markup(text: MarkupContent) -> String {
    match text.kind {
        MarkupKind::Markdown => text.value,
        MarkupKind::PlainText => retrowork_platform::markdown_text(&text.value),
    }
}

/// `code` as a block of Markdown.
pub(crate) fn fenced(code: &str, language: &str) -> String {
    format!("```{language}\n{code}\n```")
}

/// Splits the module or type an item belongs to from the text about it.
/// rust-analyzer puts it in a block of code of its own above that of the item.
fn split_owner(text: &str) -> (&str, &str) {
    const RUST: &str = "```rust\n";
    let text = text.trim();
    let split = text
        .strip_prefix(RUST)
        .and_then(|rest| rest.split_once("\n```"));
    let Some((owner, rest)) = split else {
        return ("", text);
    };
    let rest = rest.trim_start();
    let is_path = (owner.chars()).all(|letter| letter.is_alphanumeric() || "_:".contains(letter));
    if is_path && rest.starts_with(RUST) {
        (owner, rest)
    } else {
        ("", text)
    }
}

/// `text` with `links` to the types an item mentions, below its declaration:
/// the block of code that `text` starts with.
fn with_links(text: &str, links: &[String]) -> String {
    if links.is_empty() {
        return text.to_owned();
    }
    let links = format!("Go to {}", links.join(" · "));
    let end = (text.strip_prefix("```"))
        .and_then(|rest| rest.find("\n```"))
        .map_or(0, |end| end + 2 * "```".len() + 1);
    let (declaration, rest) = text.split_at(end);
    format!("{declaration}\n\n{links}{rest}")
}

/// The declaration of the function that is called, with the parameter that the
/// caret is at. The documentation of the function follows if `documented`.
fn call(help: SignatureHelp, documented: bool, language: &str) -> Option<String> {
    let active = help.active_signature.unwrap_or(0) as usize;
    let mut signatures = help.signatures;
    if active >= signatures.len() {
        return None;
    }
    let SignatureInformation {
        label,
        documentation,
        parameters,
        active_parameter,
    } = signatures.swap_remove(active);
    let mut text = fenced(&label, language);
    let parameters = parameters.unwrap_or_default();
    let position = active_parameter.or(help.active_parameter).unwrap_or(0) as usize;
    if let Some(parameter) = parameters.get(position)
        && let ParameterLabel::Simple(name) = &parameter.label
    {
        let count = parameters.len();
        let _ = write!(text, "\n\n**`{name}`** · {} of {count}", position + 1);
        if let Some(about) = parameter.documentation.clone().map(document) {
            let _ = write!(text, "\n\n{about}");
        }
    }
    if let Some(about) = documentation.filter(|_| documented).map(document) {
        let _ = write!(text, "\n\n---\n\n{about}");
    }
    Some(text)
}

/// The name of the function, type or variant that the answer about a call is
/// about. A closure has none.
pub(super) fn called(signature: &Value) -> Option<&str> {
    let active = signature["activeSignature"].as_u64().unwrap_or(0) as usize;
    let label = signature["signatures"][active]["label"].as_str()?;
    let name = label.split(['(', '<']).next()?.rsplit([' ', ':']).next()?;
    (!name.is_empty()).then_some(name)
}

/// What a server says about an item, as Markdown.
pub(crate) fn document(documentation: Documentation) -> String {
    match documentation {
        Documentation::String(text) => retrowork_platform::markdown_text(&text),
        Documentation::MarkupContent(text) => markup(text),
    }
}

/// An item that a page of generated Rust documentation describes.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Item {
    /// The path of the item, or of the type it belongs to: `core::option::Option`.
    pub(super) path: String,
    /// The method, field or variant of that type: `map_or`.
    pub(super) member: Option<String>,
}

impl Item {
    /// The item that the web page at `address` describes, for example
    /// `https://docs.rs/app/1.0.0/app/shapes/struct.Circle.html#method.area`.
    pub(super) fn on_page(address: &url::Url) -> Option<Self> {
        let mut segments: Vec<_> = address.path_segments()?.collect();
        // The crate and its version, or the channel of the standard library.
        let skipped = match address.host_str()? {
            "docs.rs" => 2,
            "doc.rust-lang.org" => 1,
            _ => return None,
        };
        let page = segments.pop()?;
        let mut path: Vec<_> = segments.into_iter().skip(skipped).collect();
        if path.is_empty() {
            return None;
        }
        if page != "index.html" {
            let (_kind, name) = page.strip_suffix(".html")?.split_once('.')?;
            path.push(name);
        }
        let member = (address.fragment())
            .and_then(|fragment| fragment.split_once('.'))
            .filter(|(kind, _)| {
                matches!(
                    *kind,
                    "method" | "tymethod" | "variant" | "structfield" | "associatedconstant"
                )
            })
            .map(|(_, name)| name.to_owned());
        Some(Self {
            path: path.join("::"),
            member,
        })
    }

    /// The name to search for: the member, or else the item itself.
    pub(super) fn name(&self) -> &str {
        self.member.as_deref().unwrap_or_else(|| self.owner())
    }

    /// The last name of the path.
    pub(super) fn owner(&self) -> &str {
        (self.path.rsplit("::").next()).unwrap_or(&self.path)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn text(hover: Value, signature: Value) -> Page {
        page(hover, signature, "rs").unwrap().unwrap()
    }

    #[test]
    fn a_hover_names_the_owner_and_links_to_the_types_it_mentions() {
        let shown = text(
            json!({
                "contents": {"kind": "markdown", "value":
                    "\n```rust\napp::shapes\n```\n\n```rust\nfn area(shape: &Circle) -> f64\n```\n\n---\n\nThe area."},
                "range": {"start": {"line": 1, "character": 3}, "end": {"line": 1, "character": 7}},
                "actions": [{"title": "Go to ", "commands": [
                    {"title": "Circle", "command": GO_TO, "arguments": [{
                        "targetUri": "file:///app/src/shapes.rs",
                        "targetRange": {"start": {"line": 4, "character": 0}, "end": {"line": 9, "character": 1}},
                        "targetSelectionRange": {"start": {"line": 5, "character": 11}, "end": {"line": 5, "character": 17}},
                    }]},
                    {"title": "Run", "command": "rust-analyzer.runSingle"},
                ]}],
            }),
            Value::Null,
        );
        assert_eq!(shown.owner, "app::shapes");
        assert_eq!(
            shown.text,
            "```rust\nfn area(shape: &Circle) -> f64\n```\n\n\
             Go to [`Circle`](<file:///app/src/shapes.rs#5:11>)\n\n---\n\nThe area."
        );
        assert_eq!(shown.word.unwrap().end, Position::new(1, 7));
        assert_eq!(linked_position("5:11"), Some(Position::new(5, 11)));
    }

    #[test]
    fn a_call_shows_the_parameter_at_the_caret_and_its_documentation_once() {
        let call = json!({
            "signatures": [
                {"label": "fn other()"},
                {"label": "fn area(width: u32, height: u32) -> u32",
                 "documentation": {"kind": "markdown", "value": "Multiplies *both*."},
                 "parameters": [{"label": "width: u32"}, {"label": "height: u32"}],
                 "activeParameter": 1},
            ],
            "activeSignature": 1,
        });
        assert_eq!(
            text(Value::Null, call.clone()).text,
            "```rs\nfn area(width: u32, height: u32) -> u32\n```\n\n\
             **`height: u32`** · 2 of 2\n\n---\n\nMultiplies *both*."
        );
        // On an argument, what the argument is follows instead.
        let hover = json!({"contents": {"kind": "plaintext", "value": "let size: u32 * 2"}});
        assert_eq!(
            text(hover, call).text,
            "```rs\nfn area(width: u32, height: u32) -> u32\n```\n\n\
             **`height: u32`** · 2 of 2\n\n---\n\nlet size\\: u32 \\* 2"
        );
        assert_eq!(page(Value::Null, Value::Null, "rs"), Ok(None));
        assert!(page(json!(7), Value::Null, "rs").is_err());
    }

    #[test]
    fn a_call_is_known_by_the_name_of_what_is_called() {
        for (label, name) in [
            ("fn total_area(shapes: &[Shape]) -> f64", Some("total_area")),
            ("pub fn new<T>(x: T) -> Box<T>", Some("new")),
            ("enum Shape::Circle(f64)", Some("Circle")),
            ("(i32) -> i32", None),
        ] {
            let answer = json!({ "signatures": [{ "label": label }] });
            assert_eq!(called(&answer), name, "{label}");
        }
        assert_eq!(called(&Value::Null), None);
    }

    #[test]
    fn pages_of_generated_documentation_name_their_item() {
        let item = |address: &str| {
            let item = Item::on_page(&address.parse().unwrap())?;
            Some((item.path, item.member))
        };
        let named = |path: &str, member: Option<&str>| Some((path.into(), member.map(Into::into)));
        assert_eq!(
            item("https://docs.rs/app/0.1.0/app/shapes/struct.Circle.html"),
            named("app::shapes::Circle", None)
        );
        assert_eq!(
            item("https://doc.rust-lang.org/stable/core/option/enum.Option.html#variant.None"),
            named("core::option::Option", Some("None"))
        );
        assert_eq!(
            item("https://docs.rs/app/0.1.0/app/shapes/index.html#examples"),
            named("app::shapes", None)
        );
        for elsewhere in [
            "https://crates.io/keywords/hasher",
            "https://docs.rs/app",
            "https://doc.rust-lang.org/book/ch01-00-getting-started.html",
        ] {
            assert_eq!(item(elsewhere), None, "{elsewhere}");
        }
    }
}
