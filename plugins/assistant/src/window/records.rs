//! What models were asked and what they answered, for the user to look up. Every
//! question is recorded where it is asked, whatever module it comes from.

use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use chrono::Local;
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    FocusTarget, MenuId, Reveal, Severity, Shell, StatusAction, StatusLabel, StatusPart,
    StatusProgress, TextLine, TextLog, TextModel, TextPoint, Tone, UnseenLine, ViewContent,
    ViewEvent, ViewId, ViewLocation, ViewProvider, counted, settings,
};

use super::{Assistant, listener::Asked};
use crate::{Answer, Model, Topic};

/// The source of the Output pane with the requests.
pub const VIEW_REQUESTS: &str = "assistant.requests";
/// Shows the requests in the Output pane (a click on the icon in the status bar).
pub const COMMAND_SHOW_REQUESTS: &str = "assistant.show-requests";
/// Stops all that models do for the user (the menu of the icon).
pub const COMMAND_STOP: &str = "assistant.stop";
/// Opens the settings of the assistant (the menu of the icon).
pub const COMMAND_SHOW_SETTINGS: &str = "assistant.show-settings";
/// The menu of the icon in the status bar.
pub const MENU_ASSISTANT: &str = "assistant.menu";

/// How many requests are kept.
const MAX_REQUESTS: usize = 200;
/// The most that is kept of each text of a request, in bytes.
const MAX_TEXT: usize = 256 * 1024;

/// The requests of this session, the oldest first.
pub(super) struct Records(RefCell<State>);

struct State {
    /// The lines of the requests before the first one that still runs.
    settled: TextLog,
    /// How many lines each of them has.
    counts: VecDeque<usize>,
    /// The first one that still runs, and all after it.
    recent: VecDeque<Record>,
    /// The number of the last request.
    serial: u64,
    /// The failures that the user has not seen, the last one at the end.
    failures: Vec<Failure>,
    /// The request whose failure the user wants to see, until they do.
    wanted: Option<u64>,
    /// How often they wanted to see one.
    looks: u64,
    /// How many comments that the assistant made by itself the user has not read.
    unread: usize,
}

/// A failure that the user has not seen.
struct Failure {
    /// The number of the request.
    number: u64,
    /// The purpose, who was asked and the reason.
    text: String,
    /// Which line of the request says the reason.
    line: usize,
}

struct Record {
    number: u64,
    /// The time, the purpose and who answers.
    title: String,
    since: Instant,
    /// The title is the first one.
    lines: Vec<TextLine>,
    /// What works on it, until it ends.
    running: Option<Running>,
}

struct Running {
    purpose: String,
    by: String,
    asked: Weak<Asked>,
}

/// What came of a request.
pub(super) enum End<'a> {
    Answered(&'a Answer),
    Failed(&'a str),
    /// The user stopped it, or nobody waits for the answer any more.
    Stopped,
}

/// The one request of a listener.
pub(super) struct Request {
    records: Rc<Records>,
    purpose: String,
    by: String,
    instructions: String,
    /// Which one it is, while it runs.
    number: Cell<Option<u64>>,
}

impl Request {
    pub(super) fn new(records: &Rc<Records>, topic: &Topic, by: String) -> Self {
        Self {
            records: Rc::clone(records),
            purpose: topic.purpose.clone(),
            by,
            instructions: topic.instructions.clone(),
            number: Cell::default(),
        }
    }

    /// Records that `question` was sent.
    pub(super) fn begin(&self, question: &str, asked: Weak<Asked>) {
        let Self { purpose, by, .. } = self;
        let title = format!(
            "{} · {purpose} · {by}",
            Local::now().format("%Y-%m-%d %H:%M:%S")
        );
        let mut lines = vec![TextLine::new(format!("{title} · running"), Tone::Info)];
        add_text(&mut lines, "Instructions", &self.instructions, Tone::Normal);
        add_text(&mut lines, "Question", question, Tone::Normal);
        let state = &mut *self.records.0.borrow_mut();
        state.serial += 1;
        self.number.set(Some(state.serial));
        state.recent.push_back(Record {
            number: state.serial,
            title,
            since: Instant::now(),
            lines,
            running: Some(Running {
                purpose: purpose.clone(),
                by: by.clone(),
                asked,
            }),
        });
        state.forget();
    }

    /// Records what came of the question, if it was sent and has no end yet.
    pub(super) fn end(&self, end: End<'_>) {
        let state = &mut *self.records.0.borrow_mut();
        let number = self.number.take();
        let Some(record) = (state.recent.iter_mut()).find(|record| Some(record.number) == number)
        else {
            return;
        };
        record.running = None;
        let took = duration(record.since.elapsed());
        let title = &record.title;
        let (title, tone) = match end {
            End::Answered(Answer { value, price }) => {
                let json = format!("{value:#}");
                add_text(&mut record.lines, "Answer", &readable(&json), Tone::Normal);
                let price = price.map_or(String::new(), |price| format!(" · worth ${price:.3}"));
                (format!("{title} · answered in {took}{price}"), Tone::Info)
            }
            End::Failed(problem) => {
                // The reason stands below the name of the text.
                let line = record.lines.len() + 1;
                add_text(&mut record.lines, "Error", problem, Tone::Error);
                let reason = problem.lines().next().unwrap_or_default();
                let Self { purpose, by, .. } = self;
                state.failures.push(Failure {
                    number: record.number,
                    text: format!("{purpose}, {by}: {reason}"),
                    line,
                });
                (format!("{title} · failed after {took}"), Tone::Error)
            }
            End::Stopped => {
                (record.lines).extend(["Stopped", ""].map(|line| TextLine::new(line, Tone::Muted)));
                (format!("{title} · stopped after {took}"), Tone::Info)
            }
        };
        record.lines[0] = TextLine::new(title, tone);
        state.settle();
    }
}

impl Default for Records {
    fn default() -> Self {
        Self(RefCell::new(State {
            settled: TextLog::with_limit(usize::MAX),
            counts: VecDeque::new(),
            recent: VecDeque::new(),
            serial: 0,
            failures: Vec::new(),
            wanted: None,
            looks: 0,
            unread: 0,
        }))
    }
}

impl State {
    /// Puts those that ended before the first one that runs to the ones that stay as they are.
    fn settle(&mut self) {
        while let Some(record) = self.recent.pop_front_if(|first| first.running.is_none()) {
            self.counts.push_back(record.lines.len());
            self.settled.extend(record.lines);
        }
    }

    /// Drops the oldest requests when there are too many.
    fn forget(&mut self) {
        while self.counts.len() + self.recent.len() > MAX_REQUESTS
            && let Some(count) = self.counts.pop_front()
        {
            self.settled.drop_oldest(count);
        }
        let first = self.first();
        self.failures.retain(|failure| failure.number >= first);
    }

    /// The number of the oldest request that is kept.
    fn first(&self) -> u64 {
        self.serial + 1 - (self.counts.len() + self.recent.len()) as u64
    }

    /// The line that says why a request failed, among those of all requests.
    fn row(&self, failure: &Failure) -> usize {
        let recent = self.recent.iter().map(|record| record.lines.len());
        let before = (failure.number - self.first()) as usize;
        let lines = self.counts.iter().copied().chain(recent).take(before);
        lines.sum::<usize>() + failure.line
    }

    fn running(&self) -> impl Iterator<Item = &Running> {
        (self.recent.iter()).filter_map(|record| record.running.as_ref())
    }
}

impl Records {
    /// What works for the user now.
    fn running(&self) -> Vec<Rc<Asked>> {
        let state = self.0.borrow();
        let running = state.running();
        running.filter_map(|it| it.asked.upgrade()).collect()
    }

    pub(super) fn show_unread(&self, comments: usize) {
        self.0.borrow_mut().unread = comments;
    }

    /// The icon in the status bar. There is none while nobody answers.
    fn label(&self, assistant: &Assistant) -> Option<StatusLabel> {
        let state = self.0.borrow();
        let capable = assistant.signature(Model::Capable)?;
        let mut details: Vec<_> = (state.running())
            .map(|Running { purpose, by, .. }| format!("{purpose}: {by}"))
            .collect();
        let is_working = !details.is_empty();
        if let Some((last, others)) = state.failures.split_last() {
            details.push(format!("Failed: {}", last.text));
            if !others.is_empty() {
                details.push(format!("Failed before that: {}", others.len()));
            }
        }
        let unread = match state.unread {
            0 => String::new(),
            count => {
                let news = format!("{} in Comments", counted(count, "unread comment"));
                details.push(news);
                count.to_string()
            }
        };
        let mut label = StatusLabel::new(match (is_working, state.failures.last()) {
            (true, _) => "The assistant is working",
            (false, Some(_)) => "The assistant gave no answer",
            (false, None) => "The assistant is idle",
        });
        if details.is_empty() {
            let quick = assistant.signature(Model::Quick).unwrap_or_default();
            details.push(format!(
                "{capable} answers. {quick} proposes fields and values."
            ));
        }
        details.push("Click to read the requests. A right-click opens the menu.".into());
        label.detail = Some(details.join("\n"));
        label.parts = vec![StatusPart::icon("sparkles", unread, Tone::Normal)];
        label.progress = is_working.then_some(StatusProgress::Unknown);
        label.severity = (!state.failures.is_empty()).then_some(Severity::Error);
        Some(label)
    }
}

impl ViewProvider for Records {
    fn content(&self, _: &Shell) -> ViewContent {
        let state = self.0.borrow();
        let recent = state.recent.iter().flat_map(|record| &record.lines);
        let wanted = (state.failures.iter()).find(|failure| Some(failure.number) == state.wanted);
        let unseen = state.failures.iter().map(|failure| UnseenLine {
            id: failure.number,
            row: state.row(failure),
        });
        ViewContent::Text(TextModel {
            lines: state.settled.clone(),
            unfinished: recent.cloned().collect(),
            empty_hint: "Nothing was asked since RetroWork started.".into(),
            soft_wrap: true,
            reveal: wanted.map(|failure| Reveal {
                point: TextPoint::new(state.row(failure) + 1, 1),
                serial: state.looks,
            }),
            unseen: unseen.collect(),
            ..TextModel::default()
        })
    }

    /// Takes the mark of a failure away once the user has it on the screen.
    fn handle(&self, event: ViewEvent, _: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let ViewEvent::LineSeen(number) = event {
            let state = &mut *self.0.borrow_mut();
            state.failures.retain(|failure| failure.number != number);
        }
        Ok(())
    }
}

/// Adds the icon in the status bar with its menu, and the source of the Output pane.
pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    assistant: &Rc<Assistant>,
) -> Result<(), ActivationError> {
    let records = &assistant.records;
    let view = ViewId::literal(VIEW_REQUESTS);
    let place = ViewLocation::Output;
    cx.view(view.clone(), "Assistant", place, 70, records.clone())?;

    let show = CommandId::literal(COMMAND_SHOW_REQUESTS);
    let failed = records.clone();
    cx.command(show.clone(), "Show Assistant Requests", move |cx| {
        let state = &mut *failed.0.borrow_mut();
        state.wanted = state.failures.last().map(|failure| failure.number);
        state.looks += 1;
        cx.shell.show_view(view.clone());
        cx.shell.request_focus(FocusTarget::ViewText(view.clone()));
        Ok(())
    })?;
    let stop = CommandId::literal(COMMAND_STOP);
    let (stopped, available) = (records.clone(), records.clone());
    let definition = CommandDefinition::new(stop.clone(), "Stop Assistant", move |cx| {
        for asked in stopped.running() {
            asked.stop(cx);
        }
        Ok(())
    });
    cx.register_command(definition.available_when(move |_, _, _| {
        let is_working = available.0.borrow().running().next().is_some();
        is_working
            .then_some(())
            .ok_or_else(|| "The assistant is idle".into())
    }))?;
    let open = CommandId::literal(COMMAND_SHOW_SETTINGS);
    cx.command(open.clone(), "Assistant Settings", |cx| {
        settings::show_section("assistant", cx.shell);
        Ok(())
    })?;

    let menu = MenuId::literal(MENU_ASSISTANT);
    cx.popup_menu(menu.clone(), "Assistant")?;
    cx.menu_item(menu.clone(), "stop", "Stop", stop, None, 0)?;
    cx.menu_item(
        menu.clone(),
        "settings",
        "Assistant Settings…",
        open,
        None,
        100,
    )?;
    let action = StatusAction::CommandOrMenu(show, menu);
    let assistant = Rc::clone(assistant);
    cx.status_indicator("status.assistant", 45, Some(action), move |_| {
        assistant.records.label(&assistant)
    });
    Ok(())
}

/// Adds a text below its `name`, with a note if it was cut. An empty line follows.
fn add_text(lines: &mut Vec<TextLine>, name: &str, text: &str, tone: Tone) {
    let kept = &text[..text.floor_char_boundary(MAX_TEXT)];
    lines.push(TextLine::new(name, Tone::Muted));
    lines.extend(kept.lines().map(|line| TextLine::new(line, tone)));
    if kept.len() < text.len() {
        let (kept, all) = (MAX_TEXT / 1024, text.len().div_ceil(1024));
        let note = format!("Cut here: these are the first {kept} KB of {all} KB.");
        lines.push(TextLine::new(note, Tone::Warning));
    }
    lines.push(TextLine::new("", Tone::Normal));
}

/// JSON whose texts are shown with their line breaks, tabs, quotes and backslashes instead
/// of the escapes for them.
fn readable(json: &str) -> Cow<'_, str> {
    if !json.contains('\\') {
        return json.into();
    }
    let mut text = String::with_capacity(json.len());
    let mut letters = json.chars();
    while let Some(letter) = letters.next() {
        match letter {
            '\\' => match letters.next() {
                Some('n') => text.push('\n'),
                Some('t') => text.push('\t'),
                Some(quoted @ ('"' | '\\')) => text.push(quoted),
                other => text.extend(['\\'].into_iter().chain(other)),
            },
            letter => text.push(letter),
        }
    }
    text.into()
}

/// A time such as `4.2 s` or `3 min 5 s`.
fn duration(time: Duration) -> String {
    match time.as_secs() {
        0..60 => format!("{:.1} s", time.as_secs_f32()),
        seconds => format!("{} min {} s", seconds / 60, seconds % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn begin(records: &Rc<Records>, purpose: &str, question: &str) -> Request {
        let topic = Topic {
            purpose: purpose.into(),
            model: Model::Quick,
            instructions: "Be kind.".into(),
            schema: serde_json::json!({}),
            folder: None,
        };
        let request = Request::new(records, &topic, "Claude".into());
        request.begin(question, Weak::new());
        request
    }

    /// The purpose of each request, and the last part of its title.
    fn titles(records: &Records) -> Vec<(String, String)> {
        let state = records.0.borrow();
        let recent = state.recent.iter().flat_map(|record| &record.lines);
        (state.settled.iter().chain(recent))
            .filter(|line| line.text.contains(" · Claude · "))
            .map(|line| {
                let mut parts = line.text.split(" · ").skip(1);
                (parts.next().unwrap().into(), parts.last().unwrap().into())
            })
            .collect()
    }

    #[test]
    fn requests_stay_in_the_order_of_their_beginnings() {
        let records = Rc::default();
        let [first, second] = ["first", "second"].map(|name| begin(&records, name, "Why?"));
        second.end(End::Failed("No.\nReally."));
        let of = |titles: &[(String, String)], row: usize| titles[row].clone();
        let shown = titles(&records);
        assert_eq!(of(&shown, 0), ("first".into(), "running".into()));
        assert_eq!(
            of(&shown, 1),
            ("second".into(), "failed after 0.0 s".into())
        );
        assert_eq!(records.0.borrow().failures[0].text, "second, Claude: No.");
        assert!(records.0.borrow().settled.is_empty());
        first.end(End::Stopped);
        // What ended once does not end again.
        first.end(End::Failed("Late."));
        let shown = titles(&records);
        assert_eq!(
            of(&shown, 0),
            ("first".into(), "stopped after 0.0 s".into())
        );
        assert!(records.0.borrow().recent.is_empty());
    }

    #[test]
    fn the_last_requests_are_kept_and_long_texts_are_cut() {
        let records = Rc::default();
        for number in 0..MAX_REQUESTS + 3 {
            begin(&records, &number.to_string(), "Why?\nTell me.").end(End::Stopped);
        }
        let shown = titles(&records);
        assert_eq!((shown.len(), shown[0].0.as_str()), (MAX_REQUESTS, "3"));
        assert!(records.0.borrow().settled[0].text.contains(" · 3 · "));

        // The cut is not in the middle of a letter.
        let _request = begin(&records, "long", &format!("a{}", "\u{e9}".repeat(MAX_TEXT)));
        let state = records.0.borrow();
        let lines = &state.recent[0].lines;
        assert_eq!(lines[5].text.len(), MAX_TEXT - 1);
        assert_eq!(
            lines[6].text,
            "Cut here: these are the first 256 KB of 513 KB."
        );
    }

    #[test]
    fn answers_are_readable() {
        let json = r#"{ "text": "one\n\ttwo \"C:\\new\" \u0007" }"#;
        let text = "{ \"text\": \"one\n\ttwo \"C:\\new\" \\u0007\" }";
        assert_eq!(readable(json), text);
        assert_eq!(duration(Duration::from_millis(4_230)), "4.2 s");
        assert_eq!(duration(Duration::from_secs(185)), "3 min 5 s");
    }
}
