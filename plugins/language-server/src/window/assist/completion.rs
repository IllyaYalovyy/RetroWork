//! Completion at the caret. A list opens on request and follows the name being
//! typed until it is accepted or dismissed. The editor stays in control of
//! typing.

use std::{cmp::Reverse, ops::Range as Bytes};

use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionItemTag, CompletionParams,
    CompletionTextEdit, CompletionTriggerKind, InsertTextFormat, InsertTextMode, Range,
    TextDocumentPositionParams, TextEdit, request::ResolveCompletionItem,
};
use nucleo::{
    Config, Matcher, Utf32Str,
    pattern::{Atom, AtomKind, CaseMatching, Normalization},
};
use retrowork_platform::{NameKind, SourceChoice};
use ropey::Rope;
use serde::Deserialize;

use super::*;
use crate::window::{documentation, edits::FileEdit, servers::Answered, snippet::Snippet};

/// Names in the list at most.
const DISPLAY_LIMIT: usize = 1_000;
/// The longest type, in bytes, that a row shows completely beside most names.
const SHORT_TYPE: usize = 40;

#[derive(Default)]
pub(super) struct CompletionState {
    /// The request that waits for its answer, by its number.
    pending: Option<(u64, RequestHandle)>,
    /// How many requests were sent.
    requests: u64,
    /// The place the list belongs to now.
    live: Option<(Spot, Fragment)>,
    list: Option<List>,
    /// The server left names out, so it is asked again as the name grows.
    incomplete: bool,
    /// The request for more about the highlighted name.
    describing: Option<RequestHandle>,
}

impl CompletionState {
    pub(super) fn is_active(&self) -> bool {
        self.live.is_some()
    }
}

/// The name being typed and its surroundings.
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

    /// Whether the texts differ in nothing but the name being typed.
    fn same_surroundings(&self, other: &Self) -> bool {
        self.bytes.start == other.bytes.start
            && self.text.slice(..self.bytes.start) == other.text.slice(..other.bytes.start)
            && self.text.slice(self.bytes.end..) == other.text.slice(other.bytes.end..)
    }

    /// Moves `edit`, which is for this text, to where the name is `live`.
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
        if !primary && start < caret && caret < end && live.bytes.end != caret {
            return Err("a completion edit overlaps the typed prefix".into());
        }
        // What follows the caret has moved with it. The completion itself
        // replaces the name up to the caret.
        let moved = |byte: usize| byte - caret + live.bytes.end;
        let shifted_start = if !primary && start >= caret {
            moved(start)
        } else {
            start
        };
        let shifted_end = if end >= caret { moved(end) } else { end };
        edit.range = Range::new(
            text::position_at(&live.text, shifted_start, encoding),
            text::position_at(&live.text, shifted_end, encoding),
        );
        Ok(())
    }

    /// The white space that the line at `byte` starts with.
    fn indentation(&self, byte: usize) -> String {
        let start = text::line_start(&self.text, byte);
        (self.text.slice(start..byte).chars())
            .take_while(|character| matches!(character, ' ' | '\t'))
            .collect()
    }
}

struct Candidate {
    item: CompletionItem,
    /// The item as the server sent it, to ask for the rest of it.
    raw: Value,
    /// Whether the server was asked for the rest.
    resolved: bool,
}

impl Candidate {
    /// The row for this name, with the letters that match `atom` marked.
    fn row(&self, atom: &Atom, matcher: &mut Matcher) -> SourceChoice {
        let item = &self.item;
        let mut letters = Vec::new();
        let mut buffer = Vec::new();
        atom.indices(
            Utf32Str::new(&item.label, &mut buffer),
            matcher,
            &mut letters,
        );
        letters.sort_unstable();
        letters.dedup();
        let details = item.label_details.as_ref();
        SourceChoice {
            label: item.label.clone(),
            letters: letters.into_iter().map(|letter| letter as usize).collect(),
            note: (details.and_then(|details| details.detail.as_deref()))
                .map(|note| note.trim().to_owned())
                .unwrap_or_default(),
            detail: (details.and_then(|details| details.description.clone()))
                .or_else(|| item.detail.clone())
                .unwrap_or_default(),
            kind: item.kind.map(|kind| name_kind(kind, &item.label)),
            deprecated: item.deprecated == Some(true)
                || (item.tags.iter().flatten()).any(|tag| *tag == CompletionItemTag::DEPRECATED),
            ..SourceChoice::default()
        }
    }

    /// The text the server wants in place of the name being typed.
    fn new_text(&self) -> &str {
        match &self.item.text_edit {
            Some(CompletionTextEdit::Edit(edit)) => &edit.new_text,
            Some(CompletionTextEdit::InsertAndReplace(edit)) => &edit.new_text,
            None => (self.item.insert_text.as_deref()).unwrap_or(&self.item.label),
        }
    }

    /// What the server says about the name, as Markdown: its type and its
    /// documentation. Empty if the row says it all. `language` is that of the
    /// source.
    fn description(&self, language: &str) -> String {
        let about = (self.item.documentation.clone()).map(documentation::document);
        let detail = (self.item.detail.as_deref())
            .filter(|detail| about.is_some() || detail.len() > SHORT_TYPE)
            .map(|detail| documentation::fenced(detail, language));
        let parts: Vec<_> = detail.into_iter().chain(about).collect();
        parts.join("\n\n")
    }

    fn edit(&self, list: &List, live: &Fragment) -> Result<Choice, String> {
        let encoding = list.asked.spot.encoding;
        let baseline = &list.fragment;
        let range = match &self.item.text_edit {
            Some(CompletionTextEdit::Edit(edit)) => edit.range,
            Some(CompletionTextEdit::InsertAndReplace(edit)) => edit.replace,
            None => Range::new(
                text::position_at(&baseline.text, baseline.bytes.start, encoding),
                text::position_at(&baseline.text, baseline.bytes.end, encoding),
            ),
        };
        let mut primary = TextEdit::new(range, self.new_text().to_owned());
        baseline.rebase(live, &mut primary, encoding, true)?;
        let indentation = match self.item.insert_text_mode {
            Some(InsertTextMode::AS_IS) => String::new(),
            _ => live.indentation(live.bytes.start),
        };
        let snippet = if self.item.insert_text_format == Some(InsertTextFormat::SNIPPET) {
            Snippet::expand(&primary.new_text, &indentation)
        } else {
            Snippet::plain(&primary.new_text, &indentation)
        }
        .ending();
        primary.new_text = snippet.text;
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
                blanks: (snippet.blanks.into_iter())
                    .map(|blank| (0, blank))
                    .collect(),
            })],
            ..Choice::default()
        })
    }
}

/// What a completed name stands for. Servers have no kind for macros.
fn name_kind(kind: CompletionItemKind, label: &str) -> NameKind {
    match kind {
        CompletionItemKind::FUNCTION if label.contains('!') => NameKind::Macro,
        CompletionItemKind::FUNCTION | CompletionItemKind::CONSTRUCTOR => NameKind::Function,
        CompletionItemKind::METHOD => NameKind::Method,
        CompletionItemKind::STRUCT | CompletionItemKind::CLASS => NameKind::Struct,
        CompletionItemKind::TYPE_PARAMETER => NameKind::Type,
        CompletionItemKind::ENUM => NameKind::Enum,
        CompletionItemKind::ENUM_MEMBER => NameKind::Variant,
        CompletionItemKind::INTERFACE => NameKind::Trait,
        CompletionItemKind::MODULE | CompletionItemKind::FOLDER | CompletionItemKind::FILE => {
            NameKind::Module
        }
        CompletionItemKind::FIELD | CompletionItemKind::PROPERTY => NameKind::Field,
        CompletionItemKind::VARIABLE | CompletionItemKind::VALUE => NameKind::Variable,
        CompletionItemKind::CONSTANT => NameKind::Constant,
        CompletionItemKind::KEYWORD => NameKind::Keyword,
        CompletionItemKind::SNIPPET => NameKind::Snippet,
        _ => NameKind::Other,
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
            .map(|raw| {
                CompletionItem::deserialize(&raw).map(|item| Candidate {
                    item,
                    raw,
                    resolved: false,
                })
            })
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

    /// Keeps the names that match `live`, best first. Returns their rows and
    /// the row to highlight.
    fn filter(&mut self, live: &Fragment) -> (Vec<SourceChoice>, Option<usize>) {
        let prefix = &*live.prefix;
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
        let rows: Vec<_> = (self.visible.iter())
            .map(|&index| self.items[index].row(&atom, &mut matcher))
            .collect();
        let selected = (self.visible.iter())
            .position(|&index| self.items[index].item.preselect == Some(true))
            .or_else(|| (!rows.is_empty()).then_some(0));
        (rows, selected)
    }
}

/// Changes what the open list shows beside its rows.
fn change_choices(shell: &mut Shell, change: impl FnOnce(&mut SourceChoices)) {
    if let Some(mut shown) = shell.take_source_choices() {
        change(&mut shown);
        shell.set_source_choices(Some(shown));
    }
}

/// Shows `text` about the highlighted row beside the open list.
fn describe(shell: &mut Shell, text: &str) {
    change_choices(shell, |shown| shown.description = text.into());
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
        let pending = state.pending.take().map(|(_, handle)| handle);
        for handle in pending.into_iter().chain(state.describing.take()) {
            self.servers.cancel(&handle);
        }
        state.live = None;
        state.list = None;
        state.incomplete = false;
    }

    pub(super) fn start_completion(
        self: &Rc<Self>,
        mut spot: Spot,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.withdraw();
        self.dismiss_completion(cx.shell);
        spot.encoding = self.servers.encoding(spot.document);
        let fragment = (spot.session(cx.shell)).and_then(|session| Fragment::at(&spot, &session));
        let Some(fragment) = fragment else {
            return Ok(());
        };
        self.completion.borrow_mut().live = Some((spot.clone(), fragment));
        self.publish_choices(Action::Complete, &spot, Vec::new(), None, cx.shell);
        self.request_completion(CompletionTriggerKind::INVOKED, cx)?;
        cx.shell.request_focus(FocusTarget::DocumentEditor);
        Ok(())
    }

    /// Asks the server what fits where the list is now. The rows shown stay
    /// until the answer arrives.
    fn request_completion(
        self: &Rc<Self>,
        trigger_kind: CompletionTriggerKind,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let Some((spot, fragment)) = self.completion.borrow().live.clone() else {
            return Ok(());
        };
        let action = Action::Complete;
        let asked = (self.capture(action, spot, None, cx.shell))
            .map_err(|error| CommandError::failed(error.to_string()))?;
        let document = asked.spot.document;
        let position = text::position(&fragment.text, asked.spot.point, asked.spot.encoding);
        let serial = {
            let mut state = self.completion.borrow_mut();
            state.requests += 1;
            state.requests
        };
        let context = CompletionContext {
            trigger_kind,
            trigger_character: None,
        };
        let status = format!("Complete: asking about `{}`…", fragment.prefix);
        let this = Rc::clone(self);
        let request = self.servers.request_synced(
            cx.shell,
            document,
            Completion::METHOD,
            |text_document| {
                serde_json::to_value(CompletionParams {
                    text_document_position: TextDocumentPositionParams {
                        text_document,
                        position,
                    },
                    context: Some(context),
                    work_done_progress_params: Default::default(),
                    partial_result_params: Default::default(),
                })
                .expect("completion parameters serialize")
            },
            move |result, cx| this.completion_answered(serial, asked, fragment, result, cx),
        );
        match request {
            Ok(handle) => {
                let previous = (self.completion.borrow_mut().pending).replace((serial, handle));
                if let Some((_, previous)) = previous {
                    self.servers.cancel(&previous);
                }
                let rows = (cx.shell.source_choices()).map(|shown| shown.rows.len());
                if rows == Some(0) {
                    cx.shell.set_status(status);
                }
                Ok(())
            }
            Err(error) => {
                self.dismiss_completion(cx.shell);
                Err(CommandError::failed(error.to_string()))
            }
        }
    }

    /// Shows the answer to the request numbered `serial`, which was sent when
    /// the name being typed was `fragment`.
    fn completion_answered(
        self: &Rc<Self>,
        serial: u64,
        asked: Asked,
        fragment: Fragment,
        result: Result<Answered, RequestError>,
        cx: &mut CommandContext<'_>,
    ) {
        let (spot, live) = {
            let mut state = self.completion.borrow_mut();
            if (state.pending.as_ref()).is_none_or(|(waiting, _)| *waiting != serial) {
                return;
            }
            state.pending = None;
            let Some((spot, live)) = state.live.clone() else {
                return;
            };
            (spot, live)
        };
        let shown = (cx.shell.source_choices()).map(|shown| shown.presentation);
        if shown.is_none_or(|shown| !Self::current_choices(cx.shell, shown, &spot)) {
            self.dismiss_completion(cx.shell);
            return;
        }
        let typed_on = live.prefix != fragment.prefix;
        let answer = result
            .map_err(|error| error.to_string())
            .and_then(|answer| {
                let (list, incomplete) = List::read(asked, fragment, answer.value)?;
                match answer.loading {
                    Some(name) if list.items.is_empty() && !incomplete => {
                        Err(RequestError::Loading(name).to_string())
                    }
                    _ => Ok((list, incomplete)),
                }
            });
        match answer {
            Ok((list, incomplete)) => {
                {
                    let mut state = self.completion.borrow_mut();
                    state.incomplete = incomplete;
                    state.list = Some(list);
                }
                self.show_completions(true, cx);
                self.follow_up_completion(cx);
            }
            // The server gives up on a text that has changed since.
            Err(_) if typed_on => self.ask_again(cx),
            Err(error) => {
                self.dismiss_completion(cx.shell);
                report(cx.shell, Action::Complete, &error);
            }
        }
    }

    /// Asks the server again if the list it sent is not all there is for the
    /// name typed since.
    fn follow_up_completion(self: &Rc<Self>, cx: &mut CommandContext<'_>) {
        let (enough, waiting) = {
            let state = self.completion.borrow();
            let Some((_, live)) = &state.live else { return };
            let enough = state.list.as_ref().is_some_and(|list| {
                list.fragment.prefix == live.prefix
                    || (!state.incomplete && live.prefix.starts_with(&list.fragment.prefix))
            });
            (enough, state.pending.is_some())
        };
        if !enough && !waiting {
            self.ask_again(cx);
        }
    }

    fn ask_again(self: &Rc<Self>, cx: &mut CommandContext<'_>) {
        let kind = if self.completion.borrow().incomplete {
            CompletionTriggerKind::TRIGGER_FOR_INCOMPLETE_COMPLETIONS
        } else {
            CompletionTriggerKind::INVOKED
        };
        if let Err(error) = self.request_completion(kind, cx) {
            report(cx.shell, Action::Complete, &error);
        }
    }

    /// Shows the names that match what is typed now. With `keep`, the row the
    /// user moved to stays highlighted.
    fn show_completions(self: &Rc<Self>, keep: bool, cx: &mut CommandContext<'_>) {
        let before = cx.shell.source_choices();
        let chosen = before
            .filter(|_| keep)
            .and_then(|shown| shown.rows.get(shown.selected.filter(|row| *row > 0)?))
            .map(|row| row.label.clone());
        let description = before.map(|shown| Rc::clone(&shown.description));
        let (spot, live, listed) = {
            let mut state = self.completion.borrow_mut();
            let Some((spot, live)) = state.live.clone() else {
                return;
            };
            let listed = state.list.as_mut().map(|list| list.filter(&live));
            (spot, live, listed)
        };
        let answered = listed.is_some();
        let (rows, selected) = listed.unwrap_or_default();
        let selected = chosen
            .and_then(|chosen| rows.iter().position(|row| row.label == chosen))
            .or(selected);
        let summary = Action::Complete.summary(rows.len(), &live.prefix);
        self.publish_choices(Action::Complete, &spot, rows, selected, cx.shell);
        change_choices(cx.shell, |shown| {
            shown.start = Some(live.bytes.start);
            // The text beside the list stays until that of the new row is there.
            shown.description = description.unwrap_or_default();
            if answered {
                shown.empty_hint.clone_from(&summary);
            }
        });
        if answered {
            cx.shell.set_status(summary);
        }
        self.describe_completion(cx);
    }

    /// Follows the text and the caret: updates the list for the name being
    /// typed, or closes it when the user went on to something else.
    pub(super) fn refresh_completion(
        self: &Rc<Self>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let Some(shown) = cx.shell.source_choices() else {
            return Ok(());
        };
        let Some((spot, fragment)) = self.followed(shown, cx.shell) else {
            self.dismiss_completion(cx.shell);
            return Ok(());
        };
        if Self::current_choices(cx.shell, shown.presentation, &spot) {
            return Ok(());
        }
        {
            let mut state = self.completion.borrow_mut();
            let generation = self.servers.generation(spot.document);
            let usable = state.list.as_ref().is_some_and(|list| {
                list.asked.spot.path == spot.path
                    && generation == Some(list.asked.generation)
                    && list.fragment.same_surroundings(&fragment)
            });
            if !usable {
                state.list = None;
            }
            state.live = Some((spot, fragment));
        }
        self.show_completions(false, cx);
        self.follow_up_completion(cx);
        Ok(())
    }

    /// The place that the list `shown` belongs to after an edit or a move of
    /// the caret. `None` when the user left the name.
    fn followed(&self, shown: &SourceChoices, shell: &Shell) -> Option<(Spot, Fragment)> {
        let (mut spot, session) = Spot::active(shell).ok()?;
        let selection = spot.selection.as_ref().filter(|range| !range.is_empty());
        if shown.applying
            || shown.document != spot.document
            || (shown.revision == spot.revision && shown.selection.as_ref() != selection)
        {
            return None;
        }
        spot.encoding = self.servers.encoding(spot.document);
        let fragment = Fragment::at(&spot, &session)?;
        let state = self.completion.borrow();
        let (_, previous) = state.live.as_ref()?;
        let same = if shown.revision == spot.revision {
            previous.bytes.start == fragment.bytes.start
        } else {
            previous.same_surroundings(&fragment)
        };
        same.then_some((spot, fragment))
    }

    /// Shows the documentation of the highlighted name beside the list. Servers
    /// send it only for the names they are asked about.
    pub(super) fn describe_completion(self: &Rc<Self>, cx: &mut CommandContext<'_>) {
        let previous = self.completion.borrow_mut().describing.take();
        if let Some(previous) = previous {
            self.servers.cancel(&previous);
        }
        let Some((id, row)) = (cx.shell.source_choices())
            .and_then(|shown| Some((shown.presentation, shown.selected?)))
        else {
            return describe(cx.shell, "");
        };
        let (document, index, raw, language) = {
            let state = self.completion.borrow();
            let Some(list) = &state.list else { return };
            let Some(&index) = list.visible.get(row) else {
                return;
            };
            let document = list.asked.spot.document;
            let entry = &list.items[index];
            let language = (self.servers.spec_of_document(cx.shell, document))
                .map_or("", |(_, language)| language);
            let resolves = !entry.resolved
                && (self.servers)
                    .check(document, ResolveCompletionItem::METHOD)
                    .is_ok();
            if !resolves {
                return describe(cx.shell, &entry.description(language));
            }
            (document, index, entry.raw.clone(), language)
        };
        let this = Rc::clone(self);
        let request = self.servers.request(
            cx.shell,
            document,
            ResolveCompletionItem::METHOD,
            |_| raw,
            move |result, cx| {
                let shown = (cx.shell.source_choices())
                    .is_some_and(|shown| shown.presentation == id && shown.selected == Some(row));
                let description = {
                    let mut state = this.completion.borrow_mut();
                    state.describing = None;
                    let entry = (state.list.as_mut()).filter(|_| shown);
                    let Some(entry) = entry.map(|list| &mut list.items[index]) else {
                        return;
                    };
                    let item = (result.ok())
                        .and_then(|value| CompletionItem::deserialize(value).ok())
                        .filter(|item| item.label == entry.item.label);
                    if let Some(item) = item {
                        entry.item = item;
                        entry.resolved = true;
                    }
                    entry.description(language)
                };
                describe(cx.shell, &description);
            },
        );
        self.completion.borrow_mut().describing = request.ok();
    }

    pub(super) fn accept_completion(
        self: &Rc<Self>,
        id: u64,
        row: usize,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (spot, _) = Spot::active(cx.shell)?;
        if !Self::current_choices(cx.shell, id, &spot) {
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
            let (_, fragment) = state.live.as_ref().expect("a visible list has a place");
            let entry = &list.items[index];
            let choice = entry.edit(list, fragment).map_err(CommandError::failed)?;
            let raw = (!entry.resolved
                && entry.item.additional_text_edits.is_none()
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
            return self.offer_choice(&asked, &choice, &Looked::default(), cx);
        };

        let target = asked.spot.clone();
        self.completion.borrow_mut().live = Some((target.clone(), fragment.clone()));
        let id = self.publish_choices(Action::Complete, &target, Vec::new(), None, cx.shell);
        let this = Rc::clone(self);
        let status = format!("Complete: resolving `{}`…", choice.label);
        let request = self.servers.request(
            cx.shell,
            target.document,
            ResolveCompletionItem::METHOD,
            |_| raw,
            move |result, cx| {
                if !Self::current_choices(cx.shell, id, &target) {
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
                    this.offer_choice(&asked, &choice, &Looked::default(), cx)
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
                state.requests += 1;
                state.pending = Some((state.requests, handle));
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
                Err(CommandError::failed(error.to_string()))
            }
        }
    }
}
