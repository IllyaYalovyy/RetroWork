//! Rust debugging commands, editor annotations and session lifetime.

mod adapter;
mod breakpoints;
mod console;
mod inspection;
mod processes;
mod session;
mod views;

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::mpsc::{self, Sender},
    thread,
    time::Duration,
};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    DocumentObserver, GutterClick, GutterMark, GutterShape, Inbox, MenuContext, MenuId,
    ModuleResource, SessionState, Setting, SettingDefinition, Shell, Tone,
    core::VIEW_OUTPUT,
    dap::{Client, Update, requests::Command},
    task::ProcessSpec,
};
use retrowork_projects::{DebugProgram, ProjectWorkspace};
use serde_json::Value;

use crate::MODULE_ID;
use adapter::Adapter;
use breakpoints::Breakpoints;
use console::Console;
use session::{Effect, Phase, Session};

const MENU: &str = "debug";
const START: &str = "rust.debug";
const TOGGLE: &str = "rust.breakpoint";
const STOP: &str = "rust.debug.stop";
/// The group of toolbar buttons that control a debug session.
const BUTTONS: &str = "debugger";
const CURRENT: &str = "debug-current-line";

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
    inbox: Inbox,
    breakpoints: RefCell<Breakpoints>,
    session: RefCell<Option<Session>>,
    /// What the last session wrote, with its folder, until the next one starts.
    written: RefCell<Option<(Console, PathBuf)>>,
    generation: Cell<u64>,
    timer: RefCell<Option<Sender<()>>>,
    ending: RefCell<Option<(String, bool)>>,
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

    /// Delivers an admitted Cargo artifact to the configured adapter.
    pub(super) fn ready(
        self: &Rc<Self>,
    ) -> impl Fn(DebugProgram, &mut CommandContext<'_>) + 'static {
        let adapter = self.adapter();
        let debugger = Rc::downgrade(self);
        move |program, cx| {
            if let Some(debugger) = debugger.upgrade() {
                if let Err(reason) = debugger.idle() {
                    cx.shell.set_status(reason);
                    return;
                }
                let result = adapter.run(&program).and_then(|(spec, request)| {
                    debugger.launch(&adapter, program.root, &spec, request, cx)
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
        let root = self
            .workspace
            .project()
            .map(|project| project.root.clone())
            .map_or_else(std::env::current_dir, Ok)
            .map_err(|error| {
                CommandError::failed(format!(
                    "cannot resolve debugger working directory: {error}"
                ))
            })?;
        let adapter = self.adapter();
        let (spec, request) = adapter.attach(&root, pid);
        self.launch(&adapter, root, &spec, request, cx)
            .map_err(CommandError::failed)?;
        cx.shell.trace_mut().record("debug.attach", pid.to_string());
        Ok(())
    }

    fn launch(
        &self,
        adapter: &Adapter,
        root: PathBuf,
        spec: &ProcessSpec,
        request: Command,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), String> {
        self.idle()?;
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let inbox = self.inbox.clone();
        let client = Client::start(spec, move |update| {
            let _ = inbox.post_blocking(Box::new(move |cx| {
                if let Some(debugger) = cx.services.get::<Debugger>() {
                    debugger.update(generation, update, cx);
                }
            }));
        })?;
        let session = Session::new(client, root, request, adapter.name.clone())?;
        self.deadline(Phase::Starting, Duration::from_secs(20))?;
        cx.shell.set_status(if session.attached {
            "Attaching debugger…"
        } else {
            "Starting debugger…"
        });
        cx.shell
            .trace_mut()
            .record("debug.starting", session.client.pid().to_string());
        self.session.replace(Some(session));
        self.written.take();
        Ok(())
    }

    fn deadline(&self, phase: Phase, duration: Duration) -> Result<(), String> {
        let generation = self.generation.get();
        let inbox = self.inbox.clone();
        let (cancel, timer) = mpsc::channel();
        thread::Builder::new()
            .name("debug-deadline".into())
            .spawn(move || {
                if timer.recv_timeout(duration) == Err(mpsc::RecvTimeoutError::Timeout) {
                    let _ = inbox.post_blocking(Box::new(move |cx| {
                        if let Some(debugger) = cx.services.get::<Debugger>() {
                            debugger.timed_out(generation, phase, cx);
                        }
                    }));
                }
            })
            .map_err(|error| format!("cannot start debugger deadline: {error}"))?;
        self.timer.replace(Some(cancel));
        Ok(())
    }

    fn timed_out(&self, generation: u64, expected: Phase, cx: &mut CommandContext<'_>) {
        if self.generation.get() != generation {
            return;
        }
        let mut active = self.session.borrow_mut();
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

    fn update(&self, generation: u64, update: Update, cx: &mut CommandContext<'_>) {
        if self.generation.get() != generation {
            return;
        }
        let mut active = self.session.borrow_mut();
        let Some(session) = active.as_mut() else {
            return;
        };
        let breakpoints = self.breakpoints.borrow();
        let empty = Default::default();
        let desired = breakpoints.saved.get(&session.root).unwrap_or(&empty);
        let result = match update {
            Update::Closed(reason) => {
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
                    } else {
                        (format!("Debug session ended: {reason}"), true)
                    }
                });
                if attached && error {
                    cx.shell
                        .show_view(retrowork_platform::ViewId::literal(VIEW_OUTPUT));
                }
                self.finish(message, error, cx);
                return;
            }
            Update::Message(message) => session.update(*message, desired, cx),
        };
        let phase = session.phase;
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
        match result {
            Ok(Effect::Running) => {
                self.timer.take();
                cx.shell.set_status("Debug program running");
                cx.shell
                    .trace_mut()
                    .record("debug.running", "program running");
            }
            Ok(Effect::Stopped) => {
                self.timer.take();
            }
            Ok(Effect::Finished(reason)) => {
                if phase != Phase::Stopping {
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
        if let Some(mut session) = self.session.take() {
            let console = std::mem::take(&mut session.console);
            (self.written).replace(Some((console, session.root.clone())));
        }
        let tone = if error { Tone::Error } else { Tone::Normal };
        for line in message.lines() {
            cx.shell.output().append(line, tone);
        }
        cx.shell
            .trace_mut()
            .record(if error { "debug.failed" } else { "debug.ended" }, &message);
        cx.shell
            .set_status(message.lines().next().unwrap_or_default());
    }

    fn control(&self, control: Control, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let attached = {
            let mut active = self.session.borrow_mut();
            let session = active
                .as_mut()
                .ok_or_else(|| CommandError::failed("no active debug session"))?;
            session.control(control).map_err(CommandError::failed)?;
            session.attached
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
                self.deadline(Phase::Stopping, Duration::from_secs(2))
                    .map_err(CommandError::failed)?;
            }
            Control::Pause => cx.shell.set_status("Pausing debugger…"),
            _ => cx.shell.set_status("Debug program running"),
        }
        Ok(())
    }

    fn toggle(&self, click: GutterClick, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let mut breakpoints = self.breakpoints.borrow_mut();
        let edited = breakpoints.update_documents(&self.workspace, cx);
        if let Some(session) = self.session.borrow_mut().as_mut() {
            session.forget_edited_rules(&edited);
        }
        breakpoints.toggle(click, &self.workspace, cx)
    }

    fn show_marks(&self, cx: &mut CommandContext<'_>) -> Result<(), String> {
        let session = self.session.borrow();
        let location = session
            .as_ref()
            .filter(|session| session.phase == Phase::Stopped)
            .and_then(|session| session.location.as_ref());
        let sources: Vec<_> = cx
            .shell
            .documents()
            .iter()
            .filter_map(|document| Some((document.id, document.provider.session()?)))
            .collect();
        for (id, source) in sources {
            let path = source.path();
            let show_line = location
                .filter(|(file, _)| file == &path)
                .map(|(_, line)| *line);
            let revision = source.revision();
            let marks = source.gutter_marks();
            let mut has_location = false;
            for mark in marks.iter().filter(|mark| mark.owner.as_str() == MODULE_ID) {
                if mark.mark.kind == CURRENT {
                    has_location = Some(mark.mark.line) == show_line;
                    if !has_location {
                        let _ = cx.remove_gutter_mark(id, revision, mark.mark.line, CURRENT);
                    }
                } else if mark.mark.kind == breakpoints::KIND {
                    let desc = session.as_ref().map_or(breakpoints::SET, |session| {
                        session.description(&path, mark.mark.line)
                    });
                    if mark.mark.description != desc {
                        breakpoints::mark(id, revision, mark.mark.line, desc, cx)
                            .map_err(|error| error.to_string())?;
                    }
                }
            }
            if let Some(line) = show_line.filter(|_| !has_location) {
                let _ = cx.set_gutter_mark_with_tone(
                    id,
                    revision,
                    GutterMark {
                        line,
                        kind: CURRENT.into(),
                        description: "Current execution line".into(),
                        shape: GutterShape::Arrow,
                    },
                    Tone::Warning,
                );
            }
        }
        Ok(())
    }
}

impl DocumentObserver for Debugger {
    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        let mut breakpoints = self.breakpoints.borrow_mut();
        let edited = breakpoints.update_documents(&self.workspace, cx);
        let result = self
            .session
            .borrow_mut()
            .as_mut()
            .map_or(Ok(()), |session| {
                session.forget_edited_rules(&edited);
                if !session.attached
                    && self
                        .workspace
                        .project_for_package("cargo", &session.root)
                        .is_none()
                {
                    return Err("Debug project closed".into());
                }
                let empty = Default::default();
                session.sync_breakpoints(breakpoints.saved.get(&session.root).unwrap_or(&empty))
            });
        drop(breakpoints);
        if let Err(reason) = result.and_then(|()| self.show_marks(cx)) {
            self.finish(reason, true, cx);
        }
    }
}

impl SessionState for Debugger {
    fn save(&self) -> Value {
        serde_json::to_value(&self.breakpoints.borrow().saved).unwrap_or_default()
    }

    fn restore(&self, saved: &Value, _reopen: bool, _cx: &mut CommandContext<'_>) {
        if let Ok(snapshot) = serde_json::from_value(saved.clone()) {
            self.breakpoints.borrow_mut().restore(snapshot);
        }
    }
}

impl ModuleResource for Debugger {
    fn shutdown(&self) {
        drop(self.begin_shutdown());
    }

    fn begin_shutdown(&self) -> Option<retrowork_platform::ShutdownWorker> {
        self.timer.take();
        let mut session = self.session.take()?;
        if session.phase != Phase::Stopping {
            let _ = session.control(Control::Stop);
        }
        thread::Builder::new()
            .name("debug-shutdown".into())
            .spawn(move || session.client.wait_for_exit(Duration::from_secs(2)))
            .ok()
            .map(Into::into)
    }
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

pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    workspace: &Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    let adapter = cx.setting(
        SettingDefinition::new(
            "rust.debug-adapter",
            "gdb".to_owned(),
            "Local Rust debug adapter: gdb or codelldb.",
        )
        .user_only()
        .check(|name| match name.as_str() {
            "gdb" | "codelldb" => Ok(()),
            _ => Err("choose gdb or codelldb".into()),
        }),
    )?;
    let executable = cx.setting(
        SettingDefinition::new(
            "rust.debug-executable",
            String::new(),
            "Adapter executable override. Empty uses rust-gdb or codelldb from PATH.",
        )
        .user_only(),
    )?;
    let debugger = Rc::new(Debugger {
        workspace: workspace.clone(),
        adapter,
        executable,
        inbox: cx.inbox(),
        breakpoints: RefCell::default(),
        session: RefCell::default(),
        written: RefCell::default(),
        generation: Cell::default(),
        timer: RefCell::default(),
        ending: RefCell::default(),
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
        MenuId::literal(retrowork_projects::MENU_RUN),
        "debug",
        "Debug",
        start.clone(),
        None,
        15,
    )?;
    // After the button that runs the same target.
    cx.toolbar_item("rust.debug", "Debug", Some("bug"), start.clone(), None, 38)?;
    cx.toolbar_item_in("rust.debug", retrowork_projects::BUTTONS_BUILD)?;
    cx.toolbar_group(BUTTONS, "Debugger", 20, false)?;
    cx.profile(views::profile())?;
    cx.context_menu_item(
        MenuContext::TreeNode(retrowork_platform::ViewId::literal(
            retrowork_projects::VIEW_TREE,
        )),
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
        MenuId::literal(retrowork_projects::MENU_RUN),
        "debug-test",
        "Debug Test",
        test.clone(),
        None,
        16,
    )?;
    cx.context_menu_item(
        MenuContext::TreeNode(retrowork_platform::ViewId::literal(
            retrowork_projects::VIEW_TESTS,
        )),
        "debug-test",
        "Debug Test",
        test,
        None,
        25,
    )?;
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
        0,
    )?;
    cx.key_binding("f9", toggle, None)?;
    for (index, &(control, id, item, title, shortcut, icon)) in CONTROLS.iter().enumerate() {
        let command = CommandId::literal(id);
        cx.register_command(
            CommandDefinition::new(command.clone(), title, {
                let debugger = debugger.clone();
                move |cx| debugger.control(control, cx)
            })
            .available_when({
                let debugger = debugger.clone();
                move |_, _, _| {
                    if debugger
                        .session
                        .borrow()
                        .as_ref()
                        .is_some_and(|session| session.permits(control))
                    {
                        Ok(())
                    } else {
                        Err("the debugger is not in the required state".into())
                    }
                }
            }),
        )?;
        let order = 10 + index as i32;
        cx.menu_item(menu.clone(), item, title, command.clone(), None, order)?;
        cx.toolbar_item(id, title, Some(icon), command.clone(), None, 200 + order)?;
        cx.toolbar_item_in(id, BUTTONS)?;
        cx.key_binding(shortcut, command, None)?;
    }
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
    cx.menu_item(menu, "detach", "Detach", detach, None, 17)?;
    views::contribute(cx, &debugger)?;
    Ok(())
}
