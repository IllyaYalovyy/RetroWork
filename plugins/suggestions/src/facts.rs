//! What the language server knows about a value of a struct that the user
//! writes: the fields that it lacks, with their types, their documentation and
//! what they can get.

use std::{cell::RefCell, rc::Rc};

use lsp_types::{
    CompletionItem, CompletionItemKind, Documentation, Position, TextEdit,
    request::{CodeActionRequest, Completion, Request as _, ResolveCompletionItem},
};
use retrowork_language_server::{LanguageServers, RequestError, RequestHandle};
use retrowork_platform::{CommandContext, DocumentId, Shell};
use ropey::Rope;
use serde::Deserialize as _;
use serde_json::{Value, json};

use crate::code::{self, Field};

/// The title of the action that adds all missing fields.
const FILL: &str = "Fill struct fields";
/// The most fields that are listed.
const MAX_FIELDS: usize = 40;
/// How the server writes a type that it does not know.
const UNKNOWN: &str = "{unknown}";

/// What a server has to support to know the fields.
pub(crate) const METHOD: &str = Completion::METHOD;

/// A field that a value lacks.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Missing {
    pub(crate) field: Field,
    /// How the server described it, to ask for its documentation.
    sent: Value,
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

/// Asks what the value lacks that opens before the byte `open` of `text`.
/// [`missing`] reads the answers.
pub(crate) fn ask(
    servers: &LanguageServers,
    shell: &Shell,
    document: DocumentId,
    (text, open): (&Rope, usize),
    then: impl FnOnce(Result<Vec<Value>, RequestError>, &mut CommandContext<'_>) + 'static,
) -> Result<Vec<RequestHandle>, RequestError> {
    let position = servers.encoding(document).position(text, open);
    let completion = json!({ "textDocument": null, "position": position });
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

/// The fields in the answers to [`ask`], in the order of the struct. `offset`
/// finds the byte of a position in `text`.
pub(crate) fn missing(
    answers: Vec<Value>,
    (text, open): (&str, usize),
    offset: impl Fn(Position) -> Option<usize>,
) -> Vec<Missing> {
    let mut answers = answers.into_iter();
    let (completions, actions) = (answers.next(), answers.next());
    let items = match completions {
        Some(Value::Object(mut list)) => list.remove("items"),
        items => items,
    };
    let values = filled(actions, text, open, offset);
    let place = |field: &Field| values.iter().position(|(name, _)| *name == field.name);
    let listed = |sent: Value| {
        let item = CompletionItem::deserialize(&sent).ok()?;
        let described = item.label_details.and_then(|details| details.description);
        let ty = item.detail.or(described).filter(|ty| ty != UNKNOWN);
        let mut field = Field {
            name: item.label,
            ty: ty.unwrap_or_default(),
            ..Field::default()
        };
        if let Some(place) = place(&field) {
            field.value = values[place].1.clone();
        }
        (item.kind == Some(CompletionItemKind::FIELD)).then_some(Missing { field, sent })
    };
    let items = items.and_then(|items| serde_json::from_value::<Vec<Value>>(items).ok());
    let mut missing: Vec<_> = items.into_iter().flatten().filter_map(listed).collect();
    missing.sort_by_key(|missing| place(&missing.field).unwrap_or(usize::MAX));
    missing.truncate(MAX_FIELDS);
    missing
}

/// What each field gets from the action that adds all missing ones.
fn filled(
    actions: Option<Value>,
    text: &str,
    open: usize,
    offset: impl Fn(Position) -> Option<usize>,
) -> Vec<(String, String)> {
    let values = |action: &Value| {
        let edit = (action["title"] == FILL).then(|| &action["edit"])?;
        let edits = (edit["documentChanges"][0].get("edits"))
            .or_else(|| edit["changes"].as_object()?.values().next())?;
        let mut edits: Vec<TextEdit> = serde_json::from_value(edits.clone()).ok()?;
        edits.sort_by_key(|edit| edit.range.start);
        let mut text = text.to_owned();
        for edit in edits.iter().rev() {
            let range = offset(edit.range.start)?..offset(edit.range.end)?;
            text.replace_range(range, &edit.new_text);
        }
        code::values(&text, open)
    };
    let actions = actions.as_ref().and_then(Value::as_array);
    // The value can be inside of another one, which has such an action, too.
    (actions.into_iter().flatten().filter_map(values))
        .max_by_key(Vec::len)
        .unwrap_or_default()
}

/// Asks for the documentation of `missing`. [`docs`] reads each answer.
pub(crate) fn describe(
    servers: &LanguageServers,
    shell: &Shell,
    document: DocumentId,
    missing: &[Missing],
    then: impl FnOnce(Result<Vec<Value>, RequestError>, &mut CommandContext<'_>) + 'static,
) -> Result<Vec<RequestHandle>, RequestError> {
    let requests = (missing.iter())
        .map(|missing| (ResolveCompletionItem::METHOD, missing.sent.clone()))
        .collect();
    send(servers, shell, document, requests, then)
}

/// The documentation in the answer about a field, as Markdown.
pub(crate) fn docs(answer: Value) -> String {
    let item = CompletionItem::deserialize(answer).ok();
    match item.and_then(|item| item.documentation) {
        Some(Documentation::String(text)) => text,
        Some(Documentation::MarkupContent(content)) => content.value,
        None => String::new(),
    }
}
