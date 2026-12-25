//! Turns adapter events and responses into one active source-debugging session.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use retrowork_platform::{
    CommandContext, TextPoint, Tone,
    dap::{
        Client, Sendable,
        events::Event,
        requests::*,
        responses::{Response, ResponseBody},
        types::*,
    },
};

use super::{
    Control,
    breakpoints::{self, Lines},
    console::Console,
    inspection::{Inspection, MAX_CHILDREN, bounded, value_summary},
};

const MAX_FRAMES: usize = 256;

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
    Threads,
    Stack,
    Scopes,
    Variables(usize),
    Watch(u64),
    Console,
    Control(Phase),
    Disconnect,
}

/// One connection and its in-flight requests. The Debugger owns its generation.
pub(super) struct Session {
    pub(super) client: Client,
    pub(super) root: PathBuf,
    pub(super) phase: Phase,
    pub(super) location: Option<(PathBuf, usize)>,
    start: Option<Command>,
    pub(super) attached: bool,
    warned_symbols: bool,
    pending: BTreeMap<i64, Pending>,
    initialized: bool,
    ready: bool,
    configuration_done: bool,
    sent: BTreeMap<PathBuf, BTreeMap<usize, Rules>>,
    rules: BTreeMap<(PathBuf, usize), Rules>,
    pub(super) conditional: bool,
    pub(super) hit_conditional: bool,
    verified: BTreeMap<(PathBuf, usize), Breakpoint>,
    running_thread: Option<i64>,
    pub(super) thread: Option<i64>,
    pub(super) inspection: Inspection,
    pub(super) watches: BTreeMap<u64, Watch>,
    pub(super) console: Console,
    next_watch: u64,
    pub(super) selected_watch: Option<u64>,
    started: bool,
    acknowledged: bool,
    pub(super) last_output: Option<String>,
}

/// Session-local conditions attached to existing source breakpoints.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Rules {
    condition: Option<String>,
    hit: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
    Condition,
    Hit,
}

pub(super) struct Watch {
    pub expression: String,
    pub result: String,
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
    ) -> Result<Self, String> {
        let mut session = Self {
            client,
            root,
            phase: Phase::Starting,
            location: None,
            attached: matches!(start, Command::Attach(_)),
            start: Some(start),
            warned_symbols: false,
            pending: BTreeMap::new(),
            initialized: false,
            ready: false,
            configuration_done: false,
            sent: BTreeMap::new(),
            rules: BTreeMap::new(),
            conditional: false,
            hit_conditional: false,
            verified: BTreeMap::new(),
            running_thread: None,
            thread: None,
            inspection: Inspection::default(),
            watches: BTreeMap::new(),
            console: Console::default(),
            next_watch: 0,
            selected_watch: None,
            started: false,
            acknowledged: false,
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
            Sendable::Response(response) => self.respond(response, cx),
            Sendable::Event(event) => self.event(event, desired, cx),
            Sendable::ReverseRequest(_) => {
                Err("the adapter requested an unsupported reverse operation".into())
            }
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
                    self.inspection.values.message = format!("Unavailable: {}", bounded(&message));
                    Ok(Effect::None)
                }
                Pending::Variables(key) => {
                    self.inspection.values.failed(key, message);
                    Ok(Effect::None)
                }
                Pending::Watch(id) => {
                    if let Some(watch) = self.watches.get_mut(&id) {
                        watch.result = format!("Error: {}", bounded(&message));
                    }
                    Ok(Effect::None)
                }
                Pending::Console => {
                    self.console
                        .evaluation(&format!("Error: {message}"), Tone::Error);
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
                if let Some(frame) = self.inspection.frames.first() {
                    self.select_frame(frame.id, cx)?;
                }
            }
            (Pending::Scopes, Some(ResponseBody::Scopes(result))) => {
                for key in self.inspection.values.scopes(result.scopes) {
                    self.toggle_value(key);
                }
            }
            (Pending::Variables(key), Some(ResponseBody::Variables(result))) => {
                self.inspection.values.loaded(key, result.variables);
            }
            (Pending::Watch(id), Some(ResponseBody::Evaluate(result))) => {
                if let Some(watch) = self.watches.get_mut(&id) {
                    watch.result = value_summary(
                        &result.result,
                        result.variables_reference,
                        result.type_field.as_deref(),
                    );
                }
            }
            (Pending::Console, Some(ResponseBody::Evaluate(result))) => {
                self.console.evaluation(
                    &value_summary(
                        &result.result,
                        result.variables_reference,
                        result.type_field.as_deref(),
                    ),
                    Tone::Normal,
                );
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
                return Ok(Effect::Finished(format!(
                    "Debug program exited with status {}",
                    event.exit_code
                )));
            }
            Event::Terminated(_) => return Ok(Effect::Finished("Debug program terminated".into())),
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
                        self.phase = Phase::Running;
                        self.clear_stop();
                        return Ok(Effect::Running);
                    }
                    _ => {}
                }
            }
            Event::Stopped(event) => {
                self.pending
                    .retain(|_, pending| !matches!(pending, Pending::Control(_)));
                self.phase = Phase::Stopped;
                self.inspect_stop(event.thread_id.filter(|&id| id > 0))?;
                let reason = event.description.unwrap_or_else(|| match event.reason {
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
                self.console.output(event.category, &event.output);
                let output = bounded(&event.output);
                if self.phase == Phase::Starting {
                    self.last_output = Some(output.trim().into());
                }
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
            self.hit_conditional = supported;
        }
    }

    // Keep request IDs for the active stop only. A delayed response can carry
    // the same frame or variable reference as a newer stop.
    fn clear_stop(&mut self) {
        self.pending
            .retain(|_, pending| !matches!(pending, Pending::Threads | Pending::Stack));
        self.clear_frame();
        self.inspection = Inspection::default();
        self.location = None;
        self.thread = None;
    }

    fn clear_frame(&mut self) {
        self.pending.retain(|_, pending| {
            !matches!(
                pending,
                Pending::Scopes | Pending::Variables(_) | Pending::Watch(_) | Pending::Console
            )
        });
        self.inspection.frame = None;
        self.inspection.values = Default::default();
        self.inspection.values.message = "Select a stopped frame to inspect its variables".into();
        for watch in self.watches.values_mut() {
            watch.result.clear();
        }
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

    pub(super) fn select_thread(&mut self, thread: i64) -> Result<(), String> {
        self.pending
            .retain(|_, pending| !matches!(pending, Pending::Stack));
        self.clear_frame();
        self.thread = Some(thread);
        self.location = None;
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

    pub(super) fn select_frame(
        &mut self,
        id: i64,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), String> {
        let shown = self.inspection.frame == Some(id);
        if !shown {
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
        let location = frame
            .source
            .as_ref()
            .and_then(|source| source.path.as_deref())
            .filter(|path| !path.is_empty())
            .zip(usize::try_from(frame.line).ok().filter(|&line| line > 0))
            .map(|(file, line)| (self.root.join(file), line));
        if let Some((file, line)) = &location {
            retrowork_editor::open_source(cx.shell, file, TextPoint::new(*line, 1));
            cx.shell
                .trace_mut()
                .record("debug.location", format!("{}:{line}", file.display()));
        }
        if self
            .inspection
            .frames
            .first()
            .is_some_and(|top| top.id == id)
        {
            self.location = location;
        }
        cx.shell.trace_mut().record("debug.frame", id.to_string());
        if shown {
            return Ok(());
        }
        self.inspection.values.message = "Loading variables…".into();
        self.request(
            Command::Scopes(ScopesArguments { frame_id: id }),
            Pending::Scopes,
        )?;
        for id in self.watches.keys().copied().collect::<Vec<_>>() {
            self.evaluate_watch(id);
        }
        Ok(())
    }

    pub(super) fn toggle_value(&mut self, key: usize) {
        let Some(reference) = self.inspection.values.toggle(key) else {
            return;
        };
        if self
            .pending
            .values()
            .any(|pending| matches!(pending, Pending::Variables(id) if *id == key))
        {
            return;
        }
        if let Err(error) = self.request(
            Command::Variables(VariablesArguments {
                variables_reference: reference,
                count: Some(MAX_CHILDREN as i64 + 1),
                ..Default::default()
            }),
            Pending::Variables(key),
        ) {
            self.inspection.values.failed(key, error);
        }
    }

    pub(super) fn save_watch(&mut self, id: Option<u64>, expression: String) -> Result<(), String> {
        let id = if let Some(id) = id {
            if !self.watches.contains_key(&id) {
                return Err("watch is no longer available".into());
            }
            self.remove_watch(id);
            id
        } else {
            if self.watches.len() >= 32 {
                return Err("the watch limit has been reached".into());
            }
            self.next_watch += 1;
            self.next_watch
        };
        self.watches.insert(
            id,
            Watch {
                expression,
                result: String::new(),
            },
        );
        self.evaluate_watch(id);
        Ok(())
    }

    pub(super) fn remove_watch(&mut self, id: u64) {
        self.pending
            .retain(|_, pending| !matches!(pending, Pending::Watch(key) if *key == id));
        self.watches.remove(&id);
    }

    fn evaluate_watch(&mut self, id: u64) {
        let Some(frame) = self.inspection.frame else {
            return;
        };
        let watch = self.watches.get_mut(&id).expect("existing watch");
        watch.result = "Evaluating…".into();
        let expression = watch.expression.clone();
        if let Err(error) = self.evaluate(
            frame,
            expression,
            EvaluateArgumentsContext::Watch,
            Pending::Watch(id),
        ) {
            self.watches.get_mut(&id).expect("existing watch").result = format!("Error: {error}");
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
            .evaluation(&format!("> {expression}"), Tone::Info);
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

    pub(super) fn rule(&self, file: &Path, line: usize, rule: Rule) -> Option<&str> {
        let rules = self.rules.get(&(file.to_owned(), line))?;
        match rule {
            Rule::Condition => rules.condition.as_deref(),
            Rule::Hit => rules.hit.as_deref(),
        }
    }

    pub(super) fn set_rule(
        &mut self,
        file: PathBuf,
        line: usize,
        rule: Rule,
        value: Option<String>,
    ) {
        let rules = self.rules.entry((file, line)).or_default();
        match rule {
            Rule::Condition => rules.condition = value,
            Rule::Hit => rules.hit = value,
        }
    }

    /// A rule belongs to the source line it was configured against.
    pub(super) fn forget_edited_rules(&mut self, files: &[PathBuf]) {
        if !files.is_empty() {
            self.rules.retain(|(file, _), _| !files.contains(file));
        }
    }

    pub(super) fn sync_breakpoints(&mut self, desired: &Lines) -> Result<(), String> {
        if !self.ready || self.phase == Phase::Stopping {
            return Ok(());
        }
        self.rules
            .retain(|(file, line), _| desired.get(file).is_some_and(|lines| lines.contains(line)));
        let files: BTreeSet<_> = self.sent.keys().chain(desired.keys()).cloned().collect();
        for file in files {
            let Some(path) = file.to_str() else { continue };
            let rules: BTreeMap<_, _> = desired
                .get(&file)
                .into_iter()
                .flatten()
                .map(|&line| {
                    let mut rules = self
                        .rules
                        .get(&(file.clone(), line))
                        .cloned()
                        .unwrap_or_default();
                    if !self.conditional {
                        rules.condition = None;
                    }
                    if !self.hit_conditional {
                        rules.hit = None;
                    }
                    (line, rules)
                })
                .collect();
            if self.sent.get(&file) == Some(&rules) {
                continue;
            }
            let breakpoints = rules
                .iter()
                .filter_map(|(&line, rules)| {
                    Some(SourceBreakpoint {
                        line: i64::try_from(line).ok()?,
                        condition: rules.condition.clone(),
                        hit_condition: rules.hit.clone(),
                        ..Default::default()
                    })
                })
                .collect();
            let lines = rules.keys().copied().collect();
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
            if rules.is_empty() {
                self.sent.remove(&file);
            } else {
                self.sent.insert(file, rules);
            }
        }
        Ok(())
    }

    pub(super) fn description(&self, file: &Path, line: usize) -> &'static str {
        if self
            .verified
            .get(&(file.to_owned(), line))
            .is_some_and(|breakpoint| breakpoint.verified)
        {
            breakpoints::VERIFIED
        } else {
            breakpoints::UNVERIFIED
        }
    }

    pub(super) fn permits(&self, control: Control) -> bool {
        match control {
            Control::Stop => self.phase != Phase::Stopping,
            Control::Pause => self.phase == Phase::Running && self.running_thread.is_some(),
            _ => self.phase == Phase::Stopped && self.thread.is_some(),
        }
    }

    pub(super) fn control(&mut self, control: Control) -> Result<(), String> {
        if !self.permits(control) {
            return Err("the debugger is not in the required state".into());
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
            self.clear_stop();
            self.phase = Phase::Running;
        }
        Ok(())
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
