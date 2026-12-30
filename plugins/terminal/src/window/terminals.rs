//! The terminals that are open.

use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
    time::Instant,
};

use retrowork_platform::{
    Answer, CommandContext, CommandError, Completion, DesktopRequest, DocumentObserver,
    FocusTarget, ModuleResource, Question, Setting, Shell, Tone,
    host::{Host, Rest},
    services::Inbox,
};
use retrowork_projects::{
    FindTerminalCommand, ProjectWorkspace, ShellPlace, TerminalCommand, TerminalProgram,
};
use serde_json::Value;

use crate::{
    TerminalModel, VIEW_TERMINAL, view,
    window::{
        links::Target,
        screen::{News, Screen, Start},
    },
};

/// The terminals of the window, and which of them is in front.
pub struct Terminals {
    workspace: Rc<ProjectWorkspace>,
    shell: Setting<String>,
    inbox: Inbox,
    /// The computer with the files of the projects.
    host: Host,
    /// The computer of the user.
    own: Host,
    wishes: Rc<Wishes>,
    state: RefCell<State>,
}

/// What the view does as soon as it is on the screen. It takes a wish by
/// setting it back.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Wishes {
    /// The terminal in front gets the keyboard.
    pub keyboard: Cell<bool>,
    /// The terminal in front gets the text on the clipboard.
    pub paste: Cell<bool>,
}

#[derive(Default)]
struct State {
    terminals: Vec<Terminal>,
    front: u64,
    last_id: u64,
    /// Why no terminal could be opened. The view does not try it again by itself.
    problem: Option<String>,
}

struct Terminal {
    id: u64,
    /// The name of the folder it was opened in.
    folder: String,
    /// The name of the project's program that runs here instead of a shell.
    program: Option<String>,
    /// `None` until the shell or the program runs.
    screen: Option<Screen>,
    /// The screen of a program that is being started.
    starting: Option<Screen>,
    /// What the user wants once it is known who is at work there.
    wanted: Vec<Wanted>,
}

/// What depends on who is at work in a terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wanted {
    Close,
    Clear,
}

/// How the view names a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tab {
    /// Tells the terminal from others.
    pub id: u64,
    /// The program at work in it.
    pub title: String,
    /// The folder it is in, or that its program ended.
    pub folder: String,
    /// The title that the program gave it.
    pub detail: String,
    /// Whether it is in front.
    pub is_front: bool,
}

impl State {
    fn front(&self) -> Option<&Terminal> {
        self.terminals
            .iter()
            .find(|terminal| terminal.id == self.front)
    }

    fn terminal(&mut self, id: u64) -> Option<&mut Terminal> {
        self.terminals.iter_mut().find(|terminal| terminal.id == id)
    }
}

impl Terminals {
    pub(crate) fn new(
        workspace: Rc<ProjectWorkspace>,
        shell: Setting<String>,
        inbox: Inbox,
        [host, own]: [Host; 2],
    ) -> Self {
        Self {
            workspace,
            shell,
            inbox,
            host,
            own,
            wishes: Rc::default(),
            state: RefCell::default(),
        }
    }

    /// The screen of the terminal in front.
    pub fn front(&self) -> Option<Screen> {
        self.state.borrow().front()?.screen.clone()
    }

    pub(crate) fn model(&self) -> TerminalModel {
        let state = self.state.borrow();
        let tabs = (state.terminals.iter())
            .map(|terminal| terminal.tab(state.front))
            .collect();
        TerminalModel {
            tabs,
            screen: state.front().and_then(|terminal| terminal.screen.clone()),
            problem: state.problem.clone(),
            wishes: Rc::clone(&self.wishes),
        }
    }

    pub(crate) fn has_one(&self) -> Result<(), String> {
        let has_one = !self.state.borrow().terminals.is_empty();
        has_one
            .then_some(())
            .ok_or_else(|| "No terminal is open".into())
    }

    pub(crate) fn has_running(&self) -> Result<(), String> {
        let is_running = self.front().is_some_and(|screen| !screen.has_ended());
        is_running
            .then_some(())
            .ok_or_else(|| "No shell is running".into())
    }

    pub(crate) fn can_copy(&self) -> Result<(), String> {
        let has_text = self
            .front()
            .is_some_and(|screen| screen.selected_text().is_some());
        has_text
            .then_some(())
            .ok_or_else(|| "Nothing is selected in the terminal".into())
    }

    /// Whether a terminal can start in the folder that is selected in a tree.
    pub(crate) fn can_open_selected(&self, args: Option<&Value>) -> Result<(), String> {
        self.workspace.selected_shell_place(args).map(drop)
    }

    /// Gives the keyboard to the terminal, or hides the terminal when it has
    /// the keyboard already.
    pub(crate) fn toggle(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let is_in_use = cx.shell.is_view_shown(VIEW_TERMINAL)
            && self.front().is_some_and(|screen| screen.has_keyboard());
        if is_in_use {
            hide(cx.shell);
        } else {
            cx.shell.show_view(view());
            self.wishes.keyboard.set(true);
            // The view starts a shell by itself, unless that failed.
            self.state.borrow_mut().problem = None;
        }
        Ok(())
    }

    /// Starts another terminal in the folder of the project.
    pub(crate) fn open(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        cx.shell.show_view(view());
        self.start(self.workspace.shell_place());
        Ok(())
    }

    /// Starts another terminal in the folder that is selected in a tree.
    pub(crate) fn open_selected(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let place = (self.workspace.selected_shell_place(cx.args)).map_err(CommandError::failed)?;
        cx.shell.show_view(view());
        self.start(place);
        Ok(())
    }

    fn start(&self, place: ShellPlace) {
        let shell = Some(self.shell.get()).filter(|shell| !shell.is_empty());
        self.wishes.keyboard.set(true);
        let folder = place.folder.as_deref().map(name_of);
        self.launch(folder.unwrap_or_default(), None, true, place.shell(shell));
    }

    /// Runs a program of a project. It takes the place of its last run, if that
    /// has ended. A terminal that the user has typed in since they asked for the
    /// program stays in front.
    pub(crate) fn run(&self, program: TerminalProgram, shell: &mut Shell) {
        shell.show_view(view());
        let is_typing = self.front().is_some_and(|screen| {
            screen.has_keyboard()
                && !screen.has_ended()
                && screen.typed_at() > Some(program.asked_at)
        });
        self.wishes
            .keyboard
            .set(program.takes_keyboard && !is_typing);
        let name = Some(program.title.clone());
        self.launch(String::new(), name, !is_typing, program.command());
    }

    /// Opens a terminal for `program`, or for a shell without one. The folder is
    /// called `folder` until something runs in it.
    fn launch(
        &self,
        folder: String,
        program: Option<String>,
        in_front: bool,
        command: FindTerminalCommand,
    ) {
        let id = {
            let mut state = self.state.borrow_mut();
            state.last_id += 1;
            state.problem = None;
            let terminal = Terminal {
                id: state.last_id,
                folder,
                program,
                screen: None,
                starting: None,
                wanted: Vec::new(),
            };
            if in_front {
                state.front = terminal.id;
            }
            let last_run = (state.terminals.iter()).position(|other| other.is_last_run(&terminal));
            match last_run {
                Some(at) => state.terminals[at] = terminal,
                None => state.terminals.push(terminal),
            }
            state.last_id
        };
        let asked = self.host.ask(command, move |command, cx| {
            let terminals = cx.services.get::<Terminals>();
            let terminals = terminals.expect("only its end takes the service");
            if let Err(error) = command.and_then(|command| terminals.start_in(id, command)) {
                terminals.failed(id, &error, cx.shell);
            }
        });
        asked.detach();
    }

    /// Starts `command` in the terminal with this id, unless it was closed.
    fn start_in(&self, id: u64, command: TerminalCommand) -> Result<(), String> {
        let mut state = self.state.borrow_mut();
        let Some(terminal) = state.terminal(id) else {
            return Ok(());
        };
        terminal.folder = name_of(&command.folder);
        let start = Start {
            command: command.words,
            folder: command.folder,
            environment: command.environment,
            is_shell: terminal.program.is_none(),
        };
        let inbox = self.inbox.clone();
        let screen = Screen::start(&self.host, start, move |news| tell(&inbox, id, news))?;
        terminal.starting = Some(screen);
        Ok(())
    }

    /// Goes on with the news of the terminal `id`.
    fn heard(&self, id: u64, news: News, cx: &mut CommandContext<'_>) {
        match news {
            News::Started => {
                if let Some(terminal) = self.state.borrow_mut().terminal(id) {
                    terminal.screen = terminal.starting.take();
                    (cx.shell.trace_mut()).record("terminal.started", id.to_string());
                }
            }
            News::Held(until) => self.release_at(id, until),
            News::Names => self.find_files(id),
            News::Looked => self.go_on(id, cx),
            News::Ended(problem) => {
                match problem {
                    Some(problem) => self.failed(id, &problem, cx.shell),
                    None => self.ended(id, cx.shell),
                }
                self.go_on(id, cx);
            }
            News::Copied(text) => cx.shell.ask_desktop(DesktopRequest::Copy(text)),
            // Whatever arrives here makes the window draw again.
            News::Changed => {}
        }
    }

    fn failed(&self, id: u64, problem: &str, shell: &mut Shell) {
        let message = format!("Cannot open a terminal: {problem}");
        shell.output().append(&message, Tone::Error);
        let mut state = self.state.borrow_mut();
        state.terminals.retain(|terminal| terminal.id != id);
        state.front = state.terminals.last().map_or(0, |terminal| terminal.id);
        state.problem = Some(message);
    }

    /// The screen of the terminal with this id, once something runs there.
    fn screen(&self, id: u64) -> Option<Screen> {
        self.state.borrow_mut().terminal(id)?.screen.clone()
    }

    /// Shows at the latest `until` what a program holds back.
    fn release_at(&self, id: u64, until: Instant) {
        let rest = Rest(until.saturating_duration_since(Instant::now()));
        let resting = self.own.ask(rest, move |(), cx| {
            if let Some(terminals) = cx.services.get::<Terminals>()
                && let Some(until) = terminals.screen(id).and_then(|screen| screen.release())
            {
                terminals.release_at(id, until);
            }
        });
        resting.detach();
    }

    /// Looks which names on a screen are files.
    fn find_files(&self, id: u64) {
        let Some((screen, question)) = self.screen(id).and_then(|screen| {
            let question = screen.unknown_files()?;
            Some((screen, question))
        }) else {
            return;
        };
        let folder = question.folder.clone();
        // The answer makes the window draw again.
        let asked = (self.host).ask(question, move |found, _| screen.learn_files(&folder, found));
        asked.detach();
    }

    /// Does what the user wants with a terminal once it is known who is at work there.
    fn after_look(&self, id: u64, wanted: Wanted, cx: &mut CommandContext<'_>) {
        let screen = {
            let mut state = self.state.borrow_mut();
            let Some(terminal) = state.terminal(id) else {
                return;
            };
            terminal.wanted.push(wanted);
            terminal.screen.clone().filter(|screen| !screen.has_ended())
        };
        match screen {
            Some(screen) => screen.look(),
            None => self.go_on(id, cx),
        }
    }

    /// Does what waited for a look at a terminal.
    fn go_on(&self, id: u64, cx: &mut CommandContext<'_>) {
        let wanted = (self.state.borrow_mut().terminal(id))
            .map(|terminal| std::mem::take(&mut terminal.wanted))
            .unwrap_or_default();
        for wanted in wanted {
            let done = match wanted {
                Wanted::Close => self.close_now(id, cx),
                Wanted::Clear => {
                    self.screen(id).iter().for_each(Screen::clear);
                    Ok(())
                }
            };
            if let Err(error) = done {
                cx.shell.report_failure(error.to_string());
            }
        }
    }

    /// Takes away a terminal whose shell ended. One that failed before the user
    /// typed anything stays, so that they can read why, and so does what a program
    /// of the project wrote.
    fn ended(&self, id: u64, shell: &mut Shell) {
        let state = self.state.borrow();
        let terminal = state.terminals.iter().find(|terminal| terminal.id == id);
        let Some((terminal, screen)) = terminal.and_then(|it| Some((it, it.screen.as_ref()?)))
        else {
            return;
        };
        let failure = screen.status().filter(|status| !status.success());
        match (terminal.program.is_some(), failure) {
            (true, None) => screen.note("The program ended"),
            (true, Some(status)) => screen.note(&format!("The program ended with {status}")),
            (false, Some(status)) if screen.typed_at().is_none() => {
                screen.note(&format!("The shell ended with {status}"));
            }
            (false, _) => {
                drop(state);
                self.remove(id, shell);
            }
        }
    }

    fn remove(&self, id: u64, shell: &mut Shell) {
        let mut state = self.state.borrow_mut();
        let Some(at) = state
            .terminals
            .iter()
            .position(|terminal| terminal.id == id)
        else {
            return;
        };
        let screen = state.terminals.remove(at).screen;
        let next = state
            .terminals
            .get(at)
            .or(state.terminals.last())
            .map(|next| next.id);
        if state.front == id {
            state.front = next.unwrap_or(0);
        }
        drop(state);
        let had_keyboard = screen.as_ref().is_some_and(Screen::has_keyboard);
        if let Some(screen) = screen {
            screen.end();
        }
        if next.is_some() {
            self.wishes.keyboard.set(had_keyboard);
        } else if shell.is_view_shown(VIEW_TERMINAL) {
            hide(shell);
        }
    }

    pub(crate) fn bring_forward(&self, id: u64) {
        self.state.borrow_mut().front = id;
        self.wishes.keyboard.set(true);
    }

    pub(crate) fn close(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let front = self.state.borrow().front;
        self.close_one(front, cx);
        Ok(())
    }

    /// Closes a terminal. Asks first when a program would end with it.
    pub(crate) fn close_one(&self, id: u64, cx: &mut CommandContext<'_>) {
        self.after_look(id, Wanted::Close, cx);
    }

    fn close_now(&self, id: u64, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let screen = self.screen(id).filter(Screen::is_busy);
        let Some(screen) = screen else {
            self.remove(id, cx.shell);
            return Ok(());
        };
        let program = screen.program().unwrap_or_else(|| "A program".into());
        let question = Question {
            kind: "close-terminal",
            title: "Close the terminal?".into(),
            detail: format!("{program} is still running in it and would end."),
            agree: "Close",
            enter: Answer::Cancel,
        };
        cx.confirm_action(question, move |cx| {
            if let Some(terminals) = cx.services.get::<Terminals>() {
                terminals.remove(id, cx.shell);
            }
            Ok(())
        })
        .map_err(CommandError::failed)
    }

    pub(crate) fn copy(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let Some(text) = self.front().and_then(|screen| screen.selected_text()) {
            cx.shell.ask_desktop(DesktopRequest::Copy(text));
        }
        Ok(())
    }

    pub(crate) fn paste(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        cx.shell.show_view(view());
        self.wishes.paste.set(true);
        self.wishes.keyboard.set(true);
        Ok(())
    }

    pub(crate) fn clear(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let front = self.state.borrow().front;
        self.after_look(front, Wanted::Clear, cx);
        self.wishes.keyboard.set(true);
        Ok(())
    }
}

impl Terminal {
    /// Whether this is an earlier run of the program of `next` that has ended.
    fn is_last_run(&self, next: &Self) -> bool {
        self.program.is_some()
            && self.program == next.program
            && self.screen.as_ref().is_some_and(Screen::has_ended)
    }

    fn tab(&self, front: u64) -> Tab {
        let screen = self.screen.as_ref();
        let title = (self.program.clone()).or_else(|| screen.and_then(Screen::program));
        let folder = match screen {
            Some(screen) if screen.has_ended() => Some("ended".into()),
            Some(screen) => screen.folder().map(|folder| name_of(&folder)),
            None => None,
        };
        Tab {
            id: self.id,
            title: title.unwrap_or_else(|| "Terminal".into()),
            folder: folder.unwrap_or_else(|| self.folder.clone()),
            detail: screen.and_then(Screen::title).unwrap_or_default(),
            is_front: self.id == front,
        }
    }
}

impl DocumentObserver for Terminals {
    /// Starts a shell when the view comes to the front without one. While the
    /// projects of the last session are read, it is not known yet where.
    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        let is_needed = {
            let state = self.state.borrow();
            state.terminals.is_empty() && state.problem.is_none()
        };
        if is_needed && cx.shell.is_view_shown(VIEW_TERMINAL) && !self.workspace.is_discovering() {
            let had_wish = self.wishes.keyboard.get();
            self.start(self.workspace.shell_place());
            self.wishes.keyboard.set(had_wish);
        }
    }
}

impl ModuleResource for Terminals {
    fn shutdown(&self) {
        for terminal in self.state.take().terminals {
            let screens = [terminal.screen, terminal.starting];
            screens.iter().flatten().for_each(Screen::end);
        }
    }
}

/// Opens what a link in a terminal stands for.
pub(crate) fn follow(target: &Target, shell: &mut Shell) {
    match target {
        Target::File(path, point) => {
            retrowork_editor::open_source(shell, path, *point);
            shell.request_focus(FocusTarget::DocumentEditor);
        }
        Target::Page(address) => shell.ask_desktop(DesktopRequest::Browse(address.clone())),
    }
}

/// Hides the dock that has the terminals, and goes back to the document.
fn hide(shell: &mut Shell) {
    if let Some(dock) = shell.dock_of(&view()) {
        shell.set_dock_visible(dock, false);
    }
    shell.request_focus(FocusTarget::DocumentEditor);
}

/// Brings the news of the terminal `id` to the thread of the window. Returns
/// whether that worked.
fn tell(inbox: &Inbox, id: u64, news: News) -> bool {
    let may_wait = !matches!(news, News::Changed | News::Copied(_) | News::Names);
    let hear: Completion = Box::new(move |cx| {
        if let Some(terminals) = cx.services.get::<Terminals>() {
            terminals.heard(id, news, cx);
        }
    });
    if may_wait {
        inbox.post_blocking(hear).is_ok()
    } else {
        inbox.try_post(hear).is_ok()
    }
}

/// The last part of a path, or all of it for the root.
fn name_of(folder: &Path) -> String {
    (folder.file_name()).map_or_else(
        || folder.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}
