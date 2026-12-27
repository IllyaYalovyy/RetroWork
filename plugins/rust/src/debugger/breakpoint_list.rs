//! The pane with the breakpoints of the open projects, and beside the list what
//! the chosen one does.

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    FieldInput, FieldValue, FocusTarget, FormField, FormModel, FormSection, GutterClick,
    MenuContext, MenuId, RowAction, Shell, TextPoint, TreeModel, TreeNode, ViewContent, ViewEvent,
    ViewId, ViewLocation, ViewProvider, changes::Staged,
};
use serde_json::{Value, json};

use super::{
    Debugger, MENU,
    breakpoints::{Breakpoint, Breakpoints, KIND, Placed},
    panes::expression,
    toggle_target,
};

const VIEW: &str = "rust.debug.breakpoints";
const EDIT: &str = "rust.debug.edit-breakpoint";
const REMOVE: &str = "rust.debug.remove-breakpoint";
const REMOVE_ALL: &str = "rust.debug.remove-breakpoints";
const CONDITION: &str = "condition";
const SKIP: &str = "skip";
const MESSAGE: &str = "message";

struct BreakpointList {
    debugger: Rc<Debugger>,
    /// The id of the breakpoint with the fields. Without one it is the first.
    chosen: Cell<Option<u64>>,
}

impl BreakpointList {
    /// The breakpoints of the open projects, each with its path in the project.
    fn listed<'a>(&self, breakpoints: &'a Breakpoints) -> Vec<(Placed<'a>, PathBuf)> {
        let projects = self.debugger.workspace.open_projects();
        let one = projects.len() == 1;
        (breakpoints.all())
            .filter_map(|placed| {
                let project = projects
                    .iter()
                    .find(|project| project.root == placed.root)?;
                let path = placed.file.strip_prefix(placed.root).unwrap_or(placed.file);
                let folder = if one { "" } else { &project.name };
                Some((placed, Path::new(folder).join(path)))
            })
            .collect()
    }

    /// The breakpoint that is chosen in the list.
    fn current(&self, breakpoints: &Breakpoints) -> Option<u64> {
        let listed = self.listed(breakpoints);
        let mut ids = listed.iter().map(|(placed, _)| placed.breakpoint.id);
        let first = ids.clone().next();
        ids.find(|id| Some(*id) == self.chosen.get()).or(first)
    }

    /// What the chosen breakpoint does, to be changed.
    fn form(&self, placed: &Placed<'_>) -> FormModel {
        let Placed {
            file,
            line,
            breakpoint,
            ..
        } = *placed;
        let text =
            |text: &Option<String>, hint| FieldValue::text(text.clone().unwrap_or_default(), hint);
        let skip = Some(breakpoint.skip).filter(|skip| *skip > 0);
        let skip = skip.map(|skip| skip.to_string());
        let fields = vec![
            FormField::new(
                CONDITION,
                "Condition",
                text(&breakpoint.condition, "count > 3"),
            )
            .with_detail("Counts only when this is true."),
            FormField::new(SKIP, "Skip First", text(&skip, "0"))
                .with_detail("How many times the program passes it before it counts."),
            FormField::new(
                MESSAGE,
                "Message",
                text(&breakpoint.message, "count is {count}"),
            )
            .with_detail("Goes to the Debug Console, and the program does not stop."),
        ];
        let session = self.debugger.session.borrow();
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        FormModel {
            title: format!("{name}:{line}"),
            problem: (session.as_ref())
                .filter(|_| !breakpoint.off)
                .and_then(|session| session.problem(file, line, breakpoint)),
            sections: vec![FormSection {
                title: None,
                fields,
            }],
            ..FormModel::default()
        }
    }

    /// Takes over the text of a field.
    fn change(
        &self,
        field: &str,
        input: FieldInput,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let FieldInput::Text(text) = input else {
            return Ok(());
        };
        let text = text.trim();
        let rule = match text {
            "" => None,
            text => Some(expression(text)?.to_owned()),
        };
        let change: Box<dyn Fn(&mut Breakpoint)> = match field {
            CONDITION => Box::new(move |breakpoint| breakpoint.condition.clone_from(&rule)),
            MESSAGE => Box::new(move |breakpoint| breakpoint.message.clone_from(&rule)),
            SKIP => {
                let skip = match text {
                    "" => 0,
                    text => (text.parse())
                        .map_err(|_| CommandError::failed("Skip First has to be a number"))?,
                };
                Box::new(move |breakpoint| breakpoint.skip = skip)
            }
            _ => return Ok(()),
        };
        self.debugger.with_breakpoints(cx, |breakpoints, _| {
            if let Some(id) = self.current(breakpoints) {
                breakpoints.change(id, change);
            }
        });
        (cx.shell.trace_mut()).record("debug.breakpoint.rule", field);
        Ok(())
    }

    /// Chooses the breakpoint `id` and shows its line with `go`.
    fn show(&self, id: u64, go: fn(&mut Shell, &Path, TextPoint), shell: &mut Shell) {
        self.chosen.set(Some(id));
        let breakpoints = self.debugger.breakpoints.borrow();
        if let Some(placed) = breakpoints.find(id) {
            go(shell, placed.file, TextPoint::new(placed.line, 1));
        }
    }

    /// The breakpoint that a command is for: the one of a row, the one on a line,
    /// or the chosen one.
    fn meant(&self, args: Option<&Value>, shell: &Shell) -> Result<u64, String> {
        let breakpoints = self.debugger.breakpoints.borrow();
        if let Some(id) = args.and_then(|args| args.get("id")?.as_u64()) {
            return Ok(id);
        }
        let known = match click(args) {
            Some(click) => on_line(&breakpoints, click, shell),
            None => self.current(&breakpoints),
        };
        known.ok_or_else(|| "there is no breakpoint".into())
    }

    /// Shows the fields of the breakpoint on a line, and puts one there first if
    /// there is none.
    fn edit(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let target = self.target(cx.args, cx.shell);
        let click = target.map_err(CommandError::failed)?;
        let workspace = &self.debugger.workspace;
        let id = self.debugger.with_breakpoints(cx, |breakpoints, cx| {
            match on_line(breakpoints, click, cx.shell) {
                Some(id) => Ok(id),
                None => breakpoints.put(click, workspace, cx),
            }
        })?;
        self.chosen.set(Some(id));
        let view = ViewId::literal(VIEW);
        cx.shell.show_view(view.clone());
        cx.shell.request_field(view, CONDITION);
        Ok(())
    }

    /// The line that a command is for: the one that was pressed in the gutter or
    /// the one of the caret.
    fn target(&self, args: Option<&Value>, shell: &Shell) -> Result<GutterClick, String> {
        match click(args) {
            Some(click) => Ok(click),
            None => toggle_target(shell, &self.debugger.workspace),
        }
    }
}

fn click(args: Option<&Value>) -> Option<GutterClick> {
    serde_json::from_value(args?.clone()).ok()
}

/// The breakpoint on the line of `click`.
fn on_line(breakpoints: &Breakpoints, click: GutterClick, shell: &Shell) -> Option<u64> {
    let source = shell.document(click.document)?.provider.session()?;
    Some(breakpoints.at(&source.path(), click.line)?.id)
}

impl ViewProvider for BreakpointList {
    fn content(&self, _: &Shell) -> ViewContent {
        let breakpoints = self.debugger.breakpoints.borrow();
        let listed = self.listed(&breakpoints);
        let current = self.current(&breakpoints);
        let Some((chosen, _)) =
            (listed.iter()).find(|(placed, _)| Some(placed.breakpoint.id) == current)
        else {
            return ViewContent::Tree(TreeModel {
                empty_hint: "Click beside a line number to stop the program there".into(),
                ..TreeModel::default()
            });
        };
        let row = |(placed, path): &(Placed<'_>, PathBuf)| TreeNode {
            check: Some(if placed.breakpoint.off {
                Staged::No
            } else {
                Staged::Yes
            }),
            actions: vec![RowAction {
                command: CommandId::literal(REMOVE),
                args: Some(json!({ "id": placed.breakpoint.id })),
                icon: "x",
                title: "Remove",
            }],
            ..TreeNode::leaf(
                placed.breakpoint.id.to_string(),
                format!("{}:{}", path.display(), placed.line),
            )
            .with_detail(placed.breakpoint.rules())
        };
        let tree = TreeModel {
            roots: listed.iter().map(row).collect(),
            selected: current.map(|id| id.to_string()),
            ..TreeModel::default()
        };
        ViewContent::TreeForm(tree, self.form(chosen))
    }

    /// Choosing a row shows its line and keeps the keyboard in the list. Opening
    /// it goes on in the editor.
    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let id = |row: &str| row.parse().unwrap_or_default();
        match event {
            ViewEvent::TreeSelect(row) => {
                self.show(id(&row), retrowork_editor::look_at_source, cx.shell);
            }
            ViewEvent::TreeActivate(row) => {
                self.show(id(&row), retrowork_editor::open_source, cx.shell);
                cx.shell.request_focus(FocusTarget::DocumentEditor);
            }
            ViewEvent::TreeCheck(row) => self.debugger.with_breakpoints(cx, |breakpoints, _| {
                breakpoints.change(id(&row), |breakpoint| breakpoint.off = !breakpoint.off);
            }),
            ViewEvent::FieldChanged(field, input) => self.change(&field, input, cx)?,
            _ => {}
        }
        Ok(())
    }
}

/// Registers the pane, the commands for one breakpoint and the menu of its mark.
pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    debugger: &Rc<Debugger>,
) -> Result<(), ActivationError> {
    let list = Rc::new(BreakpointList {
        debugger: Rc::clone(debugger),
        chosen: Cell::default(),
    });
    let view = ViewId::literal(VIEW);
    cx.view(
        view.clone(),
        "Breakpoints",
        ViewLocation::Bottom,
        74,
        list.clone(),
    )?;
    cx.view_on_demand(&view)?;
    let show = CommandId::literal(VIEW);
    cx.command(show.clone(), "Breakpoints", {
        let view = view.clone();
        move |cx| {
            cx.shell.show_view(view.clone());
            cx.shell.request_focus(FocusTarget::ViewTree(view.clone()));
            Ok(())
        }
    })?;

    let edit = CommandId::literal(EDIT);
    let (run, asked) = (list.clone(), list.clone());
    cx.register_command(
        CommandDefinition::new(edit.clone(), "Edit Breakpoint", move |cx| run.edit(cx))
            .available_when(move |shell, _, args| asked.target(args, shell).map(drop)),
    )?;
    cx.command_keywords(&edit, &["condition", "log", "message", "hit count"])?;
    cx.key_binding("shift-f9", edit.clone(), None)?;

    let mark = MenuContext::Gutter(KIND.into());
    cx.context_menu_item(mark.clone(), "edit", "Edit…", edit.clone(), None, 0)?;
    for (off, id, item, title) in [
        (true, "rust.debug.disable-breakpoint", "disable", "Disable"),
        (false, "rust.debug.enable-breakpoint", "enable", "Enable"),
    ] {
        let command = CommandId::literal(id);
        let (run, asked) = (list.clone(), list.clone());
        cx.register_command(
            CommandDefinition::new(command.clone(), format!("{title} Breakpoint"), move |cx| {
                let id = run.meant(cx.args, cx.shell).map_err(CommandError::failed)?;
                run.debugger.with_breakpoints(cx, |breakpoints, _| {
                    breakpoints.change(id, |breakpoint| breakpoint.off = off);
                });
                Ok(())
            })
            .available_when(move |shell, _, args| {
                let id = asked.meant(args, shell)?;
                let breakpoints = asked.debugger.breakpoints.borrow();
                match breakpoints.find(id) {
                    Some(placed) if placed.breakpoint.off != off => Ok(()),
                    _ => Err(format!("the breakpoint is {item}d already")),
                }
            })
            .hide_when_unavailable(),
        )?;
        cx.context_menu_item(mark.clone(), item, title, command, None, 1)?;
    }
    let remove = CommandId::literal(REMOVE);
    let (run, asked) = (list.clone(), list.clone());
    cx.register_command(
        CommandDefinition::new(remove.clone(), "Remove Breakpoint", move |cx| {
            let id = run.meant(cx.args, cx.shell).map_err(CommandError::failed)?;
            (run.debugger).with_breakpoints(cx, |breakpoints, cx| breakpoints.remove(id, cx))
        })
        .available_when(move |shell, _, args| asked.meant(args, shell).map(drop)),
    )?;
    cx.context_menu_item(mark, "remove", "Remove", remove.clone(), None, 100)?;
    let row = MenuContext::TreeNode(view.clone());
    cx.context_menu_item(row.clone(), "remove", "Remove", remove, None, 0)?;
    cx.context_menu_key(&row, "remove", "delete")?;

    let all = CommandId::literal(REMOVE_ALL);
    cx.register_command(
        CommandDefinition::new(all.clone(), "Remove All Breakpoints", {
            let list = list.clone();
            move |cx| {
                list.debugger.with_breakpoints(cx, |breakpoints, cx| {
                    let ids: Vec<_> = (list.listed(breakpoints).iter())
                        .map(|(placed, _)| placed.breakpoint.id)
                        .collect();
                    ids.into_iter()
                        .try_for_each(|id| breakpoints.remove(id, cx))
                })
            }
        })
        .available_when(move |_, _, _| {
            let breakpoints = list.debugger.breakpoints.borrow();
            (list.current(&breakpoints).map(drop)).ok_or_else(|| "there is no breakpoint".into())
        }),
    )?;
    cx.view_action(view, "trash", all, None, 0)?;

    let menu = MenuId::literal(MENU);
    for (item, title, command, order) in [
        ("edit-breakpoint", "Edit Breakpoint…", edit, 201),
        ("breakpoints", "Breakpoints", show, 305),
    ] {
        cx.menu_item(menu.clone(), item, title, command, None, order)?;
    }
    Ok(())
}
