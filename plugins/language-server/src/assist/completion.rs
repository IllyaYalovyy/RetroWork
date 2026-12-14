//! Explicit completion keeps the editor in control of typing. A list owns
//! its request baseline until it is dismissed, refreshed, or accepted.

use std::{cmp::Reverse, ops::Range as Bytes};

use lsp_types::{
    CompletionContext, CompletionItem, CompletionParams, CompletionTextEdit, CompletionTriggerKind,
    Range, TextDocumentPositionParams, TextEdit, request::ResolveCompletionItem,
};
use nucleo::{
    Config, Matcher, Utf32Str,
    pattern::{Atom, AtomKind, CaseMatching, Normalization},
};
use retrowork_platform::{SourceChoiceEvent, SourceChoices};
use ropey::Rope;
use serde::Deserialize;

use super::*;
use crate::edits::FileEdit;

const DISPLAY_LIMIT: usize = 40;

#[derive(Default)]
pub(super) struct CompletionState {
    next: u64,
    pending: Option<RequestHandle>,
    live: Option<Fragment>,
    list: Option<List>,
    incomplete: bool,
}

/// The identifier prefix and its surroundings at a particular caret position.
#[derive(Clone)]
struct Fragment {
    text: Rope,
    bytes: Bytes<usize>,
    prefix: String,
}

impl Fragment {
    fn at(spot: &Spot, session: &DocumentSession) -> Option<Self> {
        let text = session.text();
        let start = text::word_start(&text, spot.point);
        let offset = |point| {
            text::offset(
                &text,
                text::position(&text, point, spot.encoding),
                spot.encoding,
            )
            .ok()
        };
        let bytes = offset(start)?..offset(spot.point)?;
        let prefix = text.slice(bytes.clone()).to_string();
        Some(Self {
            text,
            bytes,
            prefix,
        })
    }

    /// Detects a prefix edit without treating changes elsewhere as typing.
    fn same_surroundings(&self, other: &Self) -> bool {
        self.bytes.start == other.bytes.start
            && self.text.slice(..self.bytes.start) == other.text.slice(..other.bytes.start)
            && self.text.slice(self.bytes.end..) == other.text.slice(other.bytes.end..)
    }

    fn covers(&self, live: &Self) -> bool {
        live.prefix.starts_with(&self.prefix) && self.same_surroundings(live)
    }

    fn rebase(
        &self,
        live: &Self,
        edit: &mut TextEdit,
        encoding: Encoding,
        primary: bool,
    ) -> Result<(), String> {
        let offset = |position| {
            text::offset(&self.text, position, encoding)
                .ok()
                .filter(|&byte| text::position_at(&self.text, byte, encoding) == position)
                .ok_or("the server sent an invalid completion range")
        };
        let start = offset(edit.range.start)?;
        let end = offset(edit.range.end)?;
        let caret = self.bytes.end;
        if end < start || (primary && !(start..=end).contains(&caret)) {
            return Err("the server sent an invalid completion range".into());
        }
        let added = live.bytes.end - caret;
        if !primary && start < caret && caret < end && added != 0 {
            return Err("a completion edit overlaps the typed prefix".into());
        }
        // The primary edit consumes newly typed text. An additional edit
        // starting at the old caret follows that text.
        let shifted_start = start + if !primary && start >= caret { added } else { 0 };
        let shifted_end = end + if primary || start >= caret { added } else { 0 };
        edit.range = Range::new(
            text::position_at(&live.text, shifted_start, encoding),
            text::position_at(&live.text, shifted_end, encoding),
        );
        Ok(())
    }
}

struct Candidate {
    item: CompletionItem,
    raw: Value,
}

impl Candidate {
    fn label(&self) -> String {
        match self.item.detail.as_deref() {
            Some(detail) => format!("{}  {detail}", self.item.label),
            None => self.item.label.clone(),
        }
    }

    fn edit(&self, list: &List, live: &Fragment) -> Result<Choice, String> {
        let encoding = list.asked.spot.encoding;
        let baseline = &list.fragment;
        let mut primary = match &self.item.text_edit {
            Some(CompletionTextEdit::Edit(edit)) => edit.clone(),
            Some(CompletionTextEdit::InsertAndReplace(edit)) => TextEdit {
                range: edit.replace,
                new_text: edit.new_text.clone(),
            },
            None => TextEdit {
                range: Range::new(
                    text::position_at(&baseline.text, baseline.bytes.start, encoding),
                    text::position_at(&baseline.text, baseline.bytes.end, encoding),
                ),
                new_text: self
                    .item
                    .insert_text
                    .clone()
                    .unwrap_or_else(|| self.item.label.clone()),
            },
        };
        baseline.rebase(live, &mut primary, encoding, true)?;
        let mut edits = vec![primary];
        for mut edit in self.item.additional_text_edits.iter().flatten().cloned() {
            baseline.rebase(live, &mut edit, encoding, false)?;
            edits.push(edit);
        }
        Ok(Choice {
            label: self.item.label.clone(),
            detail: String::new(),
            files: vec![Operation::Edit(FileEdit {
                path: list.asked.spot.path.clone(),
                version: None,
                edits,
                cursor_after: Some(0),
            })],
            ambiguous: false,
        })
    }
}

struct List {
    asked: Asked,
    fragment: Fragment,
    items: Vec<Candidate>,
    visible: Vec<usize>,
}

impl List {
    fn read(asked: Asked, fragment: Fragment, value: Value) -> Result<(Self, bool), String> {
        let (items, incomplete) = match value {
            Value::Null => (Vec::new(), false),
            Value::Array(items) => (items, false),
            Value::Object(mut list) => {
                let Some(Value::Array(items)) = list.remove("items") else {
                    return Err("the server sent a completion list without items".into());
                };
                (
                    items,
                    list.get("isIncomplete")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                )
            }
            _ => return Err("the server sent an invalid completion list".into()),
        };
        let items = items
            .into_iter()
            .map(|raw| CompletionItem::deserialize(&raw).map(|item| Candidate { item, raw }))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("the server sent an invalid completion ({error})"))?;
        Ok((
            Self {
                asked,
                fragment,
                items,
                visible: Vec::new(),
            },
            incomplete,
        ))
    }

    fn filter(&mut self, prefix: &str) -> Option<usize> {
        let atom = Atom::new(
            prefix,
            CaseMatching::Smart,
            Normalization::Smart,
            AtomKind::Fuzzy,
            false,
        );
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut buffer = Vec::new();
        let mut matches: Vec<_> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                let item = &entry.item;
                let filter = item.filter_text.as_deref().unwrap_or(&item.label);
                let score = atom.score(Utf32Str::new(filter, &mut buffer), &mut matcher)?;
                // Compare match shapes before using the server's context ranking.
                // Small fuzzy-score differences between prefixes often come from length.
                let shape = if filter == prefix {
                    2
                } else {
                    u8::from(filter.starts_with(prefix))
                };
                let sort = item.sort_text.as_deref().unwrap_or(&item.label);
                Some((Reverse(shape), sort, Reverse(score), index))
            })
            .collect();
        matches.sort_unstable();
        self.visible = matches
            .into_iter()
            .take(DISPLAY_LIMIT)
            .map(|(_, _, _, index)| index)
            .collect();
        self.visible
            .iter()
            .position(|&index| self.items[index].item.preselect == Some(true))
            .or_else(|| (!self.visible.is_empty()).then_some(0))
    }
}

impl Assist {
    pub(super) fn dismiss_completion(&self, shell: &mut Shell) {
        self.cancel_completion();
        if shell
            .source_choices()
            .is_some_and(|list| list.owner.as_str() == VIEW_ASSIST)
        {
            shell.set_source_choices(None);
        }
    }

    pub(super) fn cancel_completion(&self) {
        let mut state = self.completion.borrow_mut();
        if let Some(handle) = state.pending.take() {
            self.servers.cancel(&handle);
        }
        state.live = None;
        state.list = None;
        state.incomplete = false;
    }

    pub(super) fn start_completion(
        self: &Rc<Self>,
        spot: Spot,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.withdraw();
        self.ask_completion(spot, CompletionTriggerKind::INVOKED, cx)?;
        cx.shell.request_focus(FocusTarget::DocumentEditor);
        Ok(())
    }

    fn ask_completion(
        self: &Rc<Self>,
        spot: Spot,
        trigger_kind: CompletionTriggerKind,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let action = Action::Complete;
        self.dismiss_completion(cx.shell);
        let (asked, session) = self.capture(action, spot, DiskSnapshot::default(), cx.shell)?;
        let spot = &asked.spot;
        let Some(fragment) = Fragment::at(spot, &session) else {
            return Ok(());
        };
        let document = spot.document;
        let position = text::position(&fragment.text, spot.point, spot.encoding);
        let this = Rc::clone(self);
        let target = spot.clone();
        let status = format!("Complete: asking about `{}`…", fragment.prefix);
        let id = self.publish(spot, &fragment, Vec::new(), None, cx.shell);
        let handle = self.servers.request_synced(
            cx.shell,
            document,
            Completion::METHOD,
            |text_document| {
                serde_json::to_value(CompletionParams {
                    text_document_position: TextDocumentPositionParams {
                        text_document,
                        position,
                    },
                    context: Some(CompletionContext {
                        trigger_kind,
                        trigger_character: None,
                    }),
                    work_done_progress_params: Default::default(),
                    partial_result_params: Default::default(),
                })
                .expect("completion parameters serialize")
            },
            move |result, cx| {
                if !Self::current(cx.shell, id, &target) {
                    return;
                }
                this.completion.borrow_mut().pending.take();
                match result
                    .map_err(|error| error.to_string())
                    .and_then(|answer| {
                        let (list, incomplete) = List::read(asked, fragment, answer.value)?;
                        if list.items.is_empty()
                            && !incomplete
                            && let Some(name) = answer.loading
                        {
                            return Err(RequestError::Loading(name).to_string());
                        }
                        Ok((list, incomplete))
                    }) {
                    Ok((list, incomplete)) => {
                        let fragment = list.fragment.clone();
                        {
                            let mut state = this.completion.borrow_mut();
                            state.incomplete = incomplete;
                            state.list = Some(list);
                        }
                        this.refilter(&target, &fragment, cx.shell);
                    }
                    Err(error) => {
                        this.dismiss_completion(cx.shell);
                        report(cx.shell, action, &error);
                    }
                }
            },
        );
        match handle {
            Ok(handle) => {
                let mut state = self.completion.borrow_mut();
                state.pending = Some(handle);
                state.incomplete =
                    trigger_kind == CompletionTriggerKind::TRIGGER_FOR_INCOMPLETE_COMPLETIONS;
                cx.shell.set_status(status);
                Ok(())
            }
            Err(error) => {
                self.dismiss_completion(cx.shell);
                Err(CommandError::failed(format!("Complete: {error}")))
            }
        }
    }

    fn publish(
        &self,
        spot: &Spot,
        fragment: &Fragment,
        rows: Vec<String>,
        selected: Option<usize>,
        shell: &mut Shell,
    ) -> u64 {
        let mut state = self.completion.borrow_mut();
        state.next += 1;
        state.live = Some(fragment.clone());
        shell.set_source_choices(Some(SourceChoices {
            applying: false,
            owner: ViewId::literal(VIEW_ASSIST),
            document: spot.document,
            revision: spot.revision,
            point: spot.point,
            selection: spot.selection.clone().filter(|range| !range.is_empty()),
            presentation: state.next,
            rows,
            selected,
        }));
        state.next
    }

    fn current(shell: &Shell, id: u64, spot: &Spot) -> bool {
        shell.source_choices().is_some_and(|list| {
            list.presentation == id
                && list.owner.as_str() == VIEW_ASSIST
                && active_session(shell).is_ok_and(|(document, session)| {
                    list.matches_session(document, &session) && session.path() == spot.path
                })
        })
    }

    fn refilter(&self, spot: &Spot, fragment: &Fragment, shell: &mut Shell) {
        let (rows, selected) = {
            let mut state = self.completion.borrow_mut();
            let list = state.list.as_mut().expect("a list to refilter");
            let selected = list.filter(&fragment.prefix);
            let rows = list
                .visible
                .iter()
                .map(|&index| list.items[index].label())
                .collect::<Vec<_>>();
            (rows, selected)
        };
        shell.set_status(Action::Complete.summary(rows.len(), &fragment.prefix));
        self.publish(spot, fragment, rows, selected, shell);
    }

    fn refresh_completion(
        self: &Rc<Self>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let Some(shown) = cx.shell.source_choices() else {
            return Ok(());
        };
        let Ok((mut spot, session)) = Spot::active(cx.shell) else {
            self.dismiss_completion(cx.shell);
            return Ok(());
        };
        let selection = spot.selection.as_ref().filter(|range| !range.is_empty());
        if shown.document != spot.document
            || (shown.revision == spot.revision && shown.selection.as_ref() != selection)
        {
            self.dismiss_completion(cx.shell);
            return Ok(());
        }
        spot.encoding = self.servers.encoding(spot.document);
        let Some(fragment) = Fragment::at(&spot, &session) else {
            self.dismiss_completion(cx.shell);
            return Ok(());
        };
        if Self::current(cx.shell, shown.presentation, &spot) {
            return Ok(());
        }
        let state = self.completion.borrow();
        let Some(previous) = state.live.as_ref().filter(|_| !shown.applying) else {
            drop(state);
            self.dismiss_completion(cx.shell);
            return Ok(());
        };
        let same_word = if shown.revision == spot.revision {
            previous.bytes.start == fragment.bytes.start
        } else {
            previous.same_surroundings(&fragment)
        };
        let incomplete = state.incomplete;
        let can_refilter = !incomplete
            && state.list.as_ref().is_some_and(|list| {
                list.asked.spot.path == spot.path
                    && self.servers.generation(spot.document) == Some(list.asked.generation)
                    && list.fragment.covers(&fragment)
            });
        drop(state);
        if !same_word {
            self.dismiss_completion(cx.shell);
        } else if can_refilter {
            self.refilter(&spot, &fragment, cx.shell);
        } else {
            let kind = if incomplete {
                CompletionTriggerKind::TRIGGER_FOR_INCOMPLETE_COMPLETIONS
            } else {
                CompletionTriggerKind::INVOKED
            };
            self.ask_completion(spot, kind, cx)?;
        }
        Ok(())
    }

    pub(super) fn completion_event(
        self: &Rc<Self>,
        event: SourceChoiceEvent,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        match event {
            SourceChoiceEvent::Dismiss => self.dismiss_completion(cx.shell),
            SourceChoiceEvent::Refresh => return self.refresh_completion(cx),
            SourceChoiceEvent::Move(down) => {
                if let Some(shown) = cx.shell.source_choices()
                    && let Some(index) = shown.selected
                {
                    let selected = if down {
                        (index + 1).min(shown.rows.len() - 1)
                    } else {
                        index.saturating_sub(1)
                    };
                    let mut shown = cx.shell.take_source_choices().expect("choices are shown");
                    shown.selected = Some(selected);
                    cx.shell.set_source_choices(Some(shown));
                }
            }
            SourceChoiceEvent::Accept { presentation, row } => {
                return self.accept_completion(presentation, row, cx);
            }
        }
        Ok(())
    }

    fn accept_completion(
        self: &Rc<Self>,
        id: u64,
        row: usize,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (spot, _) = Spot::active(cx.shell)?;
        if !Self::current(cx.shell, id, &spot) {
            return Ok(());
        }
        let (mut asked, mut choice, raw, fragment, baseline) = {
            let state = self.completion.borrow();
            let Some(list) = state.list.as_ref() else {
                return Ok(());
            };
            let Some(&index) = list.visible.get(row) else {
                return Ok(());
            };
            let fragment = state.live.as_ref().expect("a visible list has a fragment");
            let entry = &list.items[index];
            let choice = entry.edit(list, fragment).map_err(CommandError::failed)?;
            let raw = (entry.item.additional_text_edits.is_none()
                && self
                    .servers
                    .check(spot.document, ResolveCompletionItem::METHOD)
                    .is_ok())
            .then(|| entry.raw.clone());
            (
                list.asked.clone(),
                choice,
                raw,
                fragment.clone(),
                list.fragment.clone(),
            )
        };
        self.dismiss_completion(cx.shell);
        if self.servers.generation(spot.document) != Some(asked.generation) {
            return Err(CommandError::failed(RequestError::Outdated.to_string()));
        }
        // Rebased ranges were checked against this exact buffer; the ordinary
        // workspace edit validation still guards the revision and coordinates.
        let previous = asked.spot.revision;
        asked.spot = Spot {
            encoding: asked.spot.encoding,
            ..spot
        };
        for document in &mut asked.known.0 {
            if document.document == asked.spot.document && document.revision == previous {
                document.revision = asked.spot.revision;
            }
        }
        let Some(raw) = raw else {
            return self.offer_choice(&asked, &choice, cx);
        };

        let target = asked.spot.clone();
        let id = self.publish(&target, &fragment, Vec::new(), None, cx.shell);
        let this = Rc::clone(self);
        let status = format!("Complete: resolving `{}`…", choice.label);
        let request = self.servers.request(
            cx.shell,
            target.document,
            ResolveCompletionItem::METHOD,
            |_| raw,
            move |result, cx| {
                if !Self::current(cx.shell, id, &target) {
                    return;
                }
                this.dismiss_completion(cx.shell);
                let applied = result.map_err(|error| error.to_string()).and_then(|value| {
                    let item: CompletionItem = serde_json::from_value(value)
                        .ok()
                        .filter(|item: &CompletionItem| item.label == choice.label)
                        .ok_or("the server did not return the selected completion")?;
                    let [Operation::Edit(file)] = choice.files.as_mut_slice() else {
                        unreachable!("completion edits one file");
                    };
                    for mut edit in item.additional_text_edits.into_iter().flatten() {
                        baseline.rebase(&fragment, &mut edit, target.encoding, false)?;
                        file.edits.push(edit);
                    }
                    this.offer_choice(&asked, &choice, cx)
                        .map_err(|error| error.to_string())
                });
                if let Err(error) = applied {
                    report(cx.shell, Action::Complete, &error);
                }
            },
        );
        match request {
            Ok(handle) => {
                let mut state = self.completion.borrow_mut();
                state.pending = Some(handle);
                let mut shown = cx
                    .shell
                    .take_source_choices()
                    .expect("completion is resolving");
                shown.applying = true;
                cx.shell.set_source_choices(Some(shown));
                cx.shell.set_status(status);
                Ok(())
            }
            Err(error) => {
                self.dismiss_completion(cx.shell);
                Err(CommandError::failed(format!("Complete: {error}")))
            }
        }
    }
}
