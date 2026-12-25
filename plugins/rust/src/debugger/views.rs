//! Workbench contributions for inspecting and interacting with a debug session.

use std::{cell::RefCell, path::PathBuf, rc::Rc};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    DocumentId, FocusTarget, InputModel, MenuId, ProfileSpec, Shell, TextLog, TextModel, TreeModel,
    TreeNode, ViewContent, ViewEvent, ViewId, ViewLocation, ViewProvider,
};

use super::{
    BUTTONS, Debugger, MENU, STOP,
    inspection::StackRow,
    session::{Phase, Rule},
};

const STACK: &str = "rust.debug.stack";
const VARIABLES: &str = "rust.debug.variables";
const WATCHES: &str = "rust.debug.watches";
const CONSOLE: &str = "rust.debug.console";
const BREAKPOINT: &str = "rust.debug.breakpoint-options";

#[derive(Clone, Copy)]
enum Panel {
    Stack,
    Variables,
    Watches,
    Console,
    Breakpoint,
}

struct View {
    debugger: Rc<Debugger>,
    panel: Panel,
    breakpoint: Rc<RefCell<Option<BreakpointEdit>>>,
}

#[derive(Clone)]
struct BreakpointEdit {
    generation: u64,
    document: DocumentId,
    revision: u64,
    root: PathBuf,
    file: PathBuf,
    line: usize,
    rule: Option<Rule>,
}

impl View {
    fn breakpoint(&self, shell: &Shell) -> Option<BreakpointEdit> {
        let edit = self.breakpoint.borrow();
        let edit = edit.as_ref()?;
        let source = shell.document(edit.document)?.provider.session()?;
        if source.path() != edit.file || source.revision() != edit.revision {
            return None;
        }
        if edit.generation != self.debugger.generation.get()
            || !self
                .debugger
                .breakpoints
                .borrow()
                .saved
                .get(&edit.root)
                .and_then(|lines| lines.get(&edit.file))
                .is_some_and(|lines| lines.contains(&edit.line))
        {
            return None;
        }
        Some(edit.clone())
    }
}

impl ViewProvider for View {
    fn content(&self, shell: &Shell) -> ViewContent {
        let active = self.debugger.session.borrow();
        let session = active
            .as_ref()
            .filter(|session| session.phase != Phase::Stopping);
        let inactive = if session.is_some() {
            "Pause execution to inspect a frame"
        } else {
            "No active debug session"
        };
        let stopped = session.filter(|session| session.phase == Phase::Stopped);
        let input = |placeholder| input(self.debugger.generation.get(), placeholder);
        match self.panel {
            Panel::Stack => ViewContent::Tree(stopped.map_or_else(
                || TreeModel {
                    empty_hint: inactive.into(),
                    ..TreeModel::default()
                },
                |session| session.inspection.stack(session.thread),
            )),
            Panel::Variables => ViewContent::ComponentTree(stopped.map_or_else(
                || TreeModel {
                    empty_hint: inactive.into(),
                    ..TreeModel::default()
                },
                |session| session.inspection.values.tree(),
            )),
            Panel::Watches => {
                let Some(session) = session else {
                    return ViewContent::Tree(TreeModel {
                        empty_hint: inactive.into(),
                        ..TreeModel::default()
                    });
                };
                let selected = session.selected_watch;
                let mut roots = vec![TreeNode::leaf("new", "New watch")];
                roots.extend(session.watches.iter().map(|(id, watch)| {
                    let value = if watch.result.is_empty() {
                        "Waiting for a stopped frame"
                    } else {
                        &watch.result
                    };
                    TreeNode::leaf(id.to_string(), format!("{} = {value}", watch.expression))
                }));
                if selected.is_some() {
                    roots.push(TreeNode::leaf("remove", "Remove selected watch"));
                }
                ViewContent::Tree(TreeModel {
                    roots,
                    selected: Some(selected.map_or_else(|| "new".into(), |id| id.to_string())),
                    input: Some(input(if selected.is_some() {
                        "Replace selected expression and press Enter"
                    } else {
                        "Add expression and press Enter"
                    })),
                    ..TreeModel::default()
                })
            }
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
                            "No debugger output yet".into()
                        } else {
                            inactive.into()
                        },
                        ..TextModel::default()
                    },
                    stopped
                        .filter(|session| session.inspection.frame.is_some())
                        .map(|_| input("Evaluate in selected frame and press Enter")),
                )
            }
            Panel::Breakpoint => {
                let mut model = TreeModel {
                    empty_hint: "Breakpoint options are unavailable".into(),
                    ..TreeModel::default()
                };
                if let (Some(session), Some(edit)) = (session, self.breakpoint(shell)) {
                    for (rule, supported, id, title) in [
                        (
                            Rule::Condition,
                            session.conditional,
                            "condition",
                            "Condition",
                        ),
                        (Rule::Hit, session.hit_conditional, "hit", "Hit count"),
                    ] {
                        if supported {
                            let current =
                                session.rule(&edit.file, edit.line, rule).unwrap_or("None");
                            model
                                .roots
                                .push(TreeNode::leaf(id, format!("{title}: {current}")));
                            if edit.rule == Some(rule) {
                                model.selected = Some(id.into());
                                model.input =
                                    Some(input("Enter a value, or submit an empty field to clear"));
                            }
                        }
                    }
                }
                ViewContent::Tree(model)
            }
        }
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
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
                    Some(StackRow::Frame(id)) => {
                        session.select_frame(id, cx).map_err(CommandError::failed)?;
                    }
                    None => {}
                }
                session.inspection.row = Some(key.clone());
                if matches!(event, ViewEvent::TreeActivate(_)) {
                    cx.shell.request_focus(FocusTarget::DocumentEditor);
                }
            }
            (Panel::Variables, ViewEvent::TreeToggle(key)) if session.phase == Phase::Stopped => {
                if let Ok(key) = key.parse() {
                    session.toggle_value(key);
                    cx.shell
                        .trace_mut()
                        .record("debug.variables.toggle", key.to_string());
                }
            }
            (Panel::Watches, ViewEvent::TreeSelect(id)) => match id.as_str() {
                "new" => session.selected_watch = None,
                "remove" => {
                    if let Some(id) = session.selected_watch.take() {
                        session.remove_watch(id);
                        cx.shell.trace_mut().record("debug.watch", "removed");
                    }
                }
                _ => {
                    session.selected_watch = id
                        .parse()
                        .ok()
                        .filter(|id| session.watches.contains_key(id));
                }
            },
            (Panel::Watches, ViewEvent::InputSubmitted(text)) => {
                let text = expression(&text)?;
                let selected = session.selected_watch.take();
                session
                    .save_watch(selected, text.to_owned())
                    .map_err(CommandError::failed)?;
                cx.shell.trace_mut().record(
                    "debug.watch",
                    if selected.is_some() {
                        "edited"
                    } else {
                        "added"
                    },
                );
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
            (Panel::Breakpoint, ViewEvent::TreeSelect(id)) => {
                let rule = match id.as_str() {
                    "condition" if session.conditional => Rule::Condition,
                    "hit" if session.hit_conditional => Rule::Hit,
                    _ => return Ok(()),
                };
                if let Some(edit) = self.breakpoint.borrow_mut().as_mut() {
                    edit.rule = Some(rule);
                }
            }
            (Panel::Breakpoint, ViewEvent::InputSubmitted(text)) => {
                let Some(edit) = self.breakpoint(cx.shell) else {
                    return Ok(());
                };
                let Some(rule) = edit.rule.filter(|rule| match rule {
                    Rule::Condition => session.conditional,
                    Rule::Hit => session.hit_conditional,
                }) else {
                    return Ok(());
                };
                let value = if text.trim().is_empty() {
                    None
                } else {
                    Some(expression(&text)?.to_owned())
                };
                session.set_rule(edit.file, edit.line, rule, value);
                cx.shell.trace_mut().record(
                    "debug.breakpoint.rule",
                    match rule {
                        Rule::Condition => "condition",
                        Rule::Hit => "hit count",
                    },
                );
            }
            _ => {}
        }
        Ok(())
    }
}

fn expression(text: &str) -> Result<&str, CommandError> {
    let text = text.trim();
    if text.is_empty() || text.len() > 2048 {
        return Err(CommandError::failed(
            "enter an expression of 1 to 2048 bytes",
        ));
    }
    Ok(text)
}

fn input(revision: u64, placeholder: &str) -> InputModel {
    InputModel {
        revision,
        placeholder: placeholder.into(),
        clear_on_submit: true,
        ..InputModel::default()
    }
}

fn breakpoint_target(debugger: &Debugger, shell: &Shell) -> Result<BreakpointEdit, String> {
    let active = debugger.session.borrow();
    let session = active
        .as_ref()
        .filter(|session| session.phase != Phase::Stopping)
        .ok_or("start a debug session first")?;
    if !session.conditional && !session.hit_conditional {
        return Err("the adapter does not support breakpoint options".into());
    }
    let click = super::toggle_target(shell, &debugger.workspace)?;
    let file = shell
        .document(click.document)
        .and_then(|doc| doc.provider.session())
        .ok_or("open the breakpoint's source first")?
        .path();
    if !debugger
        .breakpoints
        .borrow()
        .saved
        .get(&session.root)
        .and_then(|files| files.get(&file))
        .is_some_and(|lines| lines.contains(&click.line))
    {
        return Err("place the cursor on a breakpoint in the debug project".into());
    }
    Ok(BreakpointEdit {
        generation: debugger.generation.get(),
        document: click.document,
        revision: click.revision,
        root: session.root.clone(),
        file,
        line: click.line,
        rule: None,
    })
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
    let breakpoint = Rc::new(RefCell::new(None));
    for (order, (panel, id, item, title, location)) in [
        (
            Panel::Stack,
            STACK,
            "stack",
            "Call Stack",
            ViewLocation::Bottom,
        ),
        (
            Panel::Variables,
            VARIABLES,
            "variables",
            "Variables",
            ViewLocation::Bottom,
        ),
        (
            Panel::Watches,
            WATCHES,
            "watches",
            "Watches",
            ViewLocation::Bottom,
        ),
        (
            Panel::Console,
            CONSOLE,
            "console",
            "Debug Console",
            ViewLocation::Bottom,
        ),
        (
            Panel::Breakpoint,
            BREAKPOINT,
            "breakpoint-options",
            "Breakpoint Options…",
            ViewLocation::Dialog,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let view = ViewId::literal(id);
        let command = CommandId::literal(id);
        let menu_order = 40 + order as i32;
        // Keep the existing bottom dock tabs ahead of the debugger views.
        let view_order = 70 + order as i32;
        cx.view(
            view.clone(),
            title,
            location,
            view_order,
            Rc::new(View {
                debugger: debugger.clone(),
                panel,
                breakpoint: breakpoint.clone(),
            }),
        )?;
        if location != ViewLocation::Dialog {
            cx.view_on_demand(&view)?;
        }
        let debugger = debugger.clone();
        let edit = breakpoint.clone();
        let title = if matches!(panel, Panel::Stack) {
            "Threads and Call Stack"
        } else {
            title
        };
        let mut definition = CommandDefinition::new(command.clone(), title, {
            let debugger = debugger.clone();
            move |cx| {
                if matches!(panel, Panel::Breakpoint) {
                    edit.replace(Some(
                        breakpoint_target(&debugger, cx.shell).map_err(CommandError::failed)?,
                    ));
                }
                cx.shell.show_view(view.clone());
                Ok(())
            }
        });
        if matches!(panel, Panel::Breakpoint) {
            definition = definition
                .available_when(move |shell, _, _| breakpoint_target(&debugger, shell).map(drop))
                .hide_when_unavailable();
        }
        cx.register_command(definition)?;
        cx.menu_item(
            MenuId::literal(MENU),
            item,
            title,
            command,
            None,
            menu_order,
        )?;
    }
    Ok(())
}
