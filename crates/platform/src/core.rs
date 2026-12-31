//! The core module: menus, the Output pane and the commands every
//! application built on the platform has.

use std::{cell::RefCell, rc::Rc};

use serde_json::json;

use crate::{
    activation::ActivationContext,
    command::{Choice, CommandContext, CommandDefinition, CommandError},
    contribution::{MenuContext, StatusAction, StatusLabel, ViewLocation, ViewSpec},
    groups::{EditorGroup, SplitAxis},
    id::{CommandId, MenuId, ViewId},
    model::{TextModel, ViewContent, ViewProvider},
    module::{
        ActivationError, Module, ModuleDirectory, ModuleManifest, ModuleState, PLATFORM_API_VERSION,
    },
    path_list::{PathList, PathListView, VIEW_PATHS},
    program_questions::ProgramQuestions,
    review::ReviewCommand,
    settings::{Setting, SettingDefinition},
    shell::{FocusTarget, OutputLog, Shell},
    text::{Severity, Tone},
    words::counted,
};

/// Id of the core module. Its commands may be referenced by any module
/// without declaring a dependency.
pub const CORE_MODULE_ID: &str = "retrowork.core";

/// Id of the File menu.
pub const MENU_FILE: &str = "file";
/// Id of the View menu.
pub const MENU_VIEW: &str = "view";
/// Id of the Tools menu.
pub const MENU_TOOLS: &str = "tools";
/// Id of the Window menu, which has the docks, panels, tabs and editor groups.
pub const MENU_WINDOW: &str = "window";
/// Id of the Help menu.
pub const MENU_HELP: &str = "help";
/// Id of the menu whose items are listed in place of a document while none is
/// open. Those that cannot run then are left out.
pub const MENU_START: &str = "start";

/// Id of the Output pane in the bottom dock. It shows one of the views that modules
/// register at [`ViewLocation::Output`], its sources.
pub const VIEW_OUTPUT: &str = "output";
/// Id of the source of the Output pane with the messages of the application, which are
/// in [`Shell::output`].
pub const VIEW_MESSAGES: &str = "output.messages";

/// Opens the command palette (View > Command Palette…, Ctrl+Shift+P).
pub const COMMAND_PALETTE: &str = "workbench.command-palette";
/// Asks the front end to quit (File > Exit, Ctrl+Q).
pub const COMMAND_EXIT: &str = "workbench.exit";
/// Asks the front end to quit and to begin again with the same documents and the
/// unsaved texts of all of them.
pub const COMMAND_RESTART: &str = "workbench.restart";
/// Closes the active document (File > Close, Ctrl+W).
pub const COMMAND_CLOSE_DOCUMENT: &str = "workbench.close-document";
/// Shows the messages in the Output pane (View > Output, Ctrl+4).
pub const COMMAND_SHOW_OUTPUT: &str = "output.show";
/// Shows a source in the Output pane (View > Output Source and the button in the pane).
/// Argument: `view`, the source.
pub const COMMAND_OUTPUT_SOURCE: &str = "output.source";
/// Removes the messages in the Output pane (View > Clear Messages, Ctrl+L).
pub const COMMAND_CLEAR_OUTPUT: &str = "output.clear";
/// Shows or hides the left dock (Window > Left Dock, Ctrl+B).
pub const COMMAND_TOGGLE_LEFT_DOCK: &str = "view.toggle-left-dock";
/// Shows or hides the bottom dock (Window > Bottom Dock, Ctrl+J).
pub const COMMAND_TOGGLE_BOTTOM_DOCK: &str = "view.toggle-bottom-dock";
/// Shows or hides the right dock (Window > Right Dock, Ctrl+Shift+B).
pub const COMMAND_TOGGLE_RIGHT_DOCK: &str = "view.toggle-right-dock";
/// Brings a view to the front of its dock, giving it a tab if it has none
/// (Window > Panel). Argument: `view`.
pub const COMMAND_SHOW_PANEL: &str = "view.show-panel";
/// Shows a view in the right dock, or takes it out of there when it is shown
/// (Window > Show on the Right). Argument: `view`.
pub const COMMAND_SHOW_ON_RIGHT: &str = "view.show-on-right";
/// Puts the view in front of the dock that was used last into another dock
/// (Window > Move Panel and the menu of its tab). Argument: `to`, which is
/// `left`, `left-lower`, `bottom` or `right`.
pub const COMMAND_MOVE_PANEL: &str = "view.move-panel";
/// Takes away the tab in front of the dock that was used last (the menu of the
/// tab).
pub const COMMAND_CLOSE_PANEL: &str = "view.close-panel";
/// Restores what the profile in use had at first: the docks with their sizes and
/// tabs, and the toolbar (Window > Reset Layout, Ctrl+0).
pub const COMMAND_RESET_LAYOUT: &str = "view.reset-layout";
/// Writes every module and its state to the Output (Help > List Modules).
pub const COMMAND_LIST_MODULES: &str = "workbench.list-modules";
/// Shows the active document also in a second editor group on the right
/// (Window > Split Right, Ctrl+Alt+Shift+V).
pub const COMMAND_SPLIT_RIGHT: &str = "view.split-right";
/// Shows the active document also in a second editor group below
/// (Window > Split Down, Ctrl+Alt+Shift+D).
pub const COMMAND_SPLIT_DOWN: &str = "view.split-down";
/// Gives the other editor group the focus (Window > Focus Other Group,
/// Ctrl+Alt+Shift+O).
pub const COMMAND_FOCUS_OTHER_GROUP: &str = "view.focus-other-group";
/// Makes the focused editor group larger (Window > Grow Group).
pub const COMMAND_GROW_GROUP: &str = "view.grow-group";
/// Makes the focused editor group smaller (Window > Shrink Group).
pub const COMMAND_SHRINK_GROUP: &str = "view.shrink-group";
/// Closes the focused editor group and moves its tabs to the other
/// (Window > Close Group, Ctrl+Alt+Shift+W).
pub const COMMAND_CLOSE_GROUP: &str = "view.close-group";

/// Whether the documents of the last session open again at start-up.
pub const SETTING_RESTORE_DOCUMENTS: &str = "workbench.restore-documents";

/// The module every platform starts with. It shares the shell's
/// [`OutputLog`] so that the Output pane shows what handlers append, and
/// hands the platform the settings it registers.
pub(crate) struct CoreModule {
    pub(crate) output: Rc<OutputLog>,
    pub(crate) restore_documents: Rc<RefCell<Option<Setting<bool>>>>,
}

/// The Output pane. Each of its sources is a view of its own, which is drawn there.
struct OutputPane;

struct Messages(Rc<OutputLog>);

/// The sources of the Output pane. The one that it shows is selected.
fn source_choices(shell: &Shell) -> Vec<Choice> {
    let chosen = shell.active_view(ViewLocation::Output);
    (shell.output_sources().iter())
        .map(|source| Choice {
            id: source.id.to_string(),
            label: source.title.clone(),
            args: json!({"view": source.id}),
            selected: chosen == Some(&source.id),
            unavailable: None,
        })
        .collect()
}

/// Shows `source` in the Output pane, for the user to work there.
fn enter_source(shell: &mut Shell, source: ViewId) {
    shell.show_view(source.clone());
    shell.request_focus(FocusTarget::ViewText(source));
}

/// Every view of a dock. Those with a tab are selected.
fn panel_choices(shell: &Shell) -> Vec<Choice> {
    (shell.panels())
        .map(|view| Choice {
            id: view.id.to_string(),
            label: view.title.clone(),
            args: json!({"view": view.id}),
            selected: shell.has_view_tab(&view.id),
            unavailable: None,
        })
        .collect()
}

fn show_panel(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    let name = cx.string_arg("view")?;
    let source = output_source(cx.shell, name).map(|source| source.id.clone());
    let view = source.map_or_else(|| panel(cx).map(|panel| panel.id.clone()), Ok)?;
    cx.shell.show_view(view);
    Ok(())
}

fn output_source<'a>(shell: &'a Shell, name: &str) -> Option<&'a ViewSpec> {
    let mut sources = shell.output_sources().iter();
    sources.find(|source| source.id.as_str() == name)
}

/// The view that the argument `view` names.
fn panel<'a>(cx: &'a CommandContext<'_>) -> Result<&'a ViewSpec, CommandError> {
    let name = cx.string_arg("view")?;
    (cx.shell.panels())
        .find(|view| view.id.as_str() == name)
        .ok_or_else(|| CommandError::InvalidArguments(format!("`{name}` is not a view of a dock")))
}

/// Where a panel can be moved, with the words for it.
const PANEL_PLACES: [(ViewLocation, &str); 4] = [
    (ViewLocation::Left, "the Left"),
    (ViewLocation::LeftLower, "the Lower Left"),
    (ViewLocation::Bottom, "the Bottom"),
    (ViewLocation::Right, "the Right"),
];

/// The view that [`COMMAND_MOVE_PANEL`] and [`COMMAND_CLOSE_PANEL`] act on.
fn current_panel(shell: &Shell) -> Result<&ViewSpec, String> {
    shell
        .current_panel()
        .ok_or_else(|| "No panel is open".to_owned())
}

/// The docks that the current panel can go to. The one it is in is selected.
fn place_choices(shell: &Shell) -> Vec<Choice> {
    let Ok(panel) = current_panel(shell) else {
        return Vec::new();
    };
    let current = shell.layout().place_of(panel);
    PANEL_PLACES
        .map(|(place, words)| Choice {
            id: place.as_str().to_owned(),
            label: format!("{} to {words}", panel.title),
            args: json!({"to": place.as_str()}),
            selected: place == current,
            unavailable: None,
        })
        .into()
}

fn move_panel(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    let name = cx.string_arg("to")?;
    let (place, words) = (PANEL_PLACES.into_iter())
        .find(|(place, _)| place.as_str() == name)
        .ok_or_else(|| CommandError::InvalidArguments(format!("`{name}` is not a dock")))?;
    let panel = current_panel(cx.shell).map_err(CommandError::failed)?;
    let (view, title) = (panel.id.clone(), panel.title.clone());
    if cx.shell.layout().place_of(panel) != place {
        cx.shell.move_view(&view, place, None);
        cx.shell
            .set_status(format!("{title} moved to {}", words.to_lowercase()));
    }
    Ok(())
}

/// Registers the commands that act on the current panel, with the menu of its
/// tab.
fn register_panel_commands(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    cx.register_command(
        CommandDefinition::new(
            CommandId::literal(COMMAND_MOVE_PANEL),
            "Move Panel",
            move_panel,
        )
        .requires_arguments()
        .choices(|shell, _| place_choices(shell))
        .available_when(|shell, _, args| {
            let panel = current_panel(shell)?;
            let current = shell.layout().place_of(panel);
            match args.and_then(|args| args.get("to")?.as_str()) {
                Some(place) if place == current.as_str() => {
                    Err(format!("{} is there already", panel.title))
                }
                _ => Ok(()),
            }
        }),
    )?;
    cx.menu_item(
        MenuId::literal(MENU_WINDOW),
        "move-panel",
        "Move Panel",
        CommandId::literal(COMMAND_MOVE_PANEL),
        None,
        202,
    )?;
    for (order, (place, words)) in (10..).zip(PANEL_PLACES) {
        cx.context_menu_item(
            MenuContext::Panel,
            &format!("move-{}", place.as_str()),
            &format!("Move to {words}"),
            CommandId::literal(COMMAND_MOVE_PANEL),
            Some(json!({"to": place.as_str()})),
            order,
        )?;
    }
    cx.register_command(
        CommandDefinition::new(
            CommandId::literal(COMMAND_CLOSE_PANEL),
            "Close Panel",
            |cx| {
                let panel = current_panel(cx.shell).map_err(CommandError::failed)?;
                let view = panel.id.clone();
                cx.shell.close_view_tab(&view);
                Ok(())
            },
        )
        .available_when(|shell, _, _| current_panel(shell).map(drop)),
    )?;
    cx.context_menu_item(
        MenuContext::Panel,
        "close",
        "Close",
        CommandId::literal(COMMAND_CLOSE_PANEL),
        None,
        100,
    )
}

/// Every view that can be in the right dock. Those that are there are selected.
fn right_choices(shell: &Shell) -> Vec<Choice> {
    (shell.panels())
        .map(|view| Choice {
            id: view.id.to_string(),
            label: view.title.clone(),
            args: json!({"view": view.id}),
            selected: shell.is_on_right(view),
            unavailable: None,
        })
        .collect()
}

fn show_on_right(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    let view = panel(cx)?;
    let (id, shown) = (view.id.clone(), cx.shell.is_on_right(view));
    if shown {
        cx.shell.take_from_right(&id);
    } else {
        cx.shell.show_on_right(&id);
    }
    Ok(())
}

impl ViewProvider for OutputPane {
    fn content(&self, _shell: &Shell) -> ViewContent {
        ViewContent::Text(TextModel::default())
    }
}

impl ViewProvider for Messages {
    fn content(&self, _shell: &Shell) -> ViewContent {
        ViewContent::Text(TextModel {
            lines: self.0.lines(),
            empty_hint: "No output yet.".to_owned(),
            ..TextModel::default()
        })
    }
}

impl Module for CoreModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(CORE_MODULE_ID, "RetroWork Core", PLATFORM_API_VERSION)
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let restore = cx.setting(
            SettingDefinition::new(
                SETTING_RESTORE_DOCUMENTS,
                true,
                "Reopen the documents of the last session at start-up.",
            )
            .restart_required()
            .user_only(),
        )?;
        *self.restore_documents.borrow_mut() = Some(restore);
        cx.menu(MenuId::literal(MENU_FILE), "File", 0)?;
        cx.menu(MenuId::literal(MENU_VIEW), "View", 100)?;
        cx.menu(MenuId::literal(MENU_TOOLS), "Tools", 200)?;
        cx.menu(MenuId::literal(MENU_WINDOW), "Window", 800)?;
        cx.menu(MenuId::literal(MENU_HELP), "Help", 900)?;
        cx.popup_menu(MenuId::literal(MENU_START), "Start")?;

        cx.view(
            ViewId::literal(VIEW_OUTPUT),
            "Output",
            ViewLocation::Bottom,
            0,
            Rc::new(OutputPane),
        )?;
        cx.view(
            ViewId::literal(VIEW_MESSAGES),
            "Messages",
            ViewLocation::Output,
            0,
            Rc::new(Messages(Rc::clone(&self.output))),
        )?;

        let paths = Rc::<PathList>::default();
        let view = PathListView(Rc::clone(&paths));
        cx.provide(paths)?;
        cx.view(
            ViewId::literal(VIEW_PATHS),
            "Choose a Path",
            ViewLocation::Dialog,
            90,
            Rc::new(view),
        )?;
        ProgramQuestions::contribute(cx)?;
        cx.command(
            CommandId::literal(COMMAND_PALETTE),
            "Command Palette",
            |cx| {
                cx.shell.request_focus(FocusTarget::CommandPalette);
                Ok(())
            },
        )?;
        cx.menu_item(
            MenuId::literal(MENU_VIEW),
            "command-palette",
            "Command Palette…",
            CommandId::literal(COMMAND_PALETTE),
            None,
            0,
        )?;
        cx.menu_item(
            MenuId::literal(MENU_START),
            "command-palette",
            "Command Palette…",
            CommandId::literal(COMMAND_PALETTE),
            None,
            200,
        )?;
        cx.key_binding("ctrl-shift-p", CommandId::literal(COMMAND_PALETTE), None)?;

        cx.command(CommandId::literal(COMMAND_EXIT), "Exit", |cx| {
            cx.shell.request_quit();
            Ok(())
        })?;
        cx.menu_item(
            MenuId::literal(MENU_FILE),
            "exit",
            "Exit",
            CommandId::literal(COMMAND_EXIT),
            None,
            1000,
        )?;
        cx.key_binding("ctrl-q", CommandId::literal(COMMAND_EXIT), None)?;
        cx.command(CommandId::literal(COMMAND_RESTART), "Restart", |cx| {
            cx.shell.request_restart();
            Ok(())
        })?;

        cx.register_command(
            CommandDefinition::new(
                CommandId::literal(COMMAND_CLOSE_DOCUMENT),
                "Close Document",
                |cx| {
                    let document = cx
                        .shell
                        .front_document()
                        .ok_or_else(|| CommandError::failed("No document to close"))?;
                    let (id, title) = (document.id, document.title.clone());
                    let group = cx.shell.editor_groups().focused().id();
                    if cx.shell.close_tab(group, id) {
                        cx.shell.set_status(format!("Closed {title}"));
                    }
                    Ok(())
                },
            )
            .available_when(|shell, _, _| {
                let index = shell
                    .front_document()
                    .and_then(|document| shell.document_index(document.id))
                    .ok_or("No document to close")?;
                match shell.document_can_close(index) {
                    Err(crate::CloseError::Blocked(reason)) => Err(reason),
                    // Close can still ask the user to discard unsaved edits.
                    Ok(()) | Err(crate::CloseError::Unsaved { .. }) => Ok(()),
                }
            }),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_FILE),
            "close-document",
            "Close",
            CommandId::literal(COMMAND_CLOSE_DOCUMENT),
            None,
            200,
        )?;
        cx.key_binding("ctrl-w", CommandId::literal(COMMAND_CLOSE_DOCUMENT), None)?;

        cx.command(CommandId::literal(COMMAND_SHOW_OUTPUT), "Output", |cx| {
            enter_source(cx.shell, ViewId::literal(VIEW_MESSAGES));
            Ok(())
        })?;
        cx.menu_item(
            MenuId::literal(MENU_VIEW),
            "output",
            "Output",
            CommandId::literal(COMMAND_SHOW_OUTPUT),
            None,
            104,
        )?;
        cx.key_binding("ctrl-4", CommandId::literal(COMMAND_SHOW_OUTPUT), None)?;
        let choose = CommandId::literal(COMMAND_OUTPUT_SOURCE);
        cx.register_command(
            CommandDefinition::new(choose.clone(), "Output Source", |cx| {
                let name = cx.string_arg("view")?;
                let source = output_source(cx.shell, name).ok_or_else(|| {
                    CommandError::InvalidArguments(format!("`{name}` is not a source of Output"))
                })?;
                let source = source.id.clone();
                enter_source(cx.shell, source);
                Ok(())
            })
            .requires_arguments()
            .choices(|shell, _| source_choices(shell)),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_VIEW),
            "output-source",
            "Output Source",
            choose.clone(),
            None,
            105,
        )?;
        let pane = ViewId::literal(VIEW_OUTPUT);
        cx.view_action(pane.clone(), "list", choose.clone(), None, 0)?;
        cx.view_action_in_words(&pane, &choose)?;
        // Much of what fails in the background is reported nowhere else.
        let show = StatusAction::Command(CommandId::literal(COMMAND_SHOW_OUTPUT));
        cx.status_indicator("status.errors", 50, Some(show), |shell| {
            let count = shell.output().unseen_errors();
            if count == 0 {
                return None;
            }
            let lines = shell.output().lines();
            let last = lines.iter().rev().find(|line| line.tone == Tone::Error)?;
            let mut label = StatusLabel::new(format!("{} in Output", counted(count, "error")));
            label.detail = Some(format!("{}\nClick to show Output.", last.text));
            label.severity = Some(Severity::Error);
            Some(label)
        });

        cx.register_command(
            CommandDefinition::new(
                CommandId::literal(COMMAND_CLEAR_OUTPUT),
                "Clear Messages",
                |cx| {
                    cx.shell.output().clear();
                    cx.shell.set_status("Messages cleared");
                    Ok(())
                },
            )
            .available_when(|shell, _, _| {
                if shell.output().lines().is_empty() {
                    return Err("There are no messages".into());
                }
                Ok(())
            }),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_VIEW),
            "clear-output",
            "Clear Messages",
            CommandId::literal(COMMAND_CLEAR_OUTPUT),
            None,
            106,
        )?;
        cx.key_binding("ctrl-l", CommandId::literal(COMMAND_CLEAR_OUTPUT), None)?;

        for (command, name, item, location, chord, order) in [
            (
                COMMAND_TOGGLE_LEFT_DOCK,
                "Left Dock",
                "toggle-left-dock",
                ViewLocation::Left,
                "ctrl-b",
                100,
            ),
            (
                COMMAND_TOGGLE_BOTTOM_DOCK,
                "Bottom Dock",
                "toggle-bottom-dock",
                ViewLocation::Bottom,
                "ctrl-j",
                101,
            ),
            (
                COMMAND_TOGGLE_RIGHT_DOCK,
                "Right Dock",
                "toggle-right-dock",
                ViewLocation::Right,
                "ctrl-shift-b",
                102,
            ),
        ] {
            cx.register_command(
                CommandDefinition::new(CommandId::literal(command), name, move |cx| {
                    let visible = cx.shell.layout().is_visible(location);
                    cx.shell.set_dock_visible(location, !visible);
                    let state = if visible { "hidden" } else { "shown" };
                    cx.shell.set_status(format!("{name} {state}"));
                    Ok(())
                })
                .available_when(move |shell, _, _| {
                    if location == ViewLocation::Right && shell.docked_views(location).is_empty() {
                        return Err("The right dock is empty".into());
                    }
                    Ok(())
                })
                .checked_when(move |shell| {
                    shell.layout().is_visible(location) && shell.active_view(location).is_some()
                }),
            )?;
            cx.menu_item(
                MenuId::literal(MENU_WINDOW),
                item,
                name,
                CommandId::literal(command),
                None,
                order,
            )?;
            cx.key_binding(chord, CommandId::literal(command), None)?;
        }

        cx.register_command(
            CommandDefinition::new(CommandId::literal(COMMAND_SHOW_PANEL), "Panel", show_panel)
                .requires_arguments()
                .choices(|shell, _| panel_choices(shell)),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_WINDOW),
            "panel",
            "Panel",
            CommandId::literal(COMMAND_SHOW_PANEL),
            None,
            200,
        )?;

        cx.register_command(
            CommandDefinition::new(
                CommandId::literal(COMMAND_SHOW_ON_RIGHT),
                "Show on the Right",
                show_on_right,
            )
            .requires_arguments()
            .choices(|shell, _| right_choices(shell)),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_WINDOW),
            "show-on-right",
            "Show on the Right",
            CommandId::literal(COMMAND_SHOW_ON_RIGHT),
            None,
            201,
        )?;

        let first = crate::profiles::contribute(cx)?;
        crate::buttons::contribute(cx)?;
        cx.command(
            CommandId::literal(COMMAND_RESET_LAYOUT),
            "Reset Layout",
            move |cx| {
                let arrangement = first(cx.shell);
                cx.shell.reset_layout(arrangement);
                cx.shell.set_status("Layout reset");
                Ok(())
            },
        )?;
        cx.menu_item(
            MenuId::literal(MENU_WINDOW),
            "reset-layout",
            "Reset Layout",
            CommandId::literal(COMMAND_RESET_LAYOUT),
            None,
            210,
        )?;
        cx.key_binding("ctrl-0", CommandId::literal(COMMAND_RESET_LAYOUT), None)?;

        register_panel_commands(cx)?;
        register_group_commands(cx)?;
        crate::tabs::contribute(cx)?;
        register_review_commands(cx)?;
        for (command, words) in [
            (COMMAND_PALETTE, &["actions"] as &[_]),
            (COMMAND_EXIT, &["quit"] as &[_]),
            (COMMAND_CLOSE_DOCUMENT, &["tab"] as &[_]),
            (COMMAND_TOGGLE_LEFT_DOCK, &["sidebar", "explorer"] as &[_]),
            (COMMAND_TOGGLE_BOTTOM_DOCK, &["panel"] as &[_]),
            (COMMAND_TOGGLE_RIGHT_DOCK, &["pane", "sidebar"] as &[_]),
            (COMMAND_SHOW_ON_RIGHT, &["pane", "side by side"] as &[_]),
            (COMMAND_MOVE_PANEL, &["pane", "dock", "tab"] as &[_]),
            (COMMAND_CLOSE_PANEL, &["pane", "hide", "tab"] as &[_]),
            (COMMAND_SHOW_OUTPUT, &["console"] as &[_]),
            (COMMAND_CLEAR_OUTPUT, &["output"] as &[_]),
            (COMMAND_RESET_LAYOUT, &["default windows"] as &[_]),
            (COMMAND_SPLIT_RIGHT, &["side by side", "columns"] as &[_]),
            (COMMAND_SPLIT_DOWN, &["rows"] as &[_]),
        ] {
            cx.command_keywords(&CommandId::literal(command), words)?;
        }

        cx.command(
            CommandId::literal(COMMAND_LIST_MODULES),
            "List Modules",
            |cx| {
                let directory = cx
                    .services
                    .get::<ModuleDirectory>()
                    .ok_or_else(|| CommandError::failed("module directory is not available"))?;
                let output = cx.shell.output();
                let reports = directory.reports();
                output.append(format!("Modules ({}):", reports.len()), Tone::Info);
                for report in reports.iter() {
                    let manifest = &report.manifest;
                    let (state, tone) = match &report.state {
                        ModuleState::Active => ("active".to_owned(), Tone::Normal),
                        ModuleState::Rejected(reason) => {
                            (format!("REJECTED: {reason}"), Tone::Warning)
                        }
                        ModuleState::Failed(reason) => (format!("FAILED: {reason}"), Tone::Error),
                    };
                    output.append(
                        format!(
                            "  {} {} [{}] {state}",
                            manifest.id, manifest.version, manifest.kind
                        ),
                        tone,
                    );
                }
                cx.shell.show_view(ViewId::literal(VIEW_MESSAGES));
                cx.shell
                    .set_status(format!("Listed {} modules", reports.len()));
                Ok(())
            },
        )?;
        cx.menu_item(
            MenuId::literal(MENU_HELP),
            "list-modules",
            "List Modules",
            CommandId::literal(COMMAND_LIST_MODULES),
            None,
            0,
        )?;
        Ok(())
    }
}

/// The commands of a review of changed files. The front end carries them out.
fn register_review_commands(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    for command in ReviewCommand::ALL {
        let id = CommandId::literal(command.id());
        cx.register_command(
            CommandDefinition::new(id.clone(), command.title(), move |cx| {
                cx.shell.request_review_command(command);
                Ok(())
            })
            .available_when(|shell, _, _| {
                (shell.front_document())
                    .filter(|document| document.provider.is_review())
                    .map(drop)
                    .ok_or_else(|| "Open a review of changed files first".to_owned())
            })
            .hide_when_unavailable(),
        )?;
        let chord = match command {
            ReviewCommand::NextChange => "ctrl-alt-j",
            ReviewCommand::PreviousChange => "ctrl-alt-k",
            ReviewCommand::NextFile => "ctrl-alt-pagedown",
            ReviewCommand::PreviousFile => "ctrl-alt-pageup",
            ReviewCommand::RevertChange => "ctrl-alt-r",
            ReviewCommand::StageChange => "ctrl-alt-a",
            ReviewCommand::OtherPlace => "ctrl-alt-shift-m",
            ReviewCommand::ToggleFile => "ctrl-alt-x",
            ReviewCommand::ToggleSides
            | ReviewCommand::ToggleUnchanged
            | ReviewCommand::ToggleWhitespace
            | ReviewCommand::ToggleReviewed
            | ReviewCommand::HideUses => continue,
        };
        cx.key_binding(chord, id, None)?;
    }
    Ok(())
}

/// Why the group commands that need two editor groups cannot run.
const ONE_GROUP: &str = "There is one editor group";

fn two_groups(shell: &Shell) -> Result<(), String> {
    match shell.editor_groups().split() {
        Some(_) => Ok(()),
        None => Err(ONE_GROUP.into()),
    }
}

/// Split Right, Split Down, Focus Other Group, Grow Group, Shrink Group and
/// Close Group, in the Window menu and the context menu of a document tab.
fn register_group_commands(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let menu = || MenuId::literal(MENU_WINDOW);
    for (command, title, item, axis, chord, order) in [
        (
            COMMAND_SPLIT_RIGHT,
            "Split Right",
            "split-right",
            SplitAxis::Right,
            "ctrl-alt-shift-v",
            400,
        ),
        (
            COMMAND_SPLIT_DOWN,
            "Split Down",
            "split-down",
            SplitAxis::Down,
            "ctrl-alt-shift-d",
            401,
        ),
    ] {
        cx.register_command(
            CommandDefinition::new(CommandId::literal(command), title, move |cx| {
                let document = (cx.shell.front_document())
                    .ok_or_else(|| CommandError::failed("No document to split"))?;
                let (id, name) = (document.id, document.title.clone());
                cx.shell.split_document(axis, id);
                cx.shell.request_focus(FocusTarget::DocumentEditor);
                let place = match axis {
                    SplitAxis::Right => "on the right",
                    SplitAxis::Down => "below",
                };
                cx.shell.set_status(format!("{name} is also shown {place}"));
                Ok(())
            })
            .available_when(|shell, _, _| {
                shell
                    .front_document()
                    .map(drop)
                    .ok_or_else(|| "No document to split".to_owned())
            }),
        )?;
        cx.menu_item(
            menu(),
            item,
            title,
            CommandId::literal(command),
            None,
            order,
        )?;
        cx.context_menu_item(
            MenuContext::Tab,
            item,
            title,
            CommandId::literal(command),
            None,
            order,
        )?;
        cx.key_binding(chord, CommandId::literal(command), None)?;
    }

    cx.register_command(
        CommandDefinition::new(
            CommandId::literal(COMMAND_FOCUS_OTHER_GROUP),
            "Focus Other Group",
            |cx| {
                let groups = cx.shell.editor_groups();
                let focused = groups.focused().id();
                let other = (groups.groups().iter())
                    .map(EditorGroup::id)
                    .find(|group| *group != focused)
                    .ok_or_else(|| CommandError::failed(ONE_GROUP))?;
                cx.shell.focus_group(other);
                cx.shell.request_focus(FocusTarget::DocumentEditor);
                Ok(())
            },
        )
        .available_when(|shell, _, _| two_groups(shell))
        .hide_when_unavailable(),
    )?;
    cx.menu_item(
        menu(),
        "focus-other-group",
        "Focus Other Group",
        CommandId::literal(COMMAND_FOCUS_OTHER_GROUP),
        None,
        402,
    )?;
    cx.key_binding(
        "ctrl-alt-shift-o",
        CommandId::literal(COMMAND_FOCUS_OTHER_GROUP),
        None,
    )?;

    for (command, title, item, grow, order) in [
        (COMMAND_GROW_GROUP, "Grow Group", "grow-group", true, 403),
        (
            COMMAND_SHRINK_GROUP,
            "Shrink Group",
            "shrink-group",
            false,
            404,
        ),
    ] {
        cx.register_command(
            CommandDefinition::new(CommandId::literal(command), title, move |cx| {
                if !cx.shell.resize_focused_group(grow) {
                    let limit = if grow { "largest" } else { "smallest" };
                    cx.shell
                        .set_status(format!("The editor group is at its {limit} size"));
                }
                Ok(())
            })
            .available_when(|shell, _, _| two_groups(shell))
            .hide_when_unavailable(),
        )?;
        cx.menu_item(
            menu(),
            item,
            title,
            CommandId::literal(command),
            None,
            order,
        )?;
    }

    cx.register_command(
        CommandDefinition::new(
            CommandId::literal(COMMAND_CLOSE_GROUP),
            "Close Group",
            |cx| {
                let group = cx.shell.editor_groups().focused().id();
                if !cx.shell.close_group(group) {
                    return Err(CommandError::failed(ONE_GROUP));
                }
                cx.shell.request_focus(FocusTarget::DocumentEditor);
                cx.shell
                    .set_status("Closed the editor group; its documents stay open");
                Ok(())
            },
        )
        .available_when(|shell, _, _| two_groups(shell))
        .hide_when_unavailable(),
    )?;
    cx.menu_item(
        menu(),
        "close-group",
        "Close Group",
        CommandId::literal(COMMAND_CLOSE_GROUP),
        None,
        405,
    )?;
    cx.context_menu_item(
        MenuContext::Tab,
        "close-group",
        "Close Group",
        CommandId::literal(COMMAND_CLOSE_GROUP),
        None,
        405,
    )?;
    cx.key_binding(
        "ctrl-alt-shift-w",
        CommandId::literal(COMMAND_CLOSE_GROUP),
        None,
    )?;
    cx.context_menu_item(
        MenuContext::Tab,
        "close-document",
        "Close",
        CommandId::literal(COMMAND_CLOSE_DOCUMENT),
        None,
        200,
    )
}
