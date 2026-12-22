//! The core module: menus, the Output view and the commands every
//! application built on the platform has.

use std::{cell::RefCell, rc::Rc};

use serde_json::{Value, json};

use crate::{
    activation::ActivationContext,
    command::{Choice, CommandContext, CommandDefinition, CommandError},
    contribution::ViewLocation,
    id::{CommandId, MenuId, ViewId},
    model::{TextModel, Tone, ViewContent, ViewProvider},
    module::{
        ActivationError, Module, ModuleDirectory, ModuleManifest, ModuleState, PLATFORM_API_VERSION,
    },
    settings::{Setting, SettingDefinition},
    shell::{FocusTarget, OutputLog, Shell},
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
/// Id of the Help menu.
pub const MENU_HELP: &str = "help";

/// Id of the Output view in the bottom dock.
pub const VIEW_OUTPUT: &str = "output";

/// Opens the command palette (View > Command Palette…, Ctrl+Shift+P).
pub const COMMAND_PALETTE: &str = "workbench.command-palette";
/// Asks the front end to quit (File > Exit, Ctrl+Q).
pub const COMMAND_EXIT: &str = "workbench.exit";
/// Closes the active document (File > Close, Ctrl+W).
pub const COMMAND_CLOSE_DOCUMENT: &str = "workbench.close-document";
/// Brings the Output view forward (View > Output, Ctrl+4).
pub const COMMAND_SHOW_OUTPUT: &str = "output.show";
/// Empties the Output view (View > Clear Output, Ctrl+L).
pub const COMMAND_CLEAR_OUTPUT: &str = "output.clear";
/// Shows or hides the left dock (View > Left Dock, Ctrl+B).
pub const COMMAND_TOGGLE_LEFT_DOCK: &str = "view.toggle-left-dock";
/// Shows or hides the bottom dock (View > Bottom Dock, Ctrl+J).
pub const COMMAND_TOGGLE_BOTTOM_DOCK: &str = "view.toggle-bottom-dock";
/// Shows a view of the bottom dock in the right dock instead, or empties the
/// right dock (View > Right Pane). Argument: `view`, the view's id or null.
pub const COMMAND_RIGHT_PANE: &str = "view.right-pane";
/// Restores the docks of a fresh launch: default sizes and visibility, nothing
/// on the right and the first tab of each in front (View > Reset Layout, Ctrl+0).
pub const COMMAND_RESET_LAYOUT: &str = "view.reset-layout";
/// Writes every module and its state to the Output (Help > List Modules).
pub const COMMAND_LIST_MODULES: &str = "workbench.list-modules";

/// Whether the documents of the last session open again at start-up.
pub const SETTING_RESTORE_DOCUMENTS: &str = "workbench.restore-documents";

/// The module every platform starts with. It shares the shell's
/// [`OutputLog`] so that its Output view shows what handlers append, and
/// hands the platform the settings it registers.
pub(crate) struct CoreModule {
    pub(crate) output: Rc<OutputLog>,
    pub(crate) restore_documents: Rc<RefCell<Option<Setting<bool>>>>,
}

struct OutputView(Rc<OutputLog>);

/// None, and every view that can be in the right dock.
fn right_pane_choices(shell: &Shell) -> Vec<Choice> {
    let chosen = (shell.docked_views(ViewLocation::Right).first()).map(|view| &view.id);
    let none = Choice {
        id: "none".to_owned(),
        label: "None".to_owned(),
        args: json!({"view": null}),
        selected: chosen.is_none(),
        unavailable: None,
    };
    let views = shell.right_dock_choices().map(|view| Choice {
        id: view.id.to_string(),
        label: view.title.clone(),
        args: json!({"view": view.id}),
        selected: chosen == Some(&view.id),
        unavailable: None,
    });
    std::iter::once(none).chain(views).collect()
}

fn set_right_pane(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    let chosen = cx.args.and_then(|args| args.get("view"));
    let view = if chosen.is_some_and(Value::is_null) {
        None
    } else {
        let name = cx.string_arg("view")?;
        let view = (cx.shell.right_dock_choices())
            .find(|view| view.id.as_str() == name)
            .ok_or_else(|| {
                CommandError::InvalidArguments(format!("`{name}` is not a view of the bottom dock"))
            })?;
        Some(view.id.clone())
    };
    cx.shell.set_right_view(view);
    Ok(())
}

impl ViewProvider for OutputView {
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
        cx.menu(MenuId::literal(MENU_HELP), "Help", 900)?;

        cx.view(
            ViewId::literal(VIEW_OUTPUT),
            "Output",
            ViewLocation::Bottom,
            0,
            Rc::new(OutputView(Rc::clone(&self.output))),
        )?;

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

        cx.register_command(
            CommandDefinition::new(
                CommandId::literal(COMMAND_CLOSE_DOCUMENT),
                "Close Document",
                |cx| {
                    let index = cx
                        .shell
                        .active_document_index()
                        .ok_or_else(|| CommandError::failed("No document to close"))?;
                    let title = cx.shell.documents()[index].title.clone();
                    if cx.shell.close_document(index) {
                        cx.shell.set_status(format!("Closed {title}"));
                    }
                    Ok(())
                },
            )
            .available_when(|shell, _, _| {
                let index = shell
                    .active_document_index()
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
            100,
        )?;
        cx.key_binding("ctrl-w", CommandId::literal(COMMAND_CLOSE_DOCUMENT), None)?;

        cx.command(CommandId::literal(COMMAND_SHOW_OUTPUT), "Output", |cx| {
            cx.shell.show_view(ViewId::literal(VIEW_OUTPUT));
            Ok(())
        })?;
        cx.menu_item(
            MenuId::literal(MENU_VIEW),
            "output",
            "Output",
            CommandId::literal(COMMAND_SHOW_OUTPUT),
            None,
            900,
        )?;
        cx.key_binding("ctrl-4", CommandId::literal(COMMAND_SHOW_OUTPUT), None)?;

        cx.register_command(
            CommandDefinition::new(
                CommandId::literal(COMMAND_CLEAR_OUTPUT),
                "Clear Output",
                |cx| {
                    cx.shell.output().clear();
                    cx.shell.set_status("Output cleared");
                    Ok(())
                },
            )
            .available_when(|shell, _, _| {
                if shell.output().lines().is_empty() {
                    return Err("Output is already empty".into());
                }
                Ok(())
            }),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_VIEW),
            "clear-output",
            "Clear Output",
            CommandId::literal(COMMAND_CLEAR_OUTPUT),
            None,
            910,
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
                110,
            ),
        ] {
            cx.command(CommandId::literal(command), name, move |cx| {
                let visible = cx.shell.layout().is_visible(location);
                cx.shell.set_dock_visible(location, !visible);
                let state = if visible { "hidden" } else { "shown" };
                cx.shell.set_status(format!("{name} {state}"));
                Ok(())
            })?;
            cx.menu_item(
                MenuId::literal(MENU_VIEW),
                item,
                name,
                CommandId::literal(command),
                None,
                order,
            )?;
            cx.key_binding(chord, CommandId::literal(command), None)?;
        }

        cx.register_command(
            CommandDefinition::new(
                CommandId::literal(COMMAND_RIGHT_PANE),
                "Right Pane",
                set_right_pane,
            )
            .requires_arguments()
            .choices(|shell, _| right_pane_choices(shell))
            .choices_in_submenu(),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_VIEW),
            "right-pane",
            "Right Pane",
            CommandId::literal(COMMAND_RIGHT_PANE),
            None,
            115,
        )?;

        cx.command(
            CommandId::literal(COMMAND_RESET_LAYOUT),
            "Reset Layout",
            |cx| {
                cx.shell.reset_layout();
                cx.shell.set_status("Layout reset");
                Ok(())
            },
        )?;
        cx.menu_item(
            MenuId::literal(MENU_VIEW),
            "reset-layout",
            "Reset Layout",
            CommandId::literal(COMMAND_RESET_LAYOUT),
            None,
            120,
        )?;
        cx.key_binding("ctrl-0", CommandId::literal(COMMAND_RESET_LAYOUT), None)?;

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
                for report in &reports {
                    let manifest = &report.manifest;
                    let (state, tone) = match &report.state {
                        ModuleState::Active => ("active".to_owned(), Tone::Normal),
                        ModuleState::Rejected(reason) => {
                            (format!("REJECTED: {reason}"), Tone::Warning)
                        }
                    };
                    output.append(
                        format!(
                            "  {} {} [{}] {state}",
                            manifest.id, manifest.version, manifest.kind
                        ),
                        tone,
                    );
                }
                cx.shell.show_view(ViewId::literal(VIEW_OUTPUT));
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
