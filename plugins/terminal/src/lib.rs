//! Terminal: a bundled module that runs the user's shell in a view.
//!
//! The **Terminal** view has one or more terminals. A terminal starts in the
//! folder of the active project, or in one chosen in a tree, with the tools of
//! that project. A click on a file with a line, as compilers print it, opens
//! the file there.
//!
//! Programs in a terminal get nearly all keys. What the application keeps for
//! its shortcuts is told by [`KeyPress::meaning`].
//!
//! The view model of the view is native. The module of the terminal view draws
//! it.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod device;
mod keys;
mod links;
mod picture;
mod screen;
mod terminals;

use std::rc::Rc;

pub use alacritty_terminal::{
    event::WindowSize,
    grid::Scroll,
    term::{TermMode, cell::Flags},
    vte::ansi::{Color, CursorShape, NamedColor, Rgb},
};
use retrowork_host::work::Works;
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    Dependency, MenuContext, MenuId, Module, ModuleManifest, NativeModel, NativeProvider,
    SettingDefinition, Shell, ViewId, ViewLocation,
    core::{MENU_TOOLS, MENU_VIEW},
};
use retrowork_projects::ProjectWorkspace;
use semver::Version;

pub use keys::{KeyPress, Meaning};
pub use links::{Link, Target};
pub use picture::{Cursor, Look, Part, Picture};
pub use screen::{Colors, News, Place, Screen, Selecting, Start};
pub use terminals::{Tab, Terminals, Wishes};

/// Module id.
pub const MODULE_ID: &str = "retrowork.terminal";
/// The view that shows the terminals.
pub const VIEW_TERMINAL: &str = "terminal";
/// Shows the terminal and gives it the keyboard, or hides it if it has it.
pub const COMMAND_SHOW: &str = "terminal.show";
/// Starts another terminal in the folder of the project.
pub const COMMAND_NEW: &str = "terminal.new";
/// Starts a terminal in the folder that is selected in a tree.
pub const COMMAND_OPEN: &str = "terminal.open";
/// Closes the terminal in front.
pub const COMMAND_CLOSE: &str = "terminal.close";
/// Runs what Run would start in a terminal.
pub const COMMAND_RUN: &str = "terminal.run";
/// Puts the text that is selected in the terminal on the clipboard.
pub const COMMAND_COPY: &str = "terminal.copy";
/// Types the text on the clipboard into the terminal.
pub const COMMAND_PASTE: &str = "terminal.paste";
/// Removes the text in the terminal.
pub const COMMAND_CLEAR: &str = "terminal.clear";

/// What the view draws.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalModel {
    /// All terminals, in the order they were opened.
    pub tabs: Vec<Tab>,
    /// The terminal in front. `None` while it starts.
    pub screen: Option<Screen>,
    /// Why there is no terminal.
    pub problem: Option<String>,
    /// What the view does as soon as it can.
    pub wishes: Rc<Wishes>,
}

/// What the user asks for in the view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalEvent {
    /// Another terminal.
    New,
    /// The terminal with this id in front.
    Show(u64),
    /// The terminal with this id closed.
    Close(u64),
    /// What a link in the text stands for.
    Open(Target),
}

impl NativeModel for TerminalModel {
    type Event = TerminalEvent;
}

/// The Terminal module. It depends on Editor and Projects.
pub struct TerminalModule;

impl Module for TerminalModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Terminal", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }

    fn works(&self, works: &mut Works) {
        works.add::<device::RunInTerminal>();
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let workspace = cx.require_service::<ProjectWorkspace>()?;
        let shell = cx.setting(
            SettingDefinition::new(
                "terminal.shell",
                String::new(),
                "The program that a new terminal runs. Leave empty for your login shell.",
            )
            .user_only(),
        )?;
        let hosts = [cx.host(), cx.own_host()];
        let terminals = Terminals::new(Rc::clone(&workspace), shell, cx.inbox(), hosts);
        let terminals = Rc::new(terminals);
        let programs = Rc::downgrade(&terminals);
        workspace.show_programs(move |program, shell| {
            if let Some(terminals) = programs.upgrade() {
                terminals.run(program, shell);
            }
        });
        cx.provide(Rc::clone(&terminals))?;
        cx.manage(terminals.clone());
        cx.observe_documents(terminals.clone());
        let pane = Rc::new(Pane(Rc::clone(&terminals)));
        cx.view(view(), "Terminal", ViewLocation::Bottom, 60, pane)?;
        contribute_run(cx, workspace)?;
        contribute_commands(cx, &terminals)
    }
}

pub(crate) fn view() -> ViewId {
    ViewId::literal(VIEW_TERMINAL)
}

fn contribute_run(
    cx: &mut ActivationContext<'_>,
    workspace: Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    let title = "Run in Terminal";
    let run = CommandId::literal(COMMAND_RUN);
    let known = Rc::clone(&workspace);
    cx.register_command(
        CommandDefinition::new(run.clone(), title, move |cx| workspace.run_in_terminal(cx))
            .available_when(move |_, _, _| known.run_in_terminal_available()),
    )?;
    cx.command_keywords(&run, &["input", "interactive"])?;
    let menu = MenuId::literal(retrowork_projects::MENU_RUN);
    cx.menu_item(menu, "run-in-terminal", title, run, None, 11)
}

fn contribute_commands(
    cx: &mut ActivationContext<'_>,
    terminals: &Rc<Terminals>,
) -> Result<(), ActivationError> {
    type Run = fn(&Terminals, &mut CommandContext<'_>) -> Result<(), CommandError>;
    type Check = fn(&Terminals) -> Result<(), String>;
    let handler = |run: Run| {
        let terminals = Rc::clone(terminals);
        move |cx: &mut CommandContext<'_>| run(&terminals, cx)
    };
    let menu = || MenuId::literal(MENU_VIEW);
    let show = CommandId::literal(COMMAND_SHOW);
    cx.command(show.clone(), "Terminal", handler(Terminals::toggle))?;
    cx.command_keywords(&show, &["shell", "console", "command line"])?;
    cx.key_binding("ctrl-`", show.clone(), None)?;
    cx.menu_item(menu(), "terminal", "Terminal", show, None, 106)?;

    let new = CommandId::literal(COMMAND_NEW);
    cx.command(new.clone(), "New Terminal", handler(Terminals::open))?;
    // Ctrl+Shift+` on most keyboards.
    cx.key_binding("ctrl-~", new.clone(), None)?;
    let tools = MenuId::literal(MENU_TOOLS);
    cx.menu_item(tools, "new-terminal", "New Terminal", new.clone(), None, 5)?;
    cx.view_action(view(), "plus", new.clone(), None, 0)?;

    let open = CommandId::literal(COMMAND_OPEN);
    let places = Rc::clone(terminals);
    cx.register_command(
        CommandDefinition::new(
            open.clone(),
            "Open in Terminal",
            handler(Terminals::open_selected),
        )
        .available_when(move |_, _, args| places.can_open_selected(args))
        .in_context_when_available(),
    )?;
    cx.key_binding("alt-shift-t", open.clone(), None)?;
    for tree in [
        retrowork_projects::VIEW_TREE,
        retrowork_projects::VIEW_FILES,
    ] {
        cx.context_menu_item(
            MenuContext::TreeNode(ViewId::literal(tree)),
            "open-in-terminal-view",
            "Open in Terminal",
            open.clone(),
            Some(serde_json::json!({ "tree": true })),
            302,
        )?;
    }

    // The items of the menu in the terminal, by group.
    let items: [(&str, &str, Run, Check, i32); 4] = [
        (
            COMMAND_COPY,
            "Copy",
            Terminals::copy,
            Terminals::can_copy,
            1,
        ),
        (
            COMMAND_PASTE,
            "Paste",
            Terminals::paste,
            Terminals::has_running,
            2,
        ),
        (
            COMMAND_CLEAR,
            "Clear",
            Terminals::clear,
            Terminals::has_running,
            101,
        ),
        (
            COMMAND_CLOSE,
            "Close Terminal",
            Terminals::close,
            Terminals::has_one,
            202,
        ),
    ];
    let context = MenuContext::Content(view());
    cx.context_menu_item(context.clone(), "new", "New Terminal", new, None, 201)?;
    for (id, title, run, check, order) in items {
        let command = CommandId::literal(id);
        let known = Rc::clone(terminals);
        // Other parts of the application have a Copy and a Paste too.
        let long_title = match id {
            COMMAND_CLOSE => title.to_owned(),
            _ => format!("{title} in Terminal"),
        };
        cx.register_command(
            CommandDefinition::new(command.clone(), &long_title, handler(run))
                .available_when(move |_, _, _| check(&known)),
        )?;
        let name = id.trim_start_matches("terminal.");
        cx.context_menu_item(context.clone(), name, title, command, None, order)?;
    }
    Ok(())
}

/// Shows the terminals and carries out what the user asks for there.
struct Pane(Rc<Terminals>);

impl NativeProvider for Pane {
    type Model = TerminalModel;

    fn model(&self, _: &Shell) -> TerminalModel {
        self.0.model()
    }

    fn handle_native(
        &self,
        event: &TerminalEvent,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        match event {
            TerminalEvent::New => self.0.open(cx),
            TerminalEvent::Show(id) => {
                self.0.bring_forward(*id);
                Ok(())
            }
            TerminalEvent::Close(id) => {
                self.0.close_one(*id, cx);
                Ok(())
            }
            TerminalEvent::Open(target) => {
                terminals::follow(target, cx.shell);
                Ok(())
            }
        }
    }
}
