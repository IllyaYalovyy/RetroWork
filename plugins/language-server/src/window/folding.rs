//! Tells the active source which parts of it belong together, for folding.

use std::{
    cell::RefCell,
    ops::Range,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use lsp_types::{
    FoldingRange, FoldingRangeParams, Position,
    request::{FoldingRangeRequest, Request as _},
};
use retrowork_platform::{
    ActivationContext, DocumentId, DocumentObserver, Shell, document_session::DocumentSession,
};
use ropey::Rope;
use serde_json::{Value, json};

use crate::{
    LanguageServers, RequestError, RequestHandle,
    text::Encoding,
    window::{navigation::active_session, servers::Answered},
};

const METHOD: &str = FoldingRangeRequest::METHOD;
/// How long the text stays as it is before the server is asked.
const REST: Duration = Duration::from_millis(180);
/// The most ranges that are taken for a file. One with more keeps those of its
/// grammar.
const MAX_RANGES: usize = 20_000;

/// Follows the text of the active source.
pub(crate) fn contribute(cx: &mut ActivationContext<'_>, servers: &Rc<LanguageServers>) {
    cx.observe_documents(Rc::new(Folding {
        servers: Rc::clone(servers),
        active: Rc::default(),
    }));
}

/// The text and the state of the server that an answer belongs to.
#[derive(PartialEq, Eq)]
struct Key {
    document: DocumentId,
    path: PathBuf,
    revision: u64,
    /// The analysis, unless the server is still loading. It may know no ranges
    /// until then, and is asked again.
    epoch: Option<(u64, u64)>,
}

enum Step {
    Rest(Instant),
    Asked(RequestHandle),
    Done,
}

struct Active {
    key: Key,
    session: DocumentSession,
    step: Step,
}

struct Folding {
    servers: Rc<LanguageServers>,
    active: Rc<RefCell<Option<Active>>>,
}

impl Folding {
    fn target(&self, shell: &Shell) -> Option<(Key, DocumentSession)> {
        let (document, session) = active_session(shell).ok()?;
        self.servers.check(document, METHOD).ok()?;
        let key = Key {
            document,
            path: session.path(),
            revision: session.revision(),
            epoch: self.servers.analysis_epoch(document, METHOD).ok(),
        };
        Some((key, session))
    }

    fn ask(&self, document: DocumentId, shell: &Shell) -> Result<RequestHandle, RequestError> {
        let encoding = self.servers.encoding(document);
        let reply = Rc::downgrade(&self.active);
        self.servers.probe_synced(
            shell,
            document,
            METHOD,
            |text_document| {
                json!(FoldingRangeParams {
                    text_document,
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
                    Ok(Answered { value, .. }) => {
                        if let Some(ranges) = decode(value, &active.session.text(), encoding) {
                            (active.session).set_folding_ranges(active.key.revision, ranges);
                        }
                        Step::Done
                    }
                    Err(RequestError::Outdated | RequestError::Loading(_)) => {
                        Step::Rest(Instant::now() + REST)
                    }
                    Err(_) => Step::Done,
                };
            },
        )
    }
}

impl DocumentObserver for Folding {
    fn documents_changed(&self, shell: &Shell) {
        let target = self.target(shell);
        let mut slot = self.active.borrow_mut();
        if slot.as_ref().map(|active| &active.key) != target.as_ref().map(|(key, _)| key) {
            if let Some(old) = slot.take()
                && let Step::Asked(request) = &old.step
            {
                self.servers.cancel(request);
            }
            *slot = target.map(|(key, session)| Active {
                step: if session.folding_ranges().is_some() {
                    Step::Done
                } else {
                    Step::Rest(Instant::now() + REST)
                },
                key,
                session,
            });
        }
        let Some(active) = slot.as_mut() else { return };
        let Step::Rest(until) = active.step else {
            return;
        };
        let document = active.key.document;
        if Instant::now() < until {
            self.servers.wake_observers_at(document, until);
            return;
        }
        active.step = match self.ask(document, shell) {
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

/// The ranges that a server names, or `None` if it does not know them. One without
/// columns goes from the start of its first line to the end of its last one.
fn decode(value: Value, text: &Rope, encoding: Encoding) -> Option<Vec<Range<usize>>> {
    let ranges = serde_json::from_value::<Option<Vec<FoldingRange>>>(value).ok()??;
    let place = |line, column| encoding.offset(text, Position::new(line, column));
    (ranges.len() <= MAX_RANGES).then(|| {
        (ranges.iter())
            .filter_map(|range| {
                let start = place(range.start_line, range.start_character.unwrap_or(0))?;
                let end = place(range.end_line, range.end_character.unwrap_or(u32::MAX))?;
                (start < end).then_some(start..end)
            })
            .collect()
    })
}
