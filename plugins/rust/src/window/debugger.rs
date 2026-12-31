//! Rust debugging commands, editor annotations and session lifetime.

mod adapter;
mod breakpoint_list;
mod breakpoints;
mod console;
mod inspection;
mod names;
mod panes;
mod processes;
mod session;
mod values;
mod views;
mod watches;

use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use retrowork_host::{task::ProcessSpec, work::Told};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    DocumentObserver, GutterClick, GutterMark, GutterShape, MenuContext, MenuId, ModuleResource,
    SessionState, Setting, SettingDefinition, Settings, Shell, Tone, ViewId,
    core::VIEW_MESSAGES,
    dap::{self, Client, Said, requests::Command},
    host::{Host, Rest, Running},
};
use retrowork_projects::{DebugProgram, ProjectWorkspace, TEST_MARK, TestPlace};
use serde_json::Value;

use crate::MODULE_ID;
use adapter::Adapter;
use breakpoints::{Breakpoints, Use};
use console::Console;
use panes::{Panes, Texts};
use session::{Effect, Phase, Session};

pub(super) const MENU: &str = "debug";
const START: &str = "rust.debug";
const TOGGLE: &str = "rust.breakpoint";
const STOP: &str = "rust.debug.stop";
const RESTART: &str = "rust.debug.restart";
const TO_CURSOR: &str = "rust.debug.to-cursor";
const PANICS: &str = "rust.debug.panics";
const PANICS_SETTING: &str = "rust.debug-stop-at-panics";
/// The group of toolbar buttons that control a debug session.
const BUTTONS: &str = "debugger";
const CURRENT: &str = "debug-current-line";
/// How long the panes keep what they show while the program or the adapter is
/// busy.
const MOMENT: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug)]
pub(super) enum Control {
    Continue,
    Pause,
    Over,
    Into,
    Out,
    Stop,
}

/// Each debugger control: the command, its menu item, title, shortcut and
/// toolbar icon.
const CONTROLS: &[(Control, &str, &str, &str, &str, &str)] = &[
    (
        Control::Continue,
        "rust.debug.continue",
        "continue",
        "Continue",
        "f8",
        "circle-play",
    ),
    (
        Control::Pause,
        "rust.debug.pause",
        "pause",
        "Pause",
        "shift-f8",
        "pause",
    ),
    (
        Control::Over,
        "rust.debug.over",
        "over",
        "Step Over",
        "f10",
        "redo-dot",
    ),
    (
        Control::Into,
        "rust.debug.into",
        "into",
        "Step Into",
        "alt-f11",
        "arrow-down-to-line",
    ),
    (
        Control::Out,
        "rust.debug.out",
        "out",
        "Step Out",
        "shift-f11",
        "arrow-up-from-line",
    ),
    (
        Control::Stop,
        STOP,
        "stop",
        "Stop Debugging",
        "shift-f2",
        "bug-off",
    ),
];

pub(super) struct Debugger {
    workspace: Rc<ProjectWorkspace>,
    adapter: Setting<String>,
    executable: Setting<String>,
    panics: Setting<bool>,
    /// The computer with the project.
    host: Host,
    /// The computer of the user.
    own: Host,
    breakpoints: RefCell<Breakpoints>,
    session: RefCell<Option<Session>>,
    /// What the last session wrote, with its folder, until the next one starts.
    written: RefCell<Option<(Console, PathBuf)>>,
    panes: Panes,
    generation: Cell<u64>,
    timer: RefCell<Option<Running>>,
    ending: RefCell<Option<(String, bool)>>,
    /// Whether the end of the session, and then of a build, is followed by a new
    /// session.
    restarts: Cell<bool>,
}

fn debug_selection(args: Option<&Value>) -> bool {
    args.and_then(|args| args.get("selection"))
        .and_then(Value::as_bool)
        == Some(true)
}

impl Debugger {
    pub(super) fn idle(&self) -> Result<(), String> {
        if self.session.borrow().is_some() {
            return Err("stop or detach the current debug session first".into());
        }
        Ok(())
    }

    fn available(&self, selected: bool) -> Result<(), String> {
        self.idle()?;
        self.workspace.debug_available(selected)
    }

    fn adapter(&self) -> Adapter {
        Adapter {
            name: self.adapter.get(),
            executable: self.executable.get(),
        }
    }

    fn start(self: &Rc<Self>, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let selected = debug_selection(cx.args);
        self.available(selected).map_err(CommandError::failed)?;
        self.workspace.debug(selected, cx, self.ready())
    }

    /// Whether the program that was debugged will start again soon.
    fn restarting(&self) -> bool {
        self.restarts.get()
            && (self.session.borrow().is_some() || self.workspace.debug_build_pending())
    }

    fn restart_available(&self) -> Result<(), String> {
        if (self.session.borrow().as_ref()).is_some_and(|session| session.attached) {
            return Err("the debugger has not started this program".into());
        }
        self.workspace.debug_again_available()
    }

    /// Ends the session, if there is one, and builds and starts the same program.
    fn restart(self: &Rc<Self>, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.restart_available().map_err(CommandError::failed)?;
        let phase = self.session.borrow().as_ref().map(|session| session.phase);
        match phase {
            None => return self.start_again(cx),
            Some(Phase::Stopping) => {}
            Some(_) => self.control(Control::Stop, cx)?,
        }
        self.restarts.set(true);
        Ok(())
    }

    fn start_again(self: &Rc<Self>, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.workspace.debug_again(cx, self.ready())?;
        self.restarts.set(true);
        Ok(())
    }

    fn permits(&self, control: Control) -> Result<(), String> {
        let session = self.session.borrow();
        if (session.as_ref()).is_some_and(|session| session.permits(control))
            || matches!(control, Control::Stop) && self.restarting()
        {
            Ok(())
        } else {
            Err("the debugger is not in the required state".into())
        }
    }

    /// Ends the session, or takes back a restart.
    fn stop(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let phase = self.session.borrow().as_ref().map(|session| session.phase);
        match (phase, self.restarts.take()) {
            (None, true) => self.workspace.stop(cx),
            (Some(Phase::Stopping), true) => Ok(()),
            _ => self.control(Control::Stop, cx),
        }
    }

    /// Delivers an admitted Cargo artifact to the configured adapter. Each build
    /// asks for this anew.
    pub(super) fn ready(
        self: &Rc<Self>,
    ) -> impl Fn(DebugProgram, &mut CommandContext<'_>) + 'static {
        self.restarts.set(false);
        let adapter = self.adapter();
        let debugger = Rc::downgrade(self);
        move |program, cx| {
            if let Some(debugger) = debugger.upgrade() {
                if let Err(reason) = debugger.idle() {
                    cx.shell.report_failure(reason);
                    return;
                }
                let result = adapter.run(&program).and_then(|(spec, request)| {
                    debugger.launch(&adapter, program.root, spec, request, cx)
                });
                if let Err(reason) = result {
                    debugger.finish(format!("Debug launch failed: {reason}"), true, cx);
                }
            }
        }
    }

    fn attach_available(&self) -> Result<(), String> {
        self.idle()?;
        if self.workspace.debug_build_pending() {
            return Err("a debug build is pending; wait or stop it first".into());
        }
        if !cfg!(target_os = "linux") || self.adapter.get() != "gdb" {
            return Err("local process attach requires Linux and the GDB adapter; choose gdb in user settings".into());
        }
        Ok(())
    }

    fn attach(&self, pid: u32, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.attach_available().map_err(CommandError::failed)?;
        // Without a project, any folder will do that is surely there.
        let root = (self.workspace.project())
            .map_or_else(|| PathBuf::from("/"), |project| project.root.clone());
        let adapter = self.adapter();
        let (spec, request) = adapter.attach(&root, pid);
        self.launch(&adapter, root, spec, request, cx)
            .map_err(CommandError::failed)?;
        cx.shell.trace_mut().record("debug.attach", pid.to_string());
        Ok(())
    }

    fn launch(
        &self,
        adapter: &Adapter,
        root: PathBuf,
        spec: ProcessSpec,
        request: Command,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), String> {
        self.idle()?;
        // What the program writes counts now, no longer how it was built.
        let build = ViewId::literal(retrowork_projects::VIEW_OUTPUT);
        if self.restarts.take() && cx.shell.is_view_shown(build.as_str()) {
            cx.shell.show_view(ViewId::literal(views::CONSOLE));
        }
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let client = Client::start(&self.host, spec, move |told, cx| {
            if let Some(debugger) = cx.services.get::<Debugger>() {
                debugger.update(generation, told, cx);
            }
        });
        let (panes, panics) = (self.panes.clone(), self.panics.clone());
        let session = Session::new(client, root, request, adapter.name.clone(), panes, panics)?;
        self.deadline(Phase::Starting, Duration::from_secs(20));
        cx.shell.set_status(if session.attached {
            "Attaching debugger…"
        } else {
            "Starting debugger…"
        });
        self.session.replace(Some(session));
        self.written.take();
        Ok(())
    }

    /// Ends `phase` when it takes longer than `duration`. This takes the place of an
    /// earlier deadline.
    fn deadline(&self, phase: Phase, duration: Duration) {
        let generation = self.generation.get();
        let resting = self.own.ask(Rest(duration), move |(), cx| {
            if let Some(debugger) = cx.services.get::<Debugger>() {
                debugger.timed_out(generation, phase, cx);
            }
        });
        self.timer.replace(Some(resting));
    }

    /// Lets the panes keep what they show for a moment, or until the new values
    /// are here.
    fn wait_a_moment(&self) {
        let phase = self.session.borrow().as_ref().map(|session| session.phase);
        match phase {
            // The deadline of the start or the end stays.
            None | Some(Phase::Starting | Phase::Stopping) => {}
            Some(_) => self.deadline(Phase::Stopped, MOMENT),
        }
    }

    fn timed_out(&self, generation: u64, expected: Phase, cx: &mut CommandContext<'_>) {
        if self.generation.get() != generation {
            return;
        }
        let mut active = self.session.borrow_mut();
        if expected == Phase::Stopped {
            let Some(session) = active.as_mut() else {
                return;
            };
            let result = session.show_now();
            if session.phase == Phase::Running {
                cx.shell.set_status("Debug program running");
            }
            drop(active);
            self.follow(result, cx);
            return;
        }
        let Some(session) = active.as_mut().filter(|session| session.phase == expected) else {
            return;
        };
        let message = match expected {
            Phase::Starting => {
                let action = if session.attached { "attach" } else { "launch" };
                session.last_output.as_ref().map_or_else(
                    || format!("Debug {action} timed out"),
                    |detail| format!("Debug {action} timed out: {detail}"),
                )
            }
            Phase::Stopping => "Debug adapter did not end after disconnect".into(),
            _ => return,
        };
        self.ending.borrow_mut().get_or_insert((message, true));
        session.phase = Phase::Stopping;
        session.client.stop();
        cx.shell.set_status("Stopping debugger…");
    }

    fn update(
        &self,
        generation: u64,
        told: Told<Said, Result<String, String>>,
        cx: &mut CommandContext<'_>,
    ) {
        if self.generation.get() != generation {
            return;
        }
        let mut active = self.session.borrow_mut();
        let Some(session) = active.as_mut() else {
            return;
        };
        let breakpoints = self.breakpoints.borrow();
        let desired = breakpoints.of(&session.root);
        let result = match told {
            Told::Event(Said::Started { pid, environment }) => {
                (cx.shell.trace_mut()).record("debug.starting", pid.to_string());
                session.runs_with(environment);
                return;
            }
            Told::Ended(ended) => {
                let reason = ended.unwrap_or_else(|reason| reason);
                let attached = session.attached;
                let was_stopping = session.phase == Phase::Stopping;
                drop(active);
                let (message, error) = self.ending.take().unwrap_or_else(|| {
                    if was_stopping && reason.starts_with("adapter exited with status 0") {
                        (
                            if attached {
                                "Debugger detached"
                            } else {
                                "Debugging stopped"
                            }
                            .into(),
                            false,
                        )
                    } else if let Some(lack) = adapter::lack(&reason) {
                        (format!("Cannot debug: {lack}"), true)
                    } else {
                        (format!("Debug session ended: {reason}"), true)
                    }
                });
                if attached && error {
                    cx.shell.show_failure(&ViewId::literal(VIEW_MESSAGES));
                }
                self.finish(message, error, cx);
                return;
            }
            Told::Event(Said::Message(message)) => match dap::message(message) {
                Some(message) => session.update(message, desired, cx),
                None => return,
            },
        };
        if session.attached
            && let Err(reason) = result
        {
            self.ending.replace(Some((reason, true)));
            session.phase = Phase::Stopping;
            session.client.stop();
            return;
        }
        drop(breakpoints);
        drop(active);
        self.follow(result, cx);
    }

    /// Does what follows from a message of the adapter or from the end of a
    /// moment.
    fn follow(&self, result: Result<Effect, String>, cx: &mut CommandContext<'_>) {
        if matches!(result, Ok(Effect::Running | Effect::Stopped)) {
            self.wait_a_moment();
        }
        match result {
            Ok(Effect::Running) => {
                cx.shell
                    .trace_mut()
                    .record("debug.running", "program running");
            }
            Ok(Effect::Stopped) => {}
            Ok(Effect::Finished(reason)) => {
                let stopping = (self.session.borrow().as_ref())
                    .is_none_or(|session| session.phase == Phase::Stopping);
                if !stopping {
                    self.ending.replace(Some((reason.clone(), false)));
                    if self.control(Control::Stop, cx).is_err() {
                        self.finish(reason, false, cx);
                    }
                }
            }
            Ok(Effect::None) => {}
            Err(reason) => self.finish(reason, true, cx),
        }
    }

    fn finish(&self, message: String, error: bool, cx: &mut CommandContext<'_>) {
        self.timer.take();
        self.ending.take();
        let mut restarts = false;
        if let Some(mut session) = self.session.take() {
            let console = std::mem::take(&mut session.console);
            (self.written).replace(Some((console, session.root.clone())));
            restarts = self.restarts.take();
        }
        self.panes.clear();
        self.panes.remember(Texts::default());
        cx.shell
            .trace_mut()
            .record(if error { "debug.failed" } else { "debug.ended" }, &message);
        if error {
            cx.shell.report_failure(message);
        } else {
            cx.shell.set_status(&message);
            cx.shell.output().append(message, Tone::Normal);
        }
        if restarts
            && let Some(debugger) = cx.services.get::<Self>()
            && let Err(error) = debugger.start_again(cx)
        {
            cx.shell.report_failure(error.to_string());
        }
    }

    fn control(&self, control: Control, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (attached, waits) = {
            let mut active = self.session.borrow_mut();
            let session = active
                .as_mut()
                .ok_or_else(|| CommandError::failed("no active debug session"))?;
            // The step before this one is not over yet.
            let waits = session.shows_the_past();
            session.control(control).map_err(CommandError::failed)?;
            (session.attached, waits)
        };
        cx.shell
            .trace_mut()
            .record("debug.control", format!("{control:?}"));
        match control {
            Control::Stop => {
                cx.shell.set_status(if attached {
                    "Detaching debugger…"
                } else {
                    "Stopping debugger…"
                });
                self.deadline(Phase::Stopping, Duration::from_secs(2));
            }
            Control::Pause => cx.shell.set_status("Pausing debugger…"),
            _ if waits => {}
            _ => self.wait_a_moment(),
        }
        Ok(())
    }

    /// Lets the program go on until it reaches the line of the caret.
    fn run_to_cursor(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (file, line) = cursor_line(cx.shell).map_err(CommandError::failed)?;
        {
            let mut active = self.session.borrow_mut();
            let session = active
                .as_mut()
                .ok_or_else(|| CommandError::failed("start a debug session first"))?;
            let breakpoints = self.breakpoints.borrow();
            let desired = breakpoints.of(&session.root);
            (session.run_to(file, line, desired)).map_err(CommandError::failed)?;
        }
        cx.shell
            .trace_mut()
            .record("debug.control", format!("Run to line {line}"));
        self.wait_a_moment();
        Ok(())
    }

    fn toggle(&self, click: GutterClick, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.with_breakpoints(cx, |breakpoints, cx| {
            breakpoints.toggle(click, &self.workspace, cx)
        })
    }

    /// Lets `act` change the breakpoints where the last edits have moved them.
    fn with_breakpoints<T>(
        &self,
        cx: &mut CommandContext<'_>,
        act: impl FnOnce(&mut Breakpoints, &mut CommandContext<'_>) -> T,
    ) -> T {
        let mut breakpoints = self.breakpoints.borrow_mut();
        breakpoints.update_documents(&self.workspace, cx);
        act(&mut breakpoints, cx)
    }

    /// Marks the lines where the program stands, and tells what the breakpoints
    /// do and whether the adapter knows them.
    fn show_marks(&self, cx: &mut CommandContext<'_>) -> Result<(), String> {
        let session = self.session.borrow();
        let breakpoints = self.breakpoints.borrow();
        let places = session.as_ref().map_or_else(Vec::new, Session::places);
        let sources: Vec<_> = cx
            .shell
            .documents()
            .iter()
            .filter_map(|document| Some((document.id, document.provider.session()?)))
            .collect();
        for (id, source) in sources {
            let path = source.path();
            let mut places: Vec<_> = (places.iter())
                .filter(|place| place.file == path)
                .map(|place| (place.line, standing(place.next)))
                .collect();
            let revision = source.revision();
            for shown in
                (source.gutter_marks().iter()).filter(|mark| mark.owner.as_str() == MODULE_ID)
            {
                let line = shown.mark.line;
                if shown.mark.kind == CURRENT {
                    let place = places
                        .iter()
                        .position(|(at, (text, _))| *at == line && *text == shown.mark.description);
                    if let Some(place) = place {
                        places.remove(place);
                    } else {
                        let _ = cx.remove_gutter_mark(id, revision, line, CURRENT);
                    }
                } else if shown.mark.kind == breakpoints::KIND
                    && let Some(breakpoint) = breakpoints.at(&path, line)
                {
                    let used =
                        (session.as_ref()).map_or(Use::None, |session| session.uses(&path, line));
                    let (mark, tone) = breakpoint.mark(line, used);
                    if (&shown.mark, shown.tone) != (&mark, tone) {
                        cx.set_gutter_mark_with_tone(id, revision, mark, tone)
                            .map_err(|error| error.to_string())?;
                    }
                }
            }
            for (line, (description, tone)) in places {
                let mark = GutterMark {
                    line,
                    kind: CURRENT.into(),
                    description: description.into(),
                    shape: GutterShape::Arrow,
                };
                let _ = cx.set_gutter_mark_with_tone(id, revision, mark, tone);
            }
        }
        Ok(())
    }
}

/// What the mark of a line says where the program goes on `next`, or after a
/// call from that line has returned.
fn standing(next: bool) -> (&'static str, Tone) {
    if next {
        ("Current execution line", Tone::Warning)
    } else {
        ("Line of the selected call", Tone::Info)
    }
}

impl DocumentObserver for Debugger {
    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        let mut breakpoints = self.breakpoints.borrow_mut();
        breakpoints.update_documents(&self.workspace, cx);
        let result = self
            .session
            .borrow_mut()
            .as_mut()
            .map_or(Ok(()), |session| {
                if !session.attached
                    && self
                        .workspace
                        .project_for_package("cargo", &session.root)
                        .is_none()
                {
                    return Err("Debug project closed".into());
                }
                session.sync_breakpoints(breakpoints.of(&session.root))
            });
        drop(breakpoints);
        if let Err(reason) = result.and_then(|()| self.show_marks(cx)) {
            self.finish(reason, true, cx);
        }
    }

    fn files_moved(&self, source: &Path, destination: &Path, _: &mut CommandContext<'_>) {
        self.breakpoints.borrow_mut().moved(source, destination);
    }
}

impl SessionState for Debugger {
    fn save(&self) -> Value {
        serde_json::json!({
            "breakpoints": self.breakpoints.borrow().save(),
            "watches": self.panes.watches.borrow().save(),
        })
    }

    fn restore(&self, saved: &Value, _reopen: bool, _cx: &mut CommandContext<'_>) {
        // Before watches were saved, the breakpoints were all there was.
        let breakpoints = saved.get("breakpoints").unwrap_or(saved);
        self.breakpoints.borrow_mut().restore(breakpoints.clone());
        let watches = saved.get("watches").cloned().unwrap_or_default();
        if let Ok(watches) = serde_json::from_value(watches) {
            self.panes.watches.borrow_mut().restore(watches);
        }
    }
}

impl ModuleResource for Debugger {
    fn shutdown(&self) {
        self.timer.take();
        // The adapter still gets this, and a moment to do it.
        if let Some(mut session) = self.session.take()
            && session.phase != Phase::Stopping
        {
            let _ = session.control(Control::Stop);
        }
    }
}

/// The file and the line of the caret in the active Rust source.
fn cursor_line(shell: &Shell) -> Result<(PathBuf, usize), String> {
    let source = (shell.active_document())
        .and_then(|document| document.provider.session())
        .filter(|source| source.path().extension().is_some_and(|name| name == "rs"))
        .ok_or("open a Rust source file")?;
    Ok((source.path(), source.cursor().line))
}

fn toggle_target(shell: &Shell, workspace: &ProjectWorkspace) -> Result<GutterClick, String> {
    let document = shell.active_document().ok_or("open a Rust source file")?;
    let source = document
        .provider
        .session()
        .ok_or("open a Rust source file")?;
    Breakpoints::target(workspace, &source).ok_or("open the source's Cargo project")?;
    Ok(GutterClick {
        document: document.id,
        revision: source.revision(),
        line: shell.cursor(document.id).unwrap_or_default().line,
    })
}

/// Registers the switch for stopping where the program panics.
fn contribute_panics(
    cx: &mut ActivationContext<'_>,
    debugger: &Rc<Debugger>,
) -> Result<(), ActivationError> {
    let command = CommandId::literal(PANICS);
    let settings = cx.require_service::<Settings>()?;
    let (current, checked) = (debugger.panics.clone(), debugger.panics.clone());
    let title = "Stop at Panics";
    cx.register_command(
        CommandDefinition::new(command.clone(), title, move |cx| {
            (settings.set_user(PANICS_SETTING, &!current.get(), cx.shell))
                .map_err(CommandError::failed)
        })
        .checked_when(move |_| checked.get()),
    )?;
    cx.menu_item(MenuId::literal(MENU), "panics", title, command, None, 202)
}

/// Registers the command that starts what was debugged last again.
fn contribute_restart(
    cx: &mut ActivationContext<'_>,
    debugger: &Rc<Debugger>,
) -> Result<(), ActivationError> {
    let command = CommandId::literal(RESTART);
    let (restarted, asked) = (debugger.clone(), debugger.clone());
    let title = "Restart Debugging";
    cx.register_command(
        CommandDefinition::new(command.clone(), title, move |cx| restarted.restart(cx))
            .available_when(move |_, _, _| asked.restart_available())
            .hide_when_unavailable(),
    )?;
    let menu = MenuId::literal(MENU);
    cx.menu_item(menu, "restart", title, command.clone(), None, 116)?;
    let icon = Some("rotate-ccw");
    cx.toolbar_item(RESTART, title, icon, command.clone(), None, 216)?;
    cx.toolbar_item_in(RESTART, BUTTONS)?;
    cx.key_binding("alt-f5", command, None)
}

/// Registers the commands that debug a test in a source: at the caret, or beside its mark.
fn contribute_source_tests(
    cx: &mut ActivationContext<'_>,
    debugger: &Rc<Debugger>,
) -> Result<(), ActivationError> {
    let at_caret = CommandId::literal("rust.debug-test-at-cursor");
    let at_mark = CommandId::literal("rust.debug-test-from-gutter");
    // What the arguments of a command mean.
    type Place = fn(Option<&Value>) -> TestPlace<'_>;
    let commands: [(&CommandId, &str, Place); 2] = [
        (&at_caret, "Debug Test at Cursor", |_| TestPlace::Caret),
        (&at_mark, "Debug Test", |args| TestPlace::Mark(args)),
    ];
    for (command, title, place) in commands {
        let (debugs, asked) = (debugger.clone(), debugger.clone());
        cx.register_command(
            CommandDefinition::new(command.clone(), title, move |cx| {
                debugs.idle().map_err(CommandError::failed)?;
                (debugs.workspace).debug_source_test(place(cx.args), cx, debugs.ready())
            })
            .available_when(move |shell, _, args| {
                asked.idle()?;
                (asked.workspace).debug_source_test_available(shell, place(args))
            }),
        )?;
    }
    let (menu, title) = (MenuId::literal(MENU), "Debug Test at Cursor");
    cx.menu_item(
        menu,
        "debug-test-at-cursor",
        title,
        at_caret.clone(),
        None,
        2,
    )?;
    cx.key_binding("ctrl-shift-f5", at_caret, None)?;
    let menu = MenuContext::Gutter(TEST_MARK.into());
    cx.context_menu_item(menu, "debug", "Debug Test", at_mark, None, 20)
}

/// Adds the works of the debugger.
pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    workspace: &Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    let adapter = cx.setting(
        SettingDefinition::new(
            "rust.debug-adapter",
            "gdb".to_owned(),
            "The program that debugs Rust programs.",
        )
        .one_of([("gdb".into(), "GDB"), ("codelldb".into(), "CodeLLDB")])
        .user_only(),
    )?;
    let executable = cx.setting(
        SettingDefinition::new(
            "rust.debug-executable",
            String::new(),
            "The debugger by its path or its name in PATH. Leave empty for rust-gdb or codelldb.",
        )
        .user_only(),
    )?;
    let panics = cx.setting(
        SettingDefinition::new(
            PANICS_SETTING,
            true,
            "Stop a debugged program where it panics.",
        )
        .user_only(),
    )?;
    let debugger = Rc::new(Debugger {
        workspace: workspace.clone(),
        adapter,
        executable,
        panics,
        host: cx.host(),
        own: cx.own_host(),
        breakpoints: RefCell::default(),
        session: RefCell::default(),
        written: RefCell::default(),
        panes: Panes::default(),
        generation: Cell::default(),
        timer: RefCell::default(),
        ending: RefCell::default(),
        restarts: Cell::default(),
    });
    cx.provide(debugger.clone())?;
    cx.manage(debugger.clone());
    cx.observe_documents(debugger.clone());
    cx.session_state(debugger.clone())?;
    cx.on_gutter_click({
        let debugger = debugger.clone();
        move |click, cx| {
            let eligible = cx
                .shell
                .document(click.document)
                .and_then(|document| document.provider.session())
                .is_some_and(|source| Breakpoints::target(&debugger.workspace, &source).is_some());
            if eligible {
                debugger.toggle(click, cx)?;
            }
            Ok(())
        }
    })?;
    let start = CommandId::literal(START);
    cx.register_command(
        CommandDefinition::new(start.clone(), "Debug", {
            let debugger = debugger.clone();
            move |cx| debugger.start(cx)
        })
        .available_when({
            let debugger = debugger.clone();
            move |_, _, args| debugger.available(debug_selection(args))
        }),
    )?;
    cx.menu_item(
        MenuId::literal(MENU),
        "debug",
        "Start Debugging",
        start.clone(),
        None,
        0,
    )?;
    cx.key_binding("ctrl-f5", start.clone(), None)?;
    // After the button that runs the same target.
    cx.toolbar_item("rust.debug", "Debug", Some("bug"), start.clone(), None, 38)?;
    cx.toolbar_item_in("rust.debug", retrowork_projects::BUTTONS_BUILD)?;
    cx.toolbar_group(BUTTONS, "Debugger", 20, false)?;
    cx.profile(views::profile())?;
    cx.context_menu_item(
        MenuContext::TreeNode(ViewId::literal(retrowork_projects::VIEW_TREE)),
        "debug",
        "Debug",
        start,
        Some(serde_json::json!({ "selection": true })),
        425,
    )?;

    let test = CommandId::literal("rust.debug-test");
    cx.register_command(
        CommandDefinition::new(test.clone(), "Debug Test", {
            let debugger = debugger.clone();
            move |cx| {
                debugger.idle().map_err(CommandError::failed)?;
                debugger.workspace.debug_test(cx, debugger.ready())
            }
        })
        .available_when({
            let debugger = debugger.clone();
            move |_, _, _| {
                debugger.idle()?;
                debugger.workspace.debug_test_available()
            }
        }),
    )?;
    cx.menu_item(
        MenuId::literal(MENU),
        "debug-test",
        "Debug Test",
        test.clone(),
        None,
        1,
    )?;
    cx.context_menu_item(
        MenuContext::TreeNode(ViewId::literal(retrowork_projects::VIEW_TESTS)),
        "debug-test",
        "Debug Test",
        test,
        None,
        202,
    )?;
    contribute_source_tests(cx, &debugger)?;
    processes::contribute(cx, &debugger)?;

    let toggle = CommandId::literal(TOGGLE);
    cx.register_command(
        CommandDefinition::new(toggle.clone(), "Toggle Breakpoint", {
            let debugger = debugger.clone();
            move |cx| {
                let click =
                    toggle_target(cx.shell, &debugger.workspace).map_err(CommandError::failed)?;
                debugger.toggle(click, cx)
            }
        })
        .available_when({
            let debugger = debugger.clone();
            move |shell, _, _| toggle_target(shell, &debugger.workspace).map(drop)
        }),
    )?;
    let menu = MenuId::literal(MENU);
    cx.menu(menu.clone(), "Debug", 165)?;
    cx.menu_item(
        menu.clone(),
        "breakpoint",
        "Toggle Breakpoint",
        toggle.clone(),
        None,
        200,
    )?;
    cx.key_binding("f9", toggle, None)?;
    contribute_panics(cx, &debugger)?;
    let to_cursor = CommandId::literal(TO_CURSOR);
    let (runner, asked) = (debugger.clone(), debugger.clone());
    cx.register_command(
        CommandDefinition::new(to_cursor.clone(), "Run to Cursor", move |cx| {
            runner.run_to_cursor(cx)
        })
        .available_when(move |shell, _, _| {
            let session = asked.session.borrow();
            (session.as_ref())
                .filter(|session| session.phase == Phase::Stopped)
                .ok_or("pause a debugged program first")?;
            cursor_line(shell).map(drop)
        })
        .hide_when_unavailable(),
    )?;
    let title = "Run to Cursor";
    cx.menu_item(
        menu.clone(),
        "to-cursor",
        title,
        to_cursor.clone(),
        None,
        114,
    )?;
    cx.context_menu_item(
        MenuContext::Editor,
        "to-cursor",
        title,
        to_cursor.clone(),
        None,
        600,
    )?;
    cx.key_binding("f4", to_cursor, None)?;
    for (index, &(control, id, item, title, shortcut, icon)) in CONTROLS.iter().enumerate() {
        let command = CommandId::literal(id);
        cx.register_command(
            CommandDefinition::new(command.clone(), title, {
                let debugger = debugger.clone();
                move |cx| match control {
                    Control::Stop => debugger.stop(cx),
                    _ => debugger.control(control, cx),
                }
            })
            .available_when({
                let debugger = debugger.clone();
                move |_, _, _| debugger.permits(control)
            })
            .hide_when_unavailable(),
        )?;
        let order = 10 + index as i32;
        cx.menu_item(
            menu.clone(),
            item,
            title,
            command.clone(),
            None,
            100 + order,
        )?;
        cx.toolbar_item(id, title, Some(icon), command.clone(), None, 200 + order)?;
        cx.toolbar_item_in(id, BUTTONS)?;
        cx.key_binding(shortcut, command, None)?;
    }
    contribute_restart(cx, &debugger)?;
    let detach = CommandId::literal("rust.debug.detach");
    cx.register_command(
        CommandDefinition::new(detach.clone(), "Detach", {
            let debugger = debugger.clone();
            move |cx| debugger.control(Control::Stop, cx)
        })
        .available_when({
            let debugger = debugger.clone();
            move |_, _, _| {
                if debugger
                    .session
                    .borrow()
                    .as_ref()
                    .is_some_and(|session| session.attached && session.permits(Control::Stop))
                {
                    Ok(())
                } else {
                    Err("no attached process to detach".into())
                }
            }
        })
        .hide_when_unavailable(),
    )?;
    cx.menu_item(menu, "detach", "Detach", detach, None, 117)?;
    panes::contribute(cx, &debugger)?;
    views::contribute(cx, &debugger)?;
    breakpoint_list::contribute(cx, &debugger)
}
