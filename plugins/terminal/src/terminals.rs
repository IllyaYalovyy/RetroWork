//! The terminals that are open.

use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    io,
    path::Path,
    rc::Rc,
    thread,
};

use retrowork_platform::{
    Answer, CommandContext, CommandError, DesktopRequest, DocumentObserver, FocusTarget,
    ModuleResource, Question, Setting, Shell, Tone, services::Inbox,
};
use retrowork_projects::{ProjectWorkspace, ShellPlace};
use serde_json::Value;

use crate::{
    TerminalModel, VIEW_TERMINAL,
    links::Target,
    screen::{News, Screen},
    view,
};

/// The terminals of the window, and which of them is in front.
pub struct Terminals {
    workspace: Rc<ProjectWorkspace>,
    shell: Setting<String>,
    inbox: Inbox,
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
    /// Why no shell could be started. The view does not try it again by itself.
    problem: Option<String>,
}

struct Terminal {
    id: u64,
    /// The name of the folder it was opened in.
    folder: String,
    /// `None` until the shell runs.
    screen: Option<Screen>,
}

/// How the view names a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tab {
    /// Tells the terminal from others.
    pub id: u64,
    /// The program at work in it.
    pub title: String,
    /// The folder of its shell.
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
}

impl Terminals {
    pub(crate) fn new(
        workspace: Rc<ProjectWorkspace>,
        shell: Setting<String>,
        inbox: Inbox,
    ) -> Self {
        Self {
            workspace,
            shell,
            inbox,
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
        let id = {
            let mut state = self.state.borrow_mut();
            state.last_id += 1;
            state.front = state.last_id;
            state.problem = None;
            let terminal = Terminal {
                id: state.last_id,
                folder: name_of(&place.folder),
                screen: None,
            };
            state.terminals.push(terminal);
            state.last_id
        };
        self.wishes.keyboard.set(true);
        let shell = Some(self.shell.get()).filter(|shell| !shell.is_empty());
        let inbox = self.inbox.clone();
        let start = move || {
            let news = inbox.clone();
            let command = place.command(shell.map(OsString::from));
            let screen = Screen::start(command, move |it| tell(&news, id, it));
            let _ = inbox.post_blocking(Box::new(move |cx| {
                if let Some(terminals) = cx.services.get::<Terminals>() {
                    terminals.started(id, screen, cx.shell);
                }
            }));
        };
        let _ = thread::Builder::new()
            .name("start terminal".into())
            .spawn(start);
    }

    fn started(&self, id: u64, screen: io::Result<Screen>, shell: &mut Shell) {
        match screen {
            Ok(screen) => {
                let mut state = self.state.borrow_mut();
                match state
                    .terminals
                    .iter_mut()
                    .find(|terminal| terminal.id == id)
                {
                    Some(terminal) => terminal.screen = Some(screen.clone()),
                    // It was closed before the shell ran.
                    None => return screen.end(),
                }
                drop(state);
                shell.trace_mut().record("terminal.started", id.to_string());
                if screen.has_ended() {
                    self.ended(id, shell);
                }
            }
            Err(error) => {
                let message = format!("Cannot start a shell: {error}");
                shell.output().append(&message, Tone::Error);
                let mut state = self.state.borrow_mut();
                state.terminals.retain(|terminal| terminal.id != id);
                state.front = state.terminals.last().map_or(0, |terminal| terminal.id);
                state.problem = Some(message);
            }
        }
    }

    /// Takes away a terminal whose shell ended. One that failed before the user
    /// typed anything stays, so that they can read why.
    fn ended(&self, id: u64, shell: &mut Shell) {
        let screen = {
            let state = self.state.borrow();
            let terminal = state.terminals.iter().find(|terminal| terminal.id == id);
            terminal.and_then(|terminal| terminal.screen.clone())
        };
        let Some(screen) = screen else {
            return;
        };
        match screen
            .status()
            .filter(|status| !status.success() && !screen.was_used())
        {
            Some(status) => screen.note(&format!("The shell ended with {status}")),
            None => self.remove(id, shell),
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
        self.close_one(front, cx)
    }

    /// Closes a terminal. Asks first when a program would end with it.
    pub(crate) fn close_one(
        &self,
        id: u64,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let program = {
            let state = self.state.borrow();
            let terminal = state.terminals.iter().find(|terminal| terminal.id == id);
            (terminal.and_then(|terminal| terminal.screen.as_ref()))
                .filter(|screen| screen.is_busy())
                .map(|screen| screen.program().unwrap_or_else(|| "A program".into()))
        };
        let Some(program) = program else {
            self.remove(id, cx.shell);
            return Ok(());
        };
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

    pub(crate) fn clear(&self, _: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let Some(screen) = self.front() {
            screen.clear();
        }
        self.wishes.keyboard.set(true);
        Ok(())
    }
}

impl Terminal {
    fn tab(&self, front: u64) -> Tab {
        let screen = self.screen.as_ref();
        let folder = screen.and_then(Screen::folder);
        Tab {
            id: self.id,
            title: screen
                .and_then(Screen::program)
                .unwrap_or_else(|| "Terminal".into()),
            folder: folder.map_or_else(|| self.folder.clone(), |folder| name_of(&folder)),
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
            if let Some(screen) = terminal.screen {
                screen.end();
            }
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
    match news {
        // Whatever arrives there makes the window draw again.
        News::Changed => inbox.try_post(Box::new(|_| {})).is_ok(),
        News::Copied(text) => {
            let copy = move |cx: &mut CommandContext<'_>| {
                cx.shell.ask_desktop(DesktopRequest::Copy(text));
            };
            inbox.try_post(Box::new(copy)).is_ok()
        }
        News::Ended => {
            let ended = move |cx: &mut CommandContext<'_>| {
                if let Some(terminals) = cx.services.get::<Terminals>() {
                    terminals.ended(id, cx.shell);
                }
            };
            inbox.post_blocking(Box::new(ended)).is_ok()
        }
    }
}

/// The last part of a path, or all of it for the root.
fn name_of(folder: &Path) -> String {
    (folder.file_name()).map_or_else(
        || folder.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}
