//! What the language server knows about code that the user writes: the fields
//! that a value lacks, the arms of a `match`, or the items of an `impl`, with
//! their documentation and what they can get.

use std::{cell::RefCell, rc::Rc};

use lsp_types::{
    CompletionItem, CompletionItemKind, Documentation, Position,
    request::{
        CodeActionRequest, CodeActionResolveRequest, Completion, Request as _,
        ResolveCompletionItem,
    },
};
use retrowork_language_server::{LanguageServers, RequestError, RequestHandle, text_edits};
use retrowork_platform::{CommandContext, DocumentId, Shell};
use ropey::Rope;
use serde::Deserialize as _;
use serde_json::{Value, json};

use crate::window::code::{self, Code, Kind, Part};

/// The most parts that are listed.
const MAX_PARTS: usize = 40;
/// How the server writes a type that it does not know.
const UNKNOWN: &str = "{unknown}";

/// What a server has to support to know what is missing.
pub(crate) const METHOD: &str = Completion::METHOD;

/// Something that code lacks.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Missing {
    pub(crate) part: Part,
    /// How the server described it, to ask for its documentation.
    sent: Option<Value>,
}

/// Runs with the answers to all requests, or with the first error.
type Then = Box<dyn FnOnce(Result<Vec<Value>, RequestError>, &mut CommandContext<'_>)>;

/// Requests that are of use only together.
struct Round {
    answers: Vec<Option<Value>>,
    then: Option<Then>,
}

/// Sends `requests`, methods with their parameters. The document is filled in
/// for those that name one.
fn send(
    servers: &LanguageServers,
    shell: &Shell,
    document: DocumentId,
    requests: Vec<(&'static str, Value)>,
    then: impl FnOnce(Result<Vec<Value>, RequestError>, &mut CommandContext<'_>) + 'static,
) -> Result<Vec<RequestHandle>, RequestError> {
    let round = Rc::new(RefCell::new(Round {
        answers: vec![None; requests.len()],
        then: Some(Box::new(then)),
    }));
    let mut sent = Vec::new();
    for (index, (method, mut params)) in requests.into_iter().enumerate() {
        let round = Rc::clone(&round);
        let request = servers.probe(
            shell,
            document,
            method,
            |id| {
                if let Some(named) = params.get_mut("textDocument") {
                    *named = json!(id);
                }
                params
            },
            move |answer, cx| answered(&round, index, answer, cx),
        );
        match request {
            Ok(request) => sent.push(request),
            Err(error) => {
                sent.iter().for_each(|request| servers.cancel(request));
                return Err(error);
            }
        }
    }
    Ok(sent)
}

fn answered(
    round: &RefCell<Round>,
    index: usize,
    answer: Result<Value, RequestError>,
    cx: &mut CommandContext<'_>,
) {
    let mut open = round.borrow_mut();
    let answers = match answer {
        Ok(value) => {
            open.answers[index] = Some(value);
            if open.answers.iter().any(Option::is_none) {
                return;
            }
            Ok(open.answers.iter_mut().filter_map(Option::take).collect())
        }
        Err(error) => Err(error),
    };
    let then = open.then.take();
    drop(open);
    if let Some(then) = then {
        then(answers, cx);
    }
}

/// Asks what the code of this `kind` in `text` lacks. [`missing`] reads the
/// answers. Nothing is asked about the definition of a struct.
pub(crate) fn ask(
    servers: &LanguageServers,
    shell: &Shell,
    document: DocumentId,
    (text, kind): (&Rope, &Kind),
    then: impl FnOnce(Result<Vec<Value>, RequestError>, &mut CommandContext<'_>) + 'static,
) -> Result<Vec<RequestHandle>, RequestError> {
    // The action that adds all is offered at the keyword, or in a value.
    let (start, open) = match *kind {
        Kind::Definition { .. } => return Ok(Vec::new()),
        Kind::Value { open } => (open, open),
        Kind::Match { start, open } | Kind::Impl { start, open } => (start, open),
    };
    let encoding = servers.encoding(document);
    let completion = json!({ "textDocument": null, "position": encoding.position(text, open) });
    let position = encoding.position(text, start);
    let action = json!({
        "textDocument": null,
        "range": { "start": position, "end": position },
        "context": { "diagnostics": [], "only": ["quickfix"] },
    });
    let requests = vec![
        (Completion::METHOD, completion),
        (CodeActionRequest::METHOD, action),
    ];
    send(servers, shell, document, requests, then)
}

/// Has the server compute the changes that it left out of the actions among the `answers`
/// to [`ask`]. `then` gets the answers with these. Returns no request if nothing is left
/// out, and the answers are complete.
pub(crate) fn complete(
    servers: &LanguageServers,
    shell: &Shell,
    document: DocumentId,
    (answers, kind): (&[Value], &Kind),
    then: impl FnOnce(Result<Vec<Value>, RequestError>, &mut CommandContext<'_>) + 'static,
) -> Result<Vec<RequestHandle>, RequestError> {
    let actions = answers.get(1).and_then(Value::as_array);
    let requests: Vec<_> = (actions.into_iter().flatten())
        .filter(|action| {
            action["title"]
                .as_str()
                .is_some_and(|title| adds_all(title, kind))
        })
        .filter(|action| action.get("edit").is_none())
        .map(|action| (CodeActionResolveRequest::METHOD, action.clone()))
        .collect();
    if requests.is_empty() {
        return Ok(Vec::new());
    }
    let completions = answers[0].clone();
    send(servers, shell, document, requests, move |actions, cx| {
        let answers = actions.map(|actions| vec![completions, Value::Array(actions)]);
        then(answers, cx);
    })
}

/// What `code` lacks by the answers to [`ask`], in the order of the server.
/// `offset` finds the byte of a position in `text`.
pub(crate) fn missing(
    answers: Vec<Value>,
    (text, code): (&str, &Code),
    offset: impl Fn(Position) -> Option<usize>,
) -> Vec<Missing> {
    let mut answers = answers.into_iter();
    let (completions, actions) = (answers.next(), answers.next());
    let items = match completions {
        Some(Value::Object(mut list)) => list.remove("items"),
        items => items,
    };
    let items = items.and_then(|items| serde_json::from_value::<Vec<Value>>(items).ok());
    let items = items.unwrap_or_default();
    let filled = filled(actions, text, &code.kind, offset);
    let mut missing: Vec<_> = if let Kind::Value { .. } = code.kind {
        fields(items, &filled)
    } else {
        (filled.into_iter())
            .filter(|part| !code.has(&part.name))
            .map(|part| {
                let label = |item: &&Value| item["label"].as_str().unwrap_or_default().to_owned();
                let is_it = |item: &&Value| is_about(&label(item), &part.name, &code.kind);
                let sent = items.iter().find(is_it).cloned();
                Missing { part, sent }
            })
            .collect()
    };
    missing.truncate(MAX_PARTS);
    missing
}

/// The fields among the completions in a value. They get what the server has
/// `filled` in for them.
fn fields(items: Vec<Value>, filled: &[Part]) -> Vec<Missing> {
    let place = |name: &str| filled.iter().position(|part| part.name == name);
    let listed = |sent: Value| {
        let item = CompletionItem::deserialize(&sent).ok()?;
        let described = item.label_details.and_then(|details| details.description);
        let ty = item.detail.or(described).filter(|ty| ty != UNKNOWN);
        let part = Part {
            value: place(&item.label).map_or_else(String::new, |place| filled[place].value.clone()),
            name: item.label,
            ty: ty.unwrap_or_default(),
            ..Part::default()
        };
        let sent = Some(sent);
        (item.kind == Some(CompletionItemKind::FIELD)).then_some(Missing { part, sent })
    };
    let mut fields: Vec<_> = items.into_iter().filter_map(listed).collect();
    fields.sort_by_key(|missing| place(&missing.part.name).unwrap_or(usize::MAX));
    fields
}

/// Whether the completion with this `label` is for the arm or the item `name`.
/// Labels are such as `Shape::Circle {…}`, `fn get(..)` or `type Item =`.
fn is_about(label: &str, name: &str, kind: &Kind) -> bool {
    let head = |text: &str, ends: &[char]| {
        let head = text.split(ends).next().unwrap_or_default();
        head.trim().to_owned()
    };
    if let Kind::Impl { .. } = kind {
        let label = head(label, &['(', '<', ':', '=']);
        (label.split_once(' ')).is_some_and(|(word, named)| {
            matches!(word, "fn" | "type" | "const") && named.trim() == name
        })
    } else {
        head(label, &['(', '{']) == head(name, &['(', '{'])
    }
}

/// Whether the action with this `title` adds all that code of this `kind` lacks.
fn adds_all(title: &str, kind: &Kind) -> bool {
    match kind {
        Kind::Definition { .. } => false,
        Kind::Value { .. } => title == "Fill struct fields",
        // The title can tell how many there are, or which one it is.
        Kind::Match { .. } => {
            // One arm can be the one that catches all others.
            let is_one = title.starts_with("Add missing ") && title.contains(" match arm `");
            title.ends_with(" match arms") || is_one
        }
        Kind::Impl { .. } => title == "Implement missing members",
    }
}

/// The parts of the code of this `kind` after the action that adds all missing
/// ones.
fn filled(
    actions: Option<Value>,
    text: &str,
    kind: &Kind,
    offset: impl Fn(Position) -> Option<usize>,
) -> Vec<Part> {
    let parts = |action: &Value| {
        let edit = adds_all(action["title"].as_str()?, kind).then(|| &action["edit"])?;
        let edits = (edit["documentChanges"][0].get("edits"))
            .or_else(|| edit["changes"].as_object()?.values().next())?;
        let mut edits = text_edits(edits.clone()).ok()?;
        edits.sort_by_key(|edit| edit.range.start);
        let mut text = text.to_owned();
        for edit in edits.iter().rev() {
            let range = offset(edit.range.start)?..offset(edit.range.end)?;
            text.replace_range(range, &edit.new_text);
        }
        Some(code::written(&text, kind))
    };
    let actions = actions.as_ref().and_then(Value::as_array);
    // The code can be inside of other code, which has such an action, too.
    (actions.into_iter().flatten().filter_map(parts))
        .max_by_key(Vec::len)
        .unwrap_or_default()
}

/// Asks for the documentation of `missing`. [`document`] reads the answers.
pub(crate) fn describe(
    servers: &LanguageServers,
    shell: &Shell,
    document: DocumentId,
    missing: &[Missing],
    then: impl FnOnce(Result<Vec<Value>, RequestError>, &mut CommandContext<'_>) + 'static,
) -> Result<Vec<RequestHandle>, RequestError> {
    let requests = (missing.iter())
        .filter_map(|missing| Some((ResolveCompletionItem::METHOD, missing.sent.clone()?)))
        .collect();
    send(servers, shell, document, requests, then)
}

/// Whether [`describe`] has something to ask.
pub(crate) fn is_described(missing: &[Missing]) -> bool {
    missing.iter().any(|missing| missing.sent.is_some())
}

/// Takes over the documentation in the answers to [`describe`], as Markdown.
pub(crate) fn document(missing: &mut [Missing], answers: Vec<Value>) {
    let asked = missing.iter_mut().filter(|missing| missing.sent.is_some());
    for (missing, answer) in asked.zip(answers) {
        let item = CompletionItem::deserialize(answer).ok();
        missing.part.docs = match item.and_then(|item| item.documentation) {
            Some(Documentation::String(text)) => text,
            Some(Documentation::MarkupContent(content)) => content.value,
            None => String::new(),
        };
    }
}
