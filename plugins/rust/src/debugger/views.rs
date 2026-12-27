//! Workbench contributions for inspecting and interacting with a debug session.

use std::rc::Rc;

use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandError, CommandId, FocusTarget,
    InputModel, MenuId, ProfileSpec, Shell, TextLog, TextModel, TreeModel, ViewContent, ViewEvent,
    ViewId, ViewLocation, ViewProvider,
};

use super::{
    BUTTONS, Debugger, MENU, STOP,
    inspection::StackRow,
    panes::{Pane, expression},
    session::{Phase, Session},
};

const STACK: &str = "rust.debug.stack";
pub(super) const VARIABLES: &str = "rust.debug.variables";
pub(super) const WATCHES: &str = "rust.debug.watches";
pub(super) const CONSOLE: &str = "rust.debug.console";

#[derive(Clone, Copy)]
enum Panel {
    Stack,
    Variables,
    Watches,
    Console,
}

struct View {
    debugger: Rc<Debugger>,
    panel: Panel,
}

impl ViewProvider for View {
    fn content(&self, _: &Shell) -> ViewContent {
        let active = self.debugger.session.borrow();
        let session = active
            .as_ref()
            .filter(|session| session.phase != Phase::Stopping);
        let stopped = session.filter(|session| session.phase == Phase::Stopped);
        let input = |placeholder| input(self.debugger.generation.get(), placeholder);
        let idle = || TreeModel {
            empty_hint: "Nothing is being debugged".into(),
            ..TreeModel::default()
        };
        match self.panel {
            Panel::Stack => ViewContent::Tree(session.map_or_else(idle, Session::stack_tree)),
            Panel::Variables => {
                ViewContent::Tree(session.map_or_else(idle, Session::variables_tree))
            }
            Panel::Watches => ViewContent::Tree(session.map_or_else(
                || self.debugger.panes.watches.borrow().tree(false),
                Session::watches_tree,
            )),
            Panel::Console => {
                // What the last program wrote can be read until the next starts.
                let written = self.debugger.written.borrow();
                let console = (active.as_ref())
                    .map(|session| (&session.console, &session.root))
                    .or_else(|| written.as_ref().map(|(console, root)| (console, root)));
                ViewContent::InputText(
                    TextModel {
                        lines: console.map_or_else(TextLog::default, |(text, _)| text.lines()),
                        unfinished: console.map_or_else(Vec::new, |(text, _)| text.unfinished()),
                        folder: console.map(|(_, root)| root.clone()),
                        empty_hint: if session.is_some() {
                            "The program has not written anything yet".into()
                        } else {
                            "Nothing is being debugged".into()
                        },
                        ..TextModel::default()
                    },
                    stopped
                        .filter(|session| session.inspection.frame.is_some())
                        .map(|_| input("Evaluate in selected frame and press Enter")),
                )
            }
        }
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match self.panel {
            Panel::Variables => return self.debugger.row_event(Pane::Variables, event, cx),
            Panel::Watches => match event {
                ViewEvent::InputSubmitted(text) => return self.debugger.watch(&text, cx),
                event => return self.debugger.row_event(Pane::Watches, event, cx),
            },
            Panel::Stack | Panel::Console => {}
        }
        let mut active = self.debugger.session.borrow_mut();
        let Some(session) = active
            .as_mut()
            .filter(|session| session.phase != Phase::Stopping)
        else {
            return Ok(());
        };
        match (self.panel, event) {
            (
                Panel::Stack,
                ref event @ (ViewEvent::TreeSelect(ref key) | ViewEvent::TreeActivate(ref key)),
            ) if session.phase == Phase::Stopped => {
                match StackRow::read(key) {
                    Some(StackRow::Thread(id)) => {
                        if session.thread != Some(id) {
                            session.select_thread(id).map_err(CommandError::failed)?;
                        }
                        cx.shell.trace_mut().record("debug.thread", id.to_string());
                    }
                    // The row may be of the stop before.
                    Some(StackRow::Frame(id)) if !session.has_frame(id) => return Ok(()),
                    Some(StackRow::Frame(id)) => {
                        session.select_frame(id, cx).map_err(CommandError::failed)?;
                    }
                    None => {}
                }
                session.inspection.row = Some(key.clone());
                drop(active);
                self.debugger
                    .wait_a_moment()
                    .map_err(CommandError::failed)?;
                if matches!(event, ViewEvent::TreeActivate(_)) {
                    cx.shell.request_focus(FocusTarget::DocumentEditor);
                }
            }
            (Panel::Console, ViewEvent::InputSubmitted(text)) => {
                session
                    .evaluate_console(expression(&text)?.to_owned())
                    .map_err(CommandError::failed)?;
                cx.shell.trace_mut().record("debug.console", "evaluated");
            }
            (Panel::Console, ViewEvent::OpenPlace(path, point)) => {
                retrowork_editor::open_source(cx.shell, &path, point);
                cx.shell.request_focus(FocusTarget::DocumentEditor);
            }
            _ => {}
        }
        Ok(())
    }
}

fn input(revision: u64, placeholder: &str) -> InputModel {
    InputModel {
        revision,
        placeholder: placeholder.into(),
        clear_on_submit: true,
        ..InputModel::default()
    }
}

/// The arrangement while a program is debugged: its values beside the text, the
/// calls that led there below the projects and what it writes at the bottom, so
/// that nothing covers another. The console stays behind, since it has what the
/// program wrote.
pub(super) fn profile() -> ProfileSpec {
    ProfileSpec::new("debug", "Debug", 10)
        .view(ViewId::literal(VARIABLES), ViewLocation::Right)
        .view(ViewId::literal(WATCHES), ViewLocation::Right)
        .view(ViewId::literal(STACK), ViewLocation::LeftLower)
        .view(ViewId::literal(CONSOLE), ViewLocation::Bottom)
        .buttons(BUTTONS)
        .during(CommandId::literal(STOP))
        .keep(ViewId::literal(CONSOLE))
}

pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    debugger: &Rc<Debugger>,
) -> Result<(), ActivationError> {
    // Behind the panes that the bottom dock shows without a debugger.
    for (view_order, (panel, id, item, title, menu_order)) in (70..).zip([
        (Panel::Stack, STACK, "stack", "Call Stack", 300),
        (Panel::Variables, VARIABLES, "variables", "Variables", 301),
        (Panel::Watches, WATCHES, "watches", "Watches", 302),
        (Panel::Console, CONSOLE, "console", "Debug Console", 303),
    ]) {
        let view = ViewId::literal(id);
        let provider = View {
            debugger: debugger.clone(),
            panel,
        };
        cx.view(
            view.clone(),
            title,
            ViewLocation::Bottom,
            view_order,
            Rc::new(provider),
        )?;
        cx.view_on_demand(&view)?;
        let title = if matches!(panel, Panel::Stack) {
            "Threads and Call Stack"
        } else {
            title
        };
        let command = CommandId::literal(id);
        cx.command(command.clone(), title, move |cx| {
            cx.shell.show_view(view.clone());
            Ok(())
        })?;
        let menu = MenuId::literal(MENU);
        cx.menu_item(menu, item, title, command, None, menu_order)?;
    }
    Ok(())
}
