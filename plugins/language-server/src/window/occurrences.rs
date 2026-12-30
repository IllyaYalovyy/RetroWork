//! Marks where the file mentions the name at the caret, once the caret rests.

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use lsp_types::{
    DocumentHighlight, DocumentHighlightKind, DocumentHighlightParams, TextDocumentPositionParams,
    request::{DocumentHighlightRequest, Request as _},
};
use retrowork_platform::{
    ActivationContext, ActivationError, DocumentObserver, Setting, SettingDefinition, Shell,
    TextPoint,
    document_session::{DocumentSession, Occurrence},
};
use ropey::Rope;
use serde_json::{Value, json};

use crate::{
    LanguageServers, RequestError, RequestHandle,
    text::{self, Encoding},
    window::source::Source,
};

const METHOD: &str = DocumentHighlightRequest::METHOD;
const PURPOSE: &str = "the uses of a name";
/// How long the caret stays in its place before the server is asked.
const REST: Duration = Duration::from_millis(150);
/// How long a server that is not ready is left alone.
const RETRY: Duration = Duration::from_secs(1);
/// The most places that are marked in a file.
const MAX_PLACES: usize = 1_000;

/// Registers the setting and follows the caret of the active source.
pub(crate) fn contribute(
    cx: &mut ActivationContext<'_>,
    servers: &Rc<LanguageServers>,
) -> Result<(), ActivationError> {
    let enabled = cx.setting(SettingDefinition::new(
        "editor.mark-occurrences",
        true,
        "Mark where the file mentions the name at the caret.",
    ))?;
    cx.observe_documents(Rc::new(Occurrences {
        enabled,
        servers: Rc::clone(servers),
        active: Rc::default(),
    }));
    Ok(())
}

enum Step {
    Rest(Instant),
    Asked(RequestHandle),
    Done,
}

/// The place that the marks are for.
struct Active {
    source: Source,
    session: DocumentSession,
    caret: TextPoint,
    step: Step,
}

impl Active {
    /// Whether the marks are right for `caret` in `source` too, because it is at one
    /// of them.
    fn holds_at(&self, source: &Source, caret: TextPoint) -> bool {
        let Some(places) = self
            .session
            .occurrences()
            .filter(|_| self.source == *source)
        else {
            return false;
        };
        let (text, encoding) = (self.session.text(), Encoding::Utf32);
        let caret = encoding.offset(&text, text::position(&text, caret, encoding));
        caret.is_some_and(|caret| {
            let mut ranges = places.iter().map(|place| &place.range);
            ranges.any(|range| range.start <= caret && caret <= range.end)
        })
    }
}

struct Occurrences {
    enabled: Setting<bool>,
    servers: Rc<LanguageServers>,
    active: Rc<RefCell<Option<Active>>>,
}

impl Occurrences {
    /// The active source and its caret, unless lines are selected.
    fn target(&self, shell: &Shell) -> Option<(Source, DocumentSession)> {
        if !self.enabled.get() {
            return None;
        }
        let (source, session) = Source::active(&self.servers, shell, METHOD, PURPOSE).ok()?;
        let rows = session.selected_rows();
        (rows.is_none_or(|rows| rows.len() == 1)).then_some((source, session))
    }

    fn ask(&self, active: &Active, shell: &Shell) -> Result<RequestHandle, RequestError> {
        let document = active.source.document;
        let encoding = self.servers.encoding(document);
        let position = text::position(&active.session.text(), active.caret, encoding);
        let reply = Rc::downgrade(&self.active);
        self.servers.probe(
            shell,
            document,
            METHOD,
            |text_document| {
                json!(DocumentHighlightParams {
                    text_document_position_params: TextDocumentPositionParams {
                        text_document,
                        position,
                    },
                    work_done_progress_params: Default::default(),
                    partial_result_params: Default::default(),
                })
            },
            move |result, _| {
                let Some(active) = reply.upgrade() else {
                    return;
                };
                let mut active = active.borrow_mut();
                // A question that was withdrawn gets no answer.
                let Some(active) = active.as_mut() else {
                    return;
                };
                active.step = match result {
                    Ok(value) => {
                        let places = decode(value, &active.session.text(), encoding);
                        (active.session).set_occurrences(active.source.revision, places);
                        Step::Done
                    }
                    Err(RequestError::Outdated | RequestError::Loading(_)) => {
                        Step::Rest(Instant::now() + RETRY)
                    }
                    Err(_) => Step::Done,
                };
            },
        )
    }
}

impl DocumentObserver for Occurrences {
    fn documents_changed(&self, shell: &Shell) {
        let target = self.target(shell);
        let mut slot = self.active.borrow_mut();
        let is_same = match (&*slot, &target) {
            (Some(active), Some((source, session))) => {
                active.source == *source && active.caret == session.cursor()
            }
            (active, target) => active.is_none() && target.is_none(),
        };
        if !is_same {
            let old = slot.take();
            let holds = (old.as_ref().zip(target.as_ref()))
                .is_some_and(|(old, (source, session))| old.holds_at(source, session.cursor()));
            if let Some(old) = old {
                if let Step::Asked(request) = &old.step {
                    self.servers.cancel(request);
                }
                if !holds {
                    (old.session).set_occurrences(old.source.revision, Vec::new());
                }
            }
            *slot = target.map(|(source, session)| Active {
                source,
                caret: session.cursor(),
                session,
                step: if holds {
                    Step::Done
                } else {
                    Step::Rest(Instant::now() + REST)
                },
            });
        }
        let Some(active) = slot.as_mut() else { return };
        let Step::Rest(until) = active.step else {
            return;
        };
        let document = active.source.document;
        if Instant::now() < until {
            self.servers.wake_observers_at(document, until);
            return;
        }
        active.step = match self.ask(active, shell) {
            Ok(request) => Step::Asked(request),
            Err(RequestError::Busy(_)) => {
                let later = Instant::now() + REST;
                self.servers.wake_observers_at(document, later);
                Step::Rest(later)
            }
            Err(_) => Step::Done,
        };
    }
}

/// The places that a server names, in the order of the text.
fn decode(value: Value, text: &Rope, encoding: Encoding) -> Vec<Occurrence> {
    let places = serde_json::from_value::<Option<Vec<DocumentHighlight>>>(value);
    let places = places.ok().flatten().unwrap_or_default().into_iter();
    let mut places: Vec<_> = (places.take(MAX_PLACES))
        .filter_map(|place| {
            let start = encoding.offset(text, place.range.start)?;
            let end = encoding.offset(text, place.range.end)?;
            (start < end).then(|| Occurrence {
                range: start..end,
                writes: place.kind == Some(DocumentHighlightKind::WRITE),
            })
        })
        .collect();
    places.sort_by_key(|place| place.range.start);
    places
}
