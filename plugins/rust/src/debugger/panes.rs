//! The panes that show values, and what the user can do there: open values,
//! change and copy them, and watch expressions.

use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    DesktopRequest, FocusTarget, MenuContext, MenuId, NamePart, NameRequest, Shell, ViewEvent,
    ViewId,
};
use ropey::LineType;
use serde_json::{Value, json};

use super::{
    Debugger, MENU,
    session::Phase,
    values::{Slot, Values},
    views::{VARIABLES, WATCHES},
    watches::Watches,
};

const WATCH: &str = "rust.debug.watch";
pub(super) const REMOVE_WATCH: &str = "rust.debug.remove-watch";
const EDIT_WATCH: &str = "rust.debug.edit-watch";
const COPY_VALUE: &str = "rust.debug.copy-value";
const SET_VALUE: &str = "rust.debug.set-value";
/// How long an expression can be.
const LONGEST_EXPRESSION: usize = 2048;

/// A pane that shows values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pane {
    Variables,
    Watches,
}

/// The rows of these panes. They outlive a session, so that the next one opens
/// the same values.
#[derive(Clone, Default)]
pub(super) struct Panes {
    pub variables: Rc<RefCell<Values>>,
    pub watches: Rc<RefCell<Watches>>,
}

/// What the rows of the panes showed, by their ids.
#[derive(Clone, Default)]
pub(super) struct Texts {
    variables: BTreeMap<String, String>,
    watches: BTreeMap<String, String>,
}

impl Panes {
    /// Calls `act` with the rows of `pane`.
    pub fn with<T>(&self, pane: Pane, act: impl FnOnce(&mut Values) -> T) -> T {
        match pane {
            Pane::Variables => act(&mut self.variables.borrow_mut()),
            Pane::Watches => act(&mut self.watches.borrow_mut().values),
        }
    }

    /// Forgets the values, which are not valid any more.
    pub fn clear(&self) {
        self.variables.borrow_mut().clear();
        self.watches.borrow_mut().values.clear();
    }

    pub fn texts(&self) -> Texts {
        Texts {
            variables: self.variables.borrow().texts(),
            watches: self.watches.borrow().values.texts(),
        }
    }

    /// Marks from now on the values that are not what they were `before`.
    pub fn remember(&self, before: Texts) {
        self.variables.borrow_mut().before = before.variables;
        self.watches.borrow_mut().values.before = before.watches;
    }
}

impl Pane {
    fn view(self) -> ViewId {
        ViewId::literal(match self {
            Self::Variables => VARIABLES,
            Self::Watches => WATCHES,
        })
    }

    /// Its name in the arguments of commands.
    fn name(self) -> &'static str {
        match self {
            Self::Variables => "variables",
            Self::Watches => "watches",
        }
    }
}

/// The pane that `args` name, whose selected row a command acts on.
fn pane_of(args: Option<&Value>) -> Option<Pane> {
    let name = args?.get("pane")?.as_str()?;
    [Pane::Variables, Pane::Watches]
        .into_iter()
        .find(|pane| pane.name() == name)
}

impl Debugger {
    /// Handles what the user does with a row of `pane`.
    pub(super) fn row_event(
        &self,
        pane: Pane,
        event: ViewEvent,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        match event {
            ViewEvent::TreeSelect(id) => {
                self.panes.with(pane, |values| values.selected = Some(id));
            }
            ViewEvent::TreeActivate(id) => {
                let is_watch = pane == Pane::Watches && !id.contains('/');
                self.panes.with(pane, |values| values.selected = Some(id));
                if is_watch {
                    self.edit_watch(cx);
                } else if pane == Pane::Variables && self.settable().is_ok() {
                    self.set_value(None, cx)?;
                }
            }
            ViewEvent::TreeToggle(id) => {
                let mut active = self.session.borrow_mut();
                if let Some(session) =
                    (active.as_mut()).filter(|session| session.phase != Phase::Stopping)
                {
                    session.toggle(pane, &id);
                    (cx.shell.trace_mut()).record("debug.variables.toggle", id);
                }
                drop(active);
                self.wait_a_moment();
            }
            _ => {}
        }
        Ok(())
    }

    /// Watches the expression `text`, in the place of the one that is edited if
    /// there is one. An empty text ends the editing.
    pub(super) fn watch(
        &self,
        text: &str,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if text.trim().is_empty() {
            self.panes.watches.borrow_mut().stop_editing();
            return Ok(());
        }
        let expression = expression(text)?.to_owned();
        (cx.shell.trace_mut()).record("debug.watch", &expression);
        let number =
            (self.panes.watches.borrow_mut().put(expression)).map_err(CommandError::failed)?;
        if let Some(session) = self.session.borrow_mut().as_mut() {
            session.evaluate_watch(number);
        }
        self.wait_a_moment();
        Ok(())
    }

    fn has_watch(&self, _: Option<Pane>) -> Result<(), String> {
        let chosen = self.panes.watches.borrow().chosen();
        chosen
            .map(drop)
            .ok_or_else(|| "select a watch first".into())
    }

    /// What the selected row of `pane` shows.
    fn chosen_text(&self, pane: Option<Pane>) -> Result<String, String> {
        pane.and_then(|pane| self.panes.with(pane, |values| values.chosen_text()))
            .ok_or_else(|| "select a value first".into())
    }

    /// The expression of the row that is selected in `pane`, or without one the
    /// expression at the caret of the editor.
    fn chosen_expression(&self, pane: Option<Pane>, shell: &Shell) -> Result<String, String> {
        match pane {
            Some(pane) => (self.panes)
                .with(pane, |values| values.chosen_expression())
                .ok_or_else(|| "this value has no expression of its own".into()),
            None => expression_in_editor(shell),
        }
    }

    /// Where the selected variable is kept, if it can be changed now.
    fn settable(&self) -> Result<Slot, String> {
        let session = self.session.borrow();
        (session.as_ref().ok_or("start a debug session first")?).settable()
    }

    /// Gives the selected variable the value `given`, or asks for one.
    fn set_value(
        &self,
        given: Option<&str>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let slot = self.settable().map_err(CommandError::failed)?;
        let Some(given) = given else {
            cx.shell.ask_name(NameRequest {
                kind: "set-value",
                title: format!("Set {}", slot.name),
                detail: "The program goes on with this value.".to_owned(),
                confirm: "Set",
                name: slot.text,
                selected: NamePart::All,
                problem: None,
                is_secret: false,
                cancel: None,
                command: CommandId::literal(SET_VALUE),
                args: serde_json::Map::new(),
            });
            return Ok(());
        };
        let value = expression(given)?.to_owned();
        if let Some(session) = self.session.borrow_mut().as_mut() {
            (session.set_value(slot, value)).map_err(CommandError::failed)?;
        }
        self.wait_a_moment();
        Ok(())
    }

    /// Puts the chosen watch into the field above the watches.
    fn edit_watch(&self, cx: &mut CommandContext<'_>) {
        self.panes.watches.borrow_mut().edit();
        let field = FocusTarget::ViewInput(ViewId::literal(WATCHES));
        cx.shell.request_focus(field);
    }
}

/// The trimmed `text`, unless it cannot be an expression.
pub(super) fn expression(text: &str) -> Result<&str, CommandError> {
    let text = text.trim();
    if text.is_empty() || text.len() > LONGEST_EXPRESSION {
        return Err(CommandError::failed(format!(
            "enter an expression of 1 to {LONGEST_EXPRESSION} bytes"
        )));
    }
    Ok(text)
}

/// The expression at the caret of the active source, or its selected text.
fn expression_in_editor(shell: &Shell) -> Result<String, String> {
    let nothing = || "place the caret on a variable first".to_owned();
    let document = shell.active_document().ok_or_else(nothing)?;
    let source = document.provider.session().ok_or_else(nothing)?;
    let text = source.text();
    if let Some(selected) = source.selection().filter(|range| !range.is_empty()) {
        return Ok(text.slice(selected).to_string());
    }
    let caret = source.cursor();
    let line = text.line(caret.line - 1, LineType::LF).to_string();
    field_at(&line, caret.column - 1).ok_or_else(nothing)
}

/// The name in `line` around the character at `column`, with the names that
/// lead to it, such as `self.items.len` at `len`.
fn field_at(line: &str, column: usize) -> Option<String> {
    let line: Vec<char> = line.chars().collect();
    let in_name = |c: &char| c.is_alphanumeric() || *c == '_';
    let column = column.min(line.len());
    let end = column + line[column..].iter().take_while(|c| in_name(c)).count();
    let before = line[..column].iter().rev();
    let start = column - before.take_while(|c| in_name(c) || **c == '.').count();
    let name: String = line[start..end].iter().collect();
    // What stands before a range is not part of the name.
    let name = name.rsplit("..").next()?.trim_matches('.');
    let first = name.chars().next()?;
    (!first.is_ascii_digit()).then(|| name.to_owned())
}

/// Registers the commands for values and expressions, and the menus of the rows.
pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    debugger: &Rc<Debugger>,
) -> Result<(), ActivationError> {
    let watch = CommandId::literal(WATCH);
    let (run, asked) = (Rc::clone(debugger), Rc::clone(debugger));
    cx.register_command(
        CommandDefinition::new(watch.clone(), "Add to Watches", move |cx| {
            let expression = run
                .chosen_expression(pane_of(cx.args), cx.shell)
                .map_err(CommandError::failed)?;
            cx.shell.show_view(ViewId::literal(WATCHES));
            run.panes.watches.borrow_mut().stop_editing();
            run.watch(&expression, cx)
        })
        .available_when(move |shell, _, args| {
            if asked.session.borrow().is_none() {
                return Err("start a debug session first".into());
            }
            asked.chosen_expression(pane_of(args), shell).map(drop)
        })
        .hide_when_unavailable(),
    )?;
    cx.command_keywords(&watch, &["expression", "evaluate", "inspect"])?;
    cx.menu_item(
        MenuId::literal(MENU),
        "watch",
        "Add to Watches",
        watch.clone(),
        None,
        304,
    )?;
    cx.context_menu_item(
        MenuContext::Editor,
        "watch",
        "Add to Watches",
        watch.clone(),
        None,
        610,
    )?;

    type Act = fn(&Debugger, Option<Pane>, &mut CommandContext<'_>) -> Result<(), CommandError>;
    type Usable = fn(&Debugger, Option<Pane>) -> Result<(), String>;
    let commands: [(&str, &str, Act, Usable); 4] = [
        (
            EDIT_WATCH,
            "Edit Watch",
            |debugger, _, cx| {
                debugger.edit_watch(cx);
                Ok(())
            },
            Debugger::has_watch,
        ),
        (
            REMOVE_WATCH,
            "Remove Watch",
            |debugger, _, cx| {
                debugger.panes.watches.borrow_mut().remove();
                (cx.shell.trace_mut()).record("debug.watch", "removed");
                Ok(())
            },
            Debugger::has_watch,
        ),
        (
            COPY_VALUE,
            "Copy Value",
            |debugger, pane, cx| {
                let text = debugger.chosen_text(pane).map_err(CommandError::failed)?;
                cx.shell.ask_desktop(DesktopRequest::Copy(text));
                Ok(())
            },
            |debugger, pane| debugger.chosen_text(pane).map(drop),
        ),
        (
            SET_VALUE,
            "Set Value",
            |debugger, _, cx| {
                let given = cx.args.and_then(|args| args.get("name")?.as_str());
                debugger.set_value(given, cx)
            },
            |debugger, _| debugger.settable().map(drop),
        ),
    ];
    for (id, title, act, usable) in commands {
        let (run, asked) = (Rc::clone(debugger), Rc::clone(debugger));
        cx.register_command(
            CommandDefinition::new(CommandId::literal(id), title, move |cx| {
                act(&run, pane_of(cx.args), cx)
            })
            .available_when(move |_, _, args| usable(&asked, pane_of(args))),
        )?;
    }
    let of = |pane: Pane| Some(json!({ "pane": pane.name() }));
    let (variables, watches) = (Pane::Variables, Pane::Watches);
    let items = [
        (variables, "watch", "Add to Watches", WATCH, 0, None),
        (
            variables,
            "set-value",
            "Set Value…",
            SET_VALUE,
            1,
            Some("f2"),
        ),
        (
            variables,
            "copy",
            "Copy Value",
            COPY_VALUE,
            100,
            Some("ctrl-c"),
        ),
        (watches, "edit", "Edit…", EDIT_WATCH, 0, Some("f2")),
        (watches, "remove", "Remove", REMOVE_WATCH, 1, Some("delete")),
        (
            watches,
            "copy",
            "Copy Value",
            COPY_VALUE,
            100,
            Some("ctrl-c"),
        ),
    ];
    for (pane, id, title, command, order, key) in items {
        let context = MenuContext::TreeNode(pane.view());
        let command = CommandId::literal(command);
        cx.context_menu_item(context.clone(), id, title, command, of(pane), order)?;
        if let Some(key) = key {
            cx.context_menu_key(&context, id, key)?;
        }
    }
    Ok(())
}
