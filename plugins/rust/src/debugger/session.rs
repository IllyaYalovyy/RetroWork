//! Turns adapter events and responses into one active source-debugging session.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use retrowork_platform::{
    CommandContext, Setting, TextPoint, Tone, TreeModel,
    dap::{
        Client, Sendable,
        events::Event,
        requests::*,
        responses::{EvaluateResponse, Response, ResponseBody},
        types::*,
    },
};

use super::{
    Control, adapter,
    breakpoints::{Breakpoint as Wanted, Lines, Use},
    console::{self, Console},
    inspection::{Call, Inspection},
    panes::{Pane, Panes, Texts},
    values::{Fetch, Reading, Slot, bounded},
};

const MAX_FRAMES: usize = 256;
/// The most breakpoints that the end of a program names.
const MOST_NAMED: usize = 8;
/// The function that every panic calls, after its message is written, as older
/// and newer compilers name it.
const PANIC: [&str; 2] = ["rust_panic", "__rustc::rust_panic"];

/// What operations may be sent to the adapter right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Starting,
    Running,
    Pausing,
    Stopped,
    Stopping,
}

enum Pending {
    Initialize,
    Start,
    Configure,
    Breakpoints(PathBuf, BTreeSet<usize>),
    Panics,
    Threads,
    Stack,
    Scopes,
    /// The values below the row with this id.
    Values(Pane, String),
    Watch(u64),
    SetValue,
    Console,
    Control(Phase),
    Disconnect,
}

impl Pending {
    /// Whether the panes wait for the answer to show the current stop.
    fn inspects(&self) -> bool {
        matches!(
            self,
            Self::Threads | Self::Stack | Self::Scopes | Self::Values(..) | Self::Watch(_)
        )
    }
}

/// A line that the program will go on from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Place {
    pub file: PathBuf,
    pub line: usize,
    /// Whether it goes on there right away. Otherwise a call has to return first.
    pub next: bool,
}

/// What was shown when the program went on. It stays for a moment, so that a
/// step does not empty the panes and fill them again.
struct Kept {
    stack: TreeModel,
    variables: TreeModel,
    watches: TreeModel,
    places: Vec<Place>,
}

/// One connection and its in-flight requests. The Debugger owns its generation.
pub(super) struct Session {
    pub(super) client: Client,
    pub(super) root: PathBuf,
    pub(super) phase: Phase,
    start: Option<Command>,
    /// The name of the adapter.
    adapter: String,
    pub(super) attached: bool,
    warned_symbols: bool,
    pending: BTreeMap<i64, Pending>,
    initialized: bool,
    ready: bool,
    configuration_done: bool,
    sent: BTreeMap<PathBuf, BTreeMap<usize, Wanted>>,
    /// Whether the adapter can stop on a condition.
    conditional: bool,
    /// Whether it can count how often a breakpoint is passed.
    counts: bool,
    /// Whether it can write a message in place of stopping.
    writes_messages: bool,
    /// Whether the adapter can change values.
    changes_values: bool,
    /// Whether the adapter can evaluate without running the program.
    evaluates_only: bool,
    /// Whether the adapter can stop at a function.
    stops_at_functions: bool,
    /// Whether to stop where the program panics.
    panics: Setting<bool>,
    /// Whether the adapter was asked to.
    sent_panics: bool,
    /// What the adapter calls the breakpoints for that.
    panic: Vec<i64>,
    /// The line to run to, which the adapter stops at once.
    cursor: Option<(PathBuf, usize)>,
    verified: BTreeMap<(PathBuf, usize), Breakpoint>,
    running_thread: Option<i64>,
    pub(super) thread: Option<i64>,
    pub(super) inspection: Inspection,
    panes: Panes,
    /// Said when there are no variables.
    variables_message: String,
    /// What the values in each call were at the stops before this one.
    seen: BTreeMap<Call, Texts>,
    /// What they were in the calls that were looked at during this stop.
    seen_now: BTreeMap<Call, Texts>,
    kept: Option<Kept>,
    /// Whether the adapter takes long, so that the panes say what is missing.
    slow: bool,
    /// The step to make as soon as the last one is shown.
    next: Option<Control>,
    /// Whether the stop came unasked, which leads to the user's own code.
    surprised: bool,
    pub(super) console: Console,
    started: bool,
    acknowledged: bool,
    /// Whether the program has stopped anywhere.
    stopped: bool,
    pub(super) last_output: Option<String>,
}

pub(super) enum Effect {
    None,
    Running,
    Stopped,
    Finished(String),
}

impl Session {
    pub(super) fn new(
        client: Client,
        root: PathBuf,
        start: Command,
        adapter: String,
        panes: Panes,
        panics: Setting<bool>,
    ) -> Result<Self, String> {
        let mut session = Self {
            client,
            root,
            phase: Phase::Starting,
            attached: matches!(start, Command::Attach(_)),
            start: Some(start),
            adapter: adapter.clone(),
            warned_symbols: false,
            pending: BTreeMap::new(),
            initialized: false,
            ready: false,
            configuration_done: false,
            sent: BTreeMap::new(),
            conditional: false,
            counts: false,
            writes_messages: false,
            changes_values: false,
            evaluates_only: false,
            stops_at_functions: false,
            panics,
            sent_panics: false,
            panic: Vec::new(),
            cursor: None,
            verified: BTreeMap::new(),
            running_thread: None,
            thread: None,
            inspection: Inspection::default(),
            panes,
            variables_message: String::new(),
            seen: BTreeMap::new(),
            seen_now: BTreeMap::new(),
            kept: None,
            slow: false,
            next: None,
            surprised: false,
            console: Console::default(),
            started: false,
            acknowledged: false,
            stopped: false,
            last_output: None,
        };
        session.request(
            Command::Initialize(InitializeArguments {
                client_id: Some("retrowork".into()),
                adapter_id: adapter,
                lines_start_at1: Some(true),
                columns_start_at1: Some(true),
                supports_run_in_terminal_request: Some(false),
                supports_variable_paging: Some(true),
                supports_variable_type: Some(true),
                ..Default::default()
            }),
            Pending::Initialize,
        )?;
        Ok(session)
    }

    fn request(&mut self, command: Command, pending: Pending) -> Result<(), String> {
        if self.pending.len() >= 512 {
            return Err("the adapter has too many unanswered requests".into());
        }
        let id = self.client.request(command)?;
        self.pending.insert(id, pending);
        Ok(())
    }

    pub(super) fn update(
        &mut self,
        message: Sendable,
        desired: &Lines,
        cx: &mut CommandContext<'_>,
    ) -> Result<Effect, String> {
        match message {
            Sendable::Response(response) => {
                let effect = self.respond(response, cx)?;
                if self.kept.is_some() && self.phase == Phase::Stopped && !self.loads() {
                    return self.show_now();
                }
                Ok(effect)
            }
            Sendable::Event(event) => self.event(event, desired, cx),
            Sendable::ReverseRequest(_) => {
                Err("the adapter requested an unsupported reverse operation".into())
            }
        }
    }

    /// Lets the panes show the program as it is, and makes the step that the
    /// user asked for meanwhile.
    pub(super) fn show_now(&mut self) -> Result<Effect, String> {
        self.kept = None;
        self.slow = self.loads();
        match self.next.take().filter(|_| self.phase == Phase::Stopped) {
            Some(next) => self.control(next).map(|()| Effect::Running),
            None => Ok(Effect::None),
        }
    }

    /// Whether the panes wait for answers.
    fn loads(&self) -> bool {
        self.pending.values().any(Pending::inspects)
    }

    /// Keeps what the panes show until the next values are here.
    fn keep(&mut self) {
        if self.kept.is_none() && !self.loads() {
            self.kept = Some(Kept {
                stack: self.stack_tree(),
                variables: self.variables_tree(),
                watches: self.watches_tree(),
                places: self.places(),
            });
        }
    }

    fn respond(
        &mut self,
        response: Response,
        cx: &mut CommandContext<'_>,
    ) -> Result<Effect, String> {
        let Some(pending) = self.pending.remove(&response.request_seq) else {
            return Ok(Effect::None);
        };
        if self.phase == Phase::Stopping && !matches!(pending, Pending::Disconnect) {
            return Ok(Effect::None);
        }
        if !response.success {
            let message = response
                .message
                .map(|message| match message {
                    retrowork_platform::dap::responses::ResponseMessage::Error(reason) => reason,
                    other => format!("{other:?}"),
                })
                .unwrap_or_else(|| "the adapter did not give a reason".into());
            return match pending {
                Pending::Control(phase) => {
                    if matches!(self.phase, Phase::Pausing | Phase::Running) {
                        self.phase = phase;
                        self.next = None;
                        if phase == Phase::Stopped {
                            self.inspect_stop(self.running_thread)?;
                        }
                    }
                    cx.shell
                        .set_status(format!("Debug command failed: {message}"));
                    Ok(Effect::None)
                }
                Pending::Breakpoints(file, _) => {
                    cx.shell.output().append(
                        format!("Cannot set breakpoints in {}: {message}", file.display()),
                        Tone::Warning,
                    );
                    Ok(Effect::None)
                }
                Pending::Panics => {
                    let problem = format!("Cannot stop at panics: {message}");
                    cx.shell.output().append(problem, Tone::Warning);
                    Ok(Effect::None)
                }
                Pending::Threads => {
                    cx.shell
                        .set_status(format!("Cannot list threads: {}", bounded(&message)));
                    if self.thread.is_none() {
                        self.inspection.stack_message = "Threads unavailable".into();
                    }
                    Ok(Effect::None)
                }
                Pending::Stack => {
                    self.inspection.stack_message =
                        format!("Cannot inspect stack: {}", bounded(&message));
                    Ok(Effect::None)
                }
                Pending::Scopes => {
                    self.variables_message = format!("Unavailable: {}", bounded(&message));
                    Ok(Effect::None)
                }
                Pending::Values(pane, row) => {
                    self.panes.with(pane, |values| values.fail(&row, &message));
                    Ok(Effect::None)
                }
                Pending::Watch(number) => {
                    (self.panes.watches.borrow_mut()).show(number, Err(message));
                    Ok(Effect::None)
                }
                Pending::SetValue => {
                    (cx.shell).set_status(format!("Cannot set the value: {}", bounded(&message)));
                    Ok(Effect::None)
                }
                Pending::Console => {
                    self.console
                        .add_line(&format!("Error: {message}"), Tone::Error);
                    Ok(Effect::None)
                }
                Pending::Disconnect => {
                    Err(format!("debug adapter could not disconnect: {message}"))
                }
                _ if self.attached => Err(attach_failure(&message)),
                _ => Err(format!("debug launch failed: {message}")),
            };
        }
        match (pending, response.body) {
            (Pending::Initialize, Some(ResponseBody::Initialize(capabilities))) => {
                self.configuration_done =
                    capabilities.supports_configuration_done_request == Some(true);
                self.capabilities(capabilities);
                self.initialized = true;
                let start = self
                    .start
                    .take()
                    .expect("one initialize request per session");
                self.request(start, Pending::Start)?;
            }
            (Pending::Initialize, _) => {
                return Err("the adapter did not return its capabilities".into());
            }
            (Pending::Start, _) => {
                self.acknowledged = true;
                return Ok(self.started_running());
            }
            (Pending::Breakpoints(file, lines), Some(ResponseBody::SetBreakpoints(result))) => {
                for (line, breakpoint) in lines.into_iter().zip(result.breakpoints) {
                    self.verified.insert((file.clone(), line), breakpoint);
                }
            }
            (Pending::Panics, Some(ResponseBody::SetFunctionBreakpoints(result))) => {
                self.panic = result.breakpoints.iter().filter_map(|at| at.id).collect();
            }
            (Pending::Threads, Some(ResponseBody::Threads(result))) => {
                self.inspection.threads = result.threads.into_iter().take(256).collect();
                if self.thread.is_none() {
                    if let Some(thread) = self.inspection.threads.first() {
                        self.select_thread(thread.id)?;
                    } else {
                        self.inspection.stack_message = "No stopped threads reported".into();
                    }
                }
            }
            (Pending::Stack, Some(ResponseBody::StackTrace(result))) => {
                self.inspection.stack_limited = result.stack_frames.len() > MAX_FRAMES
                    || result
                        .total_frames
                        .is_some_and(|total| total > MAX_FRAMES as i64);
                self.inspection.frames = result
                    .stack_frames
                    .into_iter()
                    .take(MAX_FRAMES)
                    .map(|mut frame| {
                        if let Some(source) = &mut frame.source {
                            source.path = source
                                .path
                                .take()
                                .filter(|path| !path.is_empty() && self.root.join(path).is_file());
                        }
                        frame
                    })
                    .collect();
                self.inspection.stack_message = "No stack frames reported".into();
                // A call that has returned is not made again with these values.
                let calls = self.inspection.calls(self.thread);
                (self.seen).retain(|call, _| {
                    Some(call.0) != self.thread || calls.values().any(|shown| shown == call)
                });
                if let Some(frame) = self.first_frame() {
                    self.select_frame(frame, cx)?;
                }
            }
            (Pending::Scopes, Some(ResponseBody::Scopes(result))) => {
                self.variables_message = "This function has no arguments or locals".into();
                let pane = Pane::Variables;
                let fetches = (self.panes).with(pane, |values| values.show_scopes(result.scopes));
                self.fetch(pane, fetches);
            }
            (Pending::Values(pane, row), Some(ResponseBody::Variables(result))) => {
                let variables = result.variables;
                let fetches = (self.panes).with(pane, |values| values.show_below(&row, variables));
                self.fetch(pane, fetches);
            }
            (Pending::Watch(number), Some(ResponseBody::Evaluate(result))) => {
                let fetch = (self.panes.watches.borrow_mut()).show(number, Ok(reading(result)));
                self.fetch(Pane::Watches, fetch);
            }
            (Pending::SetValue, _) => self.read_again()?,
            (Pending::Console, Some(ResponseBody::Evaluate(result))) => {
                let result = reading(result).summary();
                self.console.add_line(&result, Tone::Normal);
                self.read_again()?;
            }
            _ => {}
        }
        Ok(Effect::None)
    }

    fn event(
        &mut self,
        event: Event,
        desired: &Lines,
        cx: &mut CommandContext<'_>,
    ) -> Result<Effect, String> {
        match event {
            Event::Exited(event) => {
                self.explain_no_stop();
                return Ok(Effect::Finished(format!(
                    "Debug program exited with status {}",
                    event.exit_code
                )));
            }
            Event::Terminated(_) => {
                self.explain_no_stop();
                return Ok(Effect::Finished("Debug program terminated".into()));
            }
            _ if self.phase == Phase::Stopping => return Ok(Effect::None),
            Event::Initialized if self.initialized && !self.ready => {
                self.ready = true;
                self.sync_breakpoints(desired)?;
                if self.configuration_done {
                    self.request(Command::ConfigurationDone, Pending::Configure)?;
                }
            }
            Event::Process(event) => {
                if let Some(pid) = event.system_process_id {
                    cx.shell
                        .trace_mut()
                        .record("debug.process", pid.to_string());
                }
                self.started = true;
                return Ok(self.started_running());
            }
            Event::Thread(event) if matches!(event.reason, ThreadEventReason::Started) => {
                self.running_thread.get_or_insert(event.thread_id);
                self.started = true;
                return Ok(self.started_running());
            }
            Event::Capabilities(event) => {
                self.capabilities(event.capabilities);
                self.sync_breakpoints(desired)?;
            }
            Event::Continued(event) => {
                if event.thread_id > 0 {
                    self.running_thread = Some(event.thread_id);
                }
                match self.phase {
                    Phase::Starting => {
                        self.started = true;
                        return Ok(self.started_running());
                    }
                    Phase::Stopped => {
                        self.go_on();
                        return Ok(Effect::Running);
                    }
                    _ => {}
                }
            }
            Event::Stopped(event) => {
                self.pending
                    .retain(|_, pending| !matches!(pending, Pending::Control(_)));
                self.keep();
                self.phase = Phase::Stopped;
                self.stopped = true;
                self.cursor = None;
                let stepped = matches!(event.reason, StoppedEventReason::Step);
                if !stepped {
                    self.next = None;
                }
                let hit = event.hit_breakpoint_ids.unwrap_or_default();
                let panicked = hit.iter().any(|id| self.panic.contains(id));
                self.surprised = panicked
                    || !matches!(
                        event.reason,
                        StoppedEventReason::Step
                            | StoppedEventReason::Breakpoint
                            | StoppedEventReason::Entry
                    );
                self.inspect_stop(event.thread_id.filter(|&id| id > 0))?;
                let reason = event.description.unwrap_or_else(|| match event.reason {
                    _ if panicked => "Panic".into(),
                    StoppedEventReason::String(reason) if self.attached && reason == "attach" => {
                        "Attached to process".into()
                    }
                    reason => format!("{reason:?}"),
                });
                cx.shell.set_status(format!("Debugger stopped: {reason}"));
                cx.shell.trace_mut().record("debug.stopped", reason);
                return Ok(Effect::Stopped);
            }
            Event::Breakpoint(event) => {
                if let Some(id) = event.breakpoint.id {
                    for breakpoint in self
                        .verified
                        .values_mut()
                        .filter(|breakpoint| breakpoint.id == Some(id))
                    {
                        *breakpoint = event.breakpoint.clone();
                        if matches!(event.reason, BreakpointEventReason::Removed) {
                            breakpoint.verified = false;
                        }
                    }
                }
            }
            Event::Output(event) => {
                if matches!(event.category, Some(OutputEventCategory::Telemetry)) {
                    return Ok(Effect::None);
                }
                let output = bounded(&event.output);
                if self.phase == Phase::Starting {
                    self.last_output = Some(output.trim().into());
                }
                // Until the program is there, an adapter writes about itself, such as
                // that it does not know the places of the breakpoints yet.
                if !self.acknowledged {
                    return Ok(Effect::None);
                }
                if let Some(message) = event.data.as_ref().and_then(console::message) {
                    self.console.add_line(&message, Tone::Info);
                    return Ok(Effect::None);
                }
                self.console.output(event.category, &event.output);
                if !output.trim().is_empty() {
                    cx.shell.output().append(output, Tone::Normal);
                }
            }
            _ => {}
        }
        Ok(Effect::None)
    }

    fn started_running(&mut self) -> Effect {
        if self.phase == Phase::Starting && self.acknowledged && self.started {
            self.phase = Phase::Running;
            Effect::Running
        } else {
            Effect::None
        }
    }

    fn capabilities(&mut self, capabilities: Capabilities) {
        if let Some(supported) = capabilities.supports_conditional_breakpoints {
            self.conditional = supported;
        }
        if let Some(supported) = capabilities.supports_hit_conditional_breakpoints {
            self.counts = supported;
        }
        if let Some(supported) = capabilities.supports_log_points {
            self.writes_messages = supported;
        }
        if let Some(supported) = capabilities.supports_set_variable {
            self.changes_values = supported;
        }
        if let Some(supported) = capabilities.supports_evaluate_for_hovers {
            self.evaluates_only = supported;
        }
        if let Some(supported) = capabilities.supports_function_breakpoints {
            self.stops_at_functions = supported;
        }
    }

    /// Marks the program as running. What is shown stays for a moment.
    fn go_on(&mut self) {
        self.keep();
        self.clear_stop();
        self.seen.append(&mut self.seen_now);
        self.phase = Phase::Running;
    }

    // Keep request IDs for the active stop only. A delayed response can carry
    // the same frame or variable reference as a newer stop.
    fn clear_stop(&mut self) {
        self.pending
            .retain(|_, pending| !matches!(pending, Pending::Threads | Pending::Stack));
        self.clear_frame();
        self.inspection = Inspection::default();
        self.thread = None;
    }

    /// Forgets the selected frame with its values, and remembers what they were.
    fn clear_frame(&mut self) {
        self.pending.retain(|_, pending| {
            !matches!(
                pending,
                Pending::Scopes | Pending::Values(..) | Pending::Watch(_) | Pending::SetValue
            )
        });
        let frame = self.inspection.frame.take();
        let mut calls = self.inspection.calls(self.thread);
        if let Some(call) = frame.and_then(|frame| calls.remove(&frame)) {
            self.seen_now.insert(call, self.panes.texts());
        }
        self.panes.clear();
        self.variables_message = "Select a call to see its variables".into();
    }

    fn inspect_stop(&mut self, thread: Option<i64>) -> Result<(), String> {
        self.clear_stop();
        self.inspection.stack_message = "Loading threads…".into();
        self.request(Command::Threads, Pending::Threads)?;
        if let Some(thread) = thread {
            self.select_thread(thread)?;
        }
        Ok(())
    }

    /// The frame to show first: the top one, or after a stop that came unasked
    /// the topmost one in the user's own project.
    fn first_frame(&self) -> Option<i64> {
        let frames = &self.inspection.frames;
        let own = |frame: &&StackFrame| {
            (self.source_of(frame)).is_some_and(|(file, _)| file.starts_with(&self.root))
        };
        (frames.iter().find(own))
            .filter(|_| self.surprised)
            .or(frames.first())
            .map(|frame| frame.id)
    }

    /// The file and the line of `frame`, if its source is known.
    fn source_of(&self, frame: &StackFrame) -> Option<(PathBuf, usize)> {
        let path = frame.source.as_ref()?.path.as_deref();
        let line = usize::try_from(frame.line).ok().filter(|line| *line > 0)?;
        let path = path.filter(|path| !path.is_empty())?;
        Some((self.root.join(path), line))
    }

    /// The lines where the program stands: that of the top frame, and that of
    /// the selected one if it is another line.
    pub(super) fn places(&self) -> Vec<Place> {
        if let Some(kept) = self.kept_stack() {
            return kept.places.clone();
        }
        let frames = self.inspection.frames.iter().enumerate();
        let shown =
            frames.filter(|(at, frame)| *at == 0 || self.inspection.frame == Some(frame.id));
        let mut places: Vec<_> = shown
            .filter_map(|(at, frame)| {
                let (file, line) = self.source_of(frame)?;
                let next = at == 0;
                Some(Place { file, line, next })
            })
            .collect();
        places.dedup_by(|place, first| place.line == first.line && place.file == first.file);
        places
    }

    /// The stack that was shown before, until the next one is here.
    fn kept_stack(&self) -> Option<&Kept> {
        (self.kept.as_ref()).filter(|_| self.inspection.frames.is_empty())
    }

    /// The threads, with the calls of the selected one.
    pub(super) fn stack_tree(&self) -> TreeModel {
        match self.kept_stack() {
            Some(kept) => kept.stack.clone(),
            None if self.phase == Phase::Stopped => self.inspection.stack(self.thread, &self.root),
            None => running(),
        }
    }

    /// The arguments and locals of the selected frame.
    pub(super) fn variables_tree(&self) -> TreeModel {
        match &self.kept {
            Some(kept) => kept.variables.clone(),
            None if self.phase == Phase::Stopped => {
                let variables = self.panes.variables.borrow();
                TreeModel {
                    roots: variables.nodes(self.slow),
                    selected: variables.selected.clone(),
                    empty_hint: self.variables_message.clone(),
                    ..TreeModel::default()
                }
            }
            None => running(),
        }
    }

    /// The watches with their values in the selected frame.
    pub(super) fn watches_tree(&self) -> TreeModel {
        match &self.kept {
            Some(kept) => kept.watches.clone(),
            None => self.panes.watches.borrow().tree(self.slow),
        }
    }

    /// Whether the panes still show earlier values. Their rows stand for
    /// nothing any more.
    pub(super) fn shows_the_past(&self) -> bool {
        self.kept.is_some()
    }

    pub(super) fn select_thread(&mut self, thread: i64) -> Result<(), String> {
        self.keep();
        self.pending
            .retain(|_, pending| !matches!(pending, Pending::Stack));
        self.clear_frame();
        self.thread = Some(thread);
        self.inspection.frames.clear();
        self.inspection.stack_limited = false;
        self.inspection.stack_message = "Loading stack…".into();
        self.request(
            Command::StackTrace(StackTraceArguments {
                thread_id: thread,
                start_frame: Some(0),
                // Some adapters omit the total. One extra frame detects truncation.
                levels: Some((MAX_FRAMES + 1) as i64),
                ..Default::default()
            }),
            Pending::Stack,
        )
    }

    pub(super) fn has_frame(&self, id: i64) -> bool {
        self.inspection.frames.iter().any(|frame| frame.id == id)
    }

    pub(super) fn select_frame(
        &mut self,
        id: i64,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), String> {
        let shown = self.inspection.frame == Some(id);
        if !shown {
            self.keep();
            self.clear_frame();
        }
        let Some(frame) = self.inspection.frames.iter().find(|frame| frame.id == id) else {
            return Err("frame is no longer available".into());
        };
        self.inspection.frame = Some(id);
        self.inspection.stack_message.clear();
        if self.attached && frame.line <= 0 {
            self.inspection.stack_message = SOURCE_UNAVAILABLE.into();
            if !self.warned_symbols {
                self.warned_symbols = true;
                cx.shell.output().append(SOURCE_UNAVAILABLE, Tone::Warning);
                cx.shell
                    .trace_mut()
                    .record("debug.source-unavailable", SOURCE_UNAVAILABLE);
            }
        }
        if let Some((file, line)) = self.source_of(frame) {
            retrowork_editor::open_source(cx.shell, &file, TextPoint::new(line, 1));
            cx.shell
                .trace_mut()
                .record("debug.location", format!("{}:{line}", file.display()));
        }
        cx.shell.trace_mut().record("debug.frame", id.to_string());
        if shown {
            return Ok(());
        }
        let call = self.inspection.calls(self.thread).remove(&id);
        let before = call.and_then(|call| self.seen.get(&call).cloned());
        self.inspect(id, before.unwrap_or_default())
    }

    /// Asks for the variables and the watches in the call `frame`, which had the
    /// values `before`.
    fn inspect(&mut self, frame: i64, before: Texts) -> Result<(), String> {
        self.panes.clear();
        self.panes.remember(before);
        self.variables_message = "Loading variables…".into();
        self.request(
            Command::Scopes(ScopesArguments { frame_id: frame }),
            Pending::Scopes,
        )?;
        let watches = self.panes.watches.borrow().numbers();
        for watch in watches {
            self.evaluate_watch(watch);
        }
        Ok(())
    }

    /// The selected variable, if another value can be put there now.
    pub(super) fn settable(&self) -> Result<Slot, String> {
        if !self.changes_values {
            return Err("this debugger cannot change values".into());
        }
        if self.phase != Phase::Stopped || self.shows_the_past() {
            return Err("pause the program first".into());
        }
        self.panes.variables.borrow().chosen_slot()
    }

    /// Puts the value of the expression `value` into `slot`.
    pub(super) fn set_value(&mut self, slot: Slot, value: String) -> Result<(), String> {
        self.request(
            Command::SetVariable(SetVariableArguments {
                variables_reference: slot.container,
                name: slot.name,
                value,
                format: None,
            }),
            Pending::SetValue,
        )
    }

    /// Asks the adapter for the values below rows of `pane`.
    fn fetch(&mut self, pane: Pane, fetches: impl IntoIterator<Item = Fetch>) {
        for fetch in fetches {
            let request = Command::Variables(VariablesArguments {
                variables_reference: fetch.reference,
                count: i64::try_from(fetch.count).ok(),
                ..Default::default()
            });
            let sent = self.request(request, Pending::Values(pane, fetch.row.clone()));
            if let Err(problem) = sent {
                (self.panes).with(pane, |values| values.fail(&fetch.row, &problem));
            }
        }
    }

    /// Reads the values again after one of them may have changed. Others can
    /// depend on it, such as those of the watches.
    fn read_again(&mut self) -> Result<(), String> {
        let Some(frame) = self.inspection.frame else {
            return Ok(());
        };
        self.keep();
        self.inspect(frame, self.panes.texts())
    }

    /// Opens or closes the row `id` of `pane`, or shows more of its values.
    pub(super) fn toggle(&mut self, pane: Pane, id: &str) {
        let fetch = self.panes.with(pane, |values| values.toggle(id));
        self.fetch(pane, fetch);
    }

    /// Finds out what the watch `number` is in the selected frame.
    pub(super) fn evaluate_watch(&mut self, number: u64) {
        let expression = self.panes.watches.borrow().expression(number).cloned();
        let (Some(frame), Some(expression)) = (self.inspection.frame, expression) else {
            return;
        };
        // A function that a watch calls would run at every stop, and the program
        // stops again after it.
        let context = if self.evaluates_only {
            EvaluateArgumentsContext::Hover
        } else {
            EvaluateArgumentsContext::Watch
        };
        if let Err(problem) = self.evaluate(frame, expression, context, Pending::Watch(number)) {
            (self.panes.watches.borrow_mut()).show(number, Err(problem));
        }
    }

    pub(super) fn evaluate_console(&mut self, expression: String) -> Result<(), String> {
        let frame = self
            .inspection
            .frame
            .ok_or("select a stopped stack frame first")?;
        self.evaluate(
            frame,
            expression.clone(),
            EvaluateArgumentsContext::Variables,
            Pending::Console,
        )?;
        self.console
            .add_line(&format!("> {expression}"), Tone::Info);
        Ok(())
    }

    fn evaluate(
        &mut self,
        frame: i64,
        expression: String,
        context: EvaluateArgumentsContext,
        pending: Pending,
    ) -> Result<(), String> {
        self.request(
            Command::Evaluate(EvaluateArguments {
                expression,
                frame_id: Some(frame),
                context: Some(context),
                format: None,
            }),
            pending,
        )
    }

    pub(super) fn sync_breakpoints(&mut self, desired: &Lines) -> Result<(), String> {
        if !self.ready || self.phase == Phase::Stopping {
            return Ok(());
        }
        self.sync_panics()?;
        let cursor = self.cursor.clone();
        let files: BTreeSet<_> = (self.sent.keys())
            .chain(desired.keys())
            .chain(cursor.as_ref().map(|(file, _)| file))
            .cloned()
            .collect();
        for file in files {
            let Some(path) = file.to_str() else { continue };
            let wanted: BTreeMap<_, _> = (desired.get(&file).into_iter().flatten())
                .filter(|(_, breakpoint)| !breakpoint.off)
                .map(|(&line, breakpoint)| (line, breakpoint.clone()))
                .chain(
                    (cursor.iter())
                        .filter(|(target, _)| *target == file)
                        .map(|(_, line)| (*line, Wanted::default())),
                )
                .collect();
            if self.sent.get(&file).unwrap_or(&BTreeMap::new()) == &wanted {
                continue;
            }
            let breakpoints = (wanted.iter())
                .filter_map(|(&line, breakpoint)| self.request_for(line, breakpoint))
                .collect();
            let lines = wanted.keys().copied().collect();
            self.pending.retain(
                |_, request| !matches!(request, Pending::Breakpoints(path, _) if path == &file),
            );
            self.request(
                Command::SetBreakpoints(SetBreakpointsArguments {
                    source: Source {
                        path: Some(path.into()),
                        ..Default::default()
                    },
                    breakpoints: Some(breakpoints),
                    ..Default::default()
                }),
                Pending::Breakpoints(file.clone(), lines),
            )?;
            self.verified.retain(|(path, _), _| path != &file);
            if wanted.is_empty() {
                self.sent.remove(&file);
            } else {
                self.sent.insert(file, wanted);
            }
        }
        Ok(())
    }

    /// What the adapter is asked for, as far as it can do that.
    fn request_for(&self, line: usize, breakpoint: &Wanted) -> Option<SourceBreakpoint> {
        let condition = breakpoint.condition.clone();
        let message = breakpoint.message.as_ref();
        Some(SourceBreakpoint {
            line: i64::try_from(line).ok()?,
            condition: condition.filter(|_| self.conditional),
            hit_condition: (self.counts && breakpoint.skip > 0)
                .then(|| adapter::after(&self.adapter, breakpoint.skip)),
            log_message: (message.filter(|_| self.writes_messages))
                .map(|message| format!("{message}\n")),
            ..Default::default()
        })
    }

    /// Asks the adapter to stop where the program panics, or not to any more.
    fn sync_panics(&mut self) -> Result<(), String> {
        let wanted = self.stops_at_functions && self.panics.get();
        if wanted == self.sent_panics {
            return Ok(());
        }
        self.sent_panics = wanted;
        self.panic.clear();
        let functions = if wanted { &PANIC[..] } else { &[] };
        let breakpoints = (functions.iter())
            .map(|&name| FunctionBreakpoint {
                name: name.into(),
                ..FunctionBreakpoint::default()
            })
            .collect();
        self.request(
            Command::SetFunctionBreakpoints(SetFunctionBreakpointsArguments { breakpoints }),
            Pending::Panics,
        )
    }

    /// Lets the program go on until it reaches `line` of `file`, or another
    /// breakpoint first.
    pub(super) fn run_to(
        &mut self,
        file: PathBuf,
        line: usize,
        desired: &Lines,
    ) -> Result<(), String> {
        if self.shows_the_past() || !self.permits(Control::Continue) {
            return Err("pause the program first".into());
        }
        self.cursor = Some((file, line));
        self.sync_breakpoints(desired)?;
        self.control(Control::Continue)
    }

    /// What the debugger makes of the breakpoint on `line`.
    pub(super) fn uses(&self, file: &Path, line: usize) -> Use {
        let answer = self.verified.get(&(file.to_owned(), line));
        match answer {
            Some(breakpoint) if breakpoint.verified => Use::Placed,
            _ => Use::Refused,
        }
    }

    /// Why the debugger cannot use `breakpoint` as it is, if that is known.
    pub(super) fn problem(&self, file: &Path, line: usize, breakpoint: &Wanted) -> Option<String> {
        let missing = [
            (
                breakpoint.condition.is_some() && !self.conditional,
                "This debugger cannot check conditions.",
            ),
            (
                breakpoint.skip > 0 && !self.counts,
                "This debugger cannot count how often a breakpoint is passed.",
            ),
            (
                breakpoint.message.is_some() && !self.writes_messages,
                "This debugger cannot write messages, so the program stops.",
            ),
        ];
        if let Some((_, reason)) = missing.iter().find(|(is_missing, _)| *is_missing) {
            return Some((*reason).into());
        }
        let answer = (self.verified.get(&(file.to_owned(), line)))
            .filter(|answer| !answer.verified && self.phase != Phase::Starting)?;
        Some(match &answer.message {
            Some(reason) => format!("The debugger cannot use it: {}", bounded(reason)),
            None => "The debugger has found no code of the program in this line.".into(),
        })
    }

    /// Says which breakpoints the program has no code for when it has ended
    /// without a stop, as the marks in the editor tell that only while it runs.
    fn explain_no_stop(&mut self) {
        if self.stopped || self.phase == Phase::Stopping {
            return;
        }
        let mut places: Vec<_> = (self.verified.iter())
            .filter(|(_, answer)| !answer.verified)
            .map(|((file, line), _)| {
                let file = file.strip_prefix(&self.root).unwrap_or(file);
                format!("{}:{line}", file.display())
            })
            .collect();
        if places.is_empty() {
            return;
        }
        let more = places.len().saturating_sub(MOST_NAMED);
        places.truncate(MOST_NAMED);
        let mut text = format!(
            "The program did not stop. It has no code for the breakpoints at {}",
            places.join(", ")
        );
        if more > 0 {
            text.push_str(&format!(" and {more} more"));
        }
        self.console.add_line(&text, Tone::Warning);
    }

    pub(super) fn permits(&self, control: Control) -> bool {
        match control {
            Control::Stop => self.phase != Phase::Stopping,
            // A step is over soon, so nothing changes for it.
            Control::Pause => {
                self.phase == Phase::Running && self.running_thread.is_some() && self.kept.is_none()
            }
            _ => self.kept.is_some() || self.phase == Phase::Stopped && self.thread.is_some(),
        }
    }

    pub(super) fn control(&mut self, control: Control) -> Result<(), String> {
        if !self.permits(control) {
            return Err("the debugger is not in the required state".into());
        }
        if self.kept.is_some() && !matches!(control, Control::Stop) {
            self.next = Some(control);
            return Ok(());
        }
        if matches!(control, Control::Stop) {
            // Teardown still has a deadline if the queue cannot accept disconnect.
            let _ = self.request(
                Command::Disconnect(DisconnectArguments {
                    terminate_debuggee: Some(!self.attached),
                    ..Default::default()
                }),
                Pending::Disconnect,
            );
            self.phase = Phase::Stopping;
            self.kept = None;
            self.clear_stop();
            return Ok(());
        }
        let thread_id = if matches!(control, Control::Pause) {
            self.running_thread
        } else {
            self.thread
        }
        .expect("execution controls need a thread");
        let command = match control {
            Control::Continue => Command::Continue(ContinueArguments {
                thread_id,
                ..Default::default()
            }),
            Control::Pause => Command::Pause(PauseArguments { thread_id }),
            Control::Over => Command::Next(NextArguments {
                thread_id,
                ..Default::default()
            }),
            Control::Into => Command::StepIn(StepInArguments {
                thread_id,
                ..Default::default()
            }),
            Control::Out => Command::StepOut(StepOutArguments {
                thread_id,
                ..Default::default()
            }),
            Control::Stop => unreachable!(),
        };
        self.request(command, Pending::Control(self.phase))?;
        if matches!(control, Control::Pause) {
            self.phase = Phase::Pausing;
        } else {
            self.running_thread = Some(thread_id);
            self.go_on();
        }
        Ok(())
    }
}

/// What a pane says while there is nothing to look at.
fn running() -> TreeModel {
    TreeModel {
        empty_hint: "The program is running. Pause it to look at its values.".into(),
        ..TreeModel::default()
    }
}

/// What the adapter found for an expression.
fn reading(result: EvaluateResponse) -> Reading {
    Reading {
        text: result.result,
        type_name: result.type_field,
        reference: result.variables_reference,
    }
}

const SOURCE_UNAVAILABLE: &str = "No source line for this frame. If debug symbols are missing, rebuild with debug symbols and stripping disabled, restart the process, and reattach.";

fn attach_failure(message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    if lower.contains("no such process") {
        format!(
            "The process exited. Reopen Attach to Process and select a live process.\n{message}"
        )
    } else if lower.contains("not permitted")
        || lower.contains("permission denied")
        || lower.contains("ptrace")
    {
        format!(
            "Linux denied debugger access (ptrace). Launch under the debugger or ask your administrator.\n{message}"
        )
    } else {
        format!("Debug attach failed: {message}")
    }
}

#[cfg(test)]
mod attach_tests {
    use super::*;

    #[test]
    fn attach_errors_keep_the_cause_and_offer_a_recovery() {
        let denied = attach_failure("ptrace: Operation not permitted");
        assert!(denied.contains("Operation not permitted") && denied.contains("administrator"));
        assert!(attach_failure("No such process").contains("select a live process"));
        assert_eq!(
            attach_failure("adapter error"),
            "Debug attach failed: adapter error"
        );
    }
}
