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

use super::{Control, breakpoints::Lines};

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
    Launch,
    Configure,
    Breakpoints(PathBuf, BTreeSet<usize>),
    Threads,
    Stack,
    Control(Phase),
    Disconnect,
}

/// One connection and its in-flight requests. The Debugger owns its generation.
pub(super) struct Session {
    pub(super) client: Client,
    pub(super) root: PathBuf,
    pub(super) phase: Phase,
    pub(super) location: Option<(PathBuf, usize)>,
    launch: Option<LaunchRequestArguments>,
    pending: BTreeMap<i64, Pending>,
    initialized: bool,
    ready: bool,
    configuration_done: bool,
    sent: Lines,
    verified: BTreeMap<(PathBuf, usize), Breakpoint>,
    thread: Option<i64>,
    started: bool,
    acknowledged: bool,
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
        launch: LaunchRequestArguments,
        adapter: String,
    ) -> Result<Self, String> {
        let mut session = Self {
            client,
            root,
            phase: Phase::Starting,
            location: None,
            launch: Some(launch),
            pending: BTreeMap::new(),
            initialized: false,
            ready: false,
            configuration_done: false,
            sent: Lines::new(),
            verified: BTreeMap::new(),
            thread: None,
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
                Pending::Threads | Pending::Stack => {
                    cx.shell
                        .set_status(format!("Cannot locate stopped thread: {message}"));
                    Ok(Effect::None)
                }
                Pending::Disconnect => {
                    Err(format!("debug adapter could not disconnect: {message}"))
                }
                _ => Err(format!("debug launch failed: {message}")),
            };
        }
        match (pending, response.body) {
            (Pending::Initialize, Some(ResponseBody::Initialize(capabilities))) => {
                self.configuration_done =
                    capabilities.supports_configuration_done_request == Some(true);
                self.initialized = true;
                let launch = self
                    .launch
                    .take()
                    .expect("one initialize request per session");
                self.request(Command::Launch(launch), Pending::Launch)?;
            }
            (Pending::Initialize, _) => {
                return Err("the adapter did not return its capabilities".into());
            }
            (Pending::Launch, _) => {
                self.acknowledged = true;
                return Ok(self.started_running());
            }
            (Pending::Breakpoints(file, lines), Some(ResponseBody::SetBreakpoints(result))) => {
                if self.sent.get(&file) == Some(&lines)
                    || (lines.is_empty() && !self.sent.contains_key(&file))
                {
                    for (line, breakpoint) in lines.into_iter().zip(result.breakpoints) {
                        self.verified.insert((file.clone(), line), breakpoint);
                    }
                }
            }
            (Pending::Threads, Some(ResponseBody::Threads(result)))
                if self.phase == Phase::Stopped =>
            {
                if let Some(thread) = result.threads.first() {
                    self.stack(thread.id)?;
                }
            }
            (Pending::Stack, Some(ResponseBody::StackTrace(result)))
                if self.phase == Phase::Stopped =>
            {
                self.location = result.stack_frames.into_iter().next().and_then(|frame| {
                    let file = PathBuf::from(frame.source?.path?);
                    let line = usize::try_from(frame.line).ok().filter(|line| *line != 0)?;
                    Some((
                        if file.is_absolute() {
                            file
                        } else {
                            self.root.join(file)
                        },
                        line,
                    ))
                });
                if let Some((file, line)) = &self.location {
                    retrowork_editor::open_source(cx.shell, file, TextPoint::new(*line, 1));
                    cx.shell
                        .trace_mut()
                        .record("debug.location", format!("{}:{line}", file.display()));
                }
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
                self.thread.get_or_insert(event.thread_id);
                self.started = true;
                return Ok(self.started_running());
            }
            Event::Continued(event) => {
                if event.thread_id > 0 {
                    self.thread = Some(event.thread_id);
                }
                match self.phase {
                    Phase::Starting => {
                        self.started = true;
                        return Ok(self.started_running());
                    }
                    Phase::Stopped => {
                        self.phase = Phase::Running;
                        self.location = None;
                        return Ok(Effect::Running);
                    }
                    _ => {}
                }
            }
            Event::Stopped(event) => {
                self.pending.retain(|_, pending| {
                    !matches!(
                        pending,
                        Pending::Stack | Pending::Threads | Pending::Control(_)
                    )
                });
                self.phase = Phase::Stopped;
                self.location = None;
                if let Some(thread) = event.thread_id {
                    self.stack(thread)?;
                } else {
                    self.thread = None;
                    self.request(Command::Threads, Pending::Threads)?;
                }
                let reason = event
                    .description
                    .unwrap_or_else(|| format!("{:?}", event.reason));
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
            Event::Output(event) if !event.output.trim().is_empty() => {
                let output = event.output.chars().take(2048).collect::<String>();
                if self.phase == Phase::Starting {
                    self.last_output = Some(output.trim().into());
                }
                cx.shell.output().append(output, Tone::Normal);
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

    fn stack(&mut self, thread: i64) -> Result<(), String> {
        self.thread = Some(thread);
        self.request(
            Command::StackTrace(StackTraceArguments {
                thread_id: thread,
                start_frame: Some(0),
                levels: Some(1),
                ..Default::default()
            }),
            Pending::Stack,
        )
    }

    pub(super) fn sync_breakpoints(&mut self, desired: &Lines) -> Result<(), String> {
        if !self.ready || self.phase == Phase::Stopping {
            return Ok(());
        }
        let files: BTreeSet<_> = self.sent.keys().chain(desired.keys()).cloned().collect();
        for file in files {
            let lines = desired.get(&file);
            if lines == self.sent.get(&file) {
                continue;
            }
            let Some(path) = file.to_str() else { continue };
            let lines = lines.cloned().unwrap_or_default();
            let breakpoints = lines
                .iter()
                .filter_map(|&line| {
                    Some(SourceBreakpoint {
                        line: i64::try_from(line).ok()?,
                        ..Default::default()
                    })
                })
                .collect();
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
                Pending::Breakpoints(file.clone(), lines.clone()),
            )?;
            self.verified.retain(|(path, _), _| path != &file);
            if lines.is_empty() {
                self.sent.remove(&file);
            } else {
                self.sent.insert(file, lines);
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
            "Verified breakpoint"
        } else {
            "Unverified breakpoint"
        }
    }

    pub(super) fn permits(&self, control: Control) -> bool {
        match control {
            Control::Stop => self.phase != Phase::Stopping,
            Control::Pause => self.phase == Phase::Running && self.thread.is_some(),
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
                    terminate_debuggee: Some(true),
                    ..Default::default()
                }),
                Pending::Disconnect,
            );
            self.phase = Phase::Stopping;
            self.location = None;
            return Ok(());
        }
        let thread_id = self.thread.expect("execution controls need a thread");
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
            self.pending
                .retain(|_, pending| !matches!(pending, Pending::Stack | Pending::Threads));
            self.phase = Phase::Running;
        }
        Ok(())
    }
}
