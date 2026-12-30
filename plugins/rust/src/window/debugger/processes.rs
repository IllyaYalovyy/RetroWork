//! Selects a live process of the user on the computer with the project.

use std::{cell::RefCell, rc::Rc};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    FilterModel, FocusTarget, MenuId, Shell, TableColumn, TableModel, TableRow, Tone, ViewContent,
    ViewEvent, ViewId, ViewLocation, ViewProvider, host::Running,
};

use super::Debugger;
use crate::processes::{FindProcess, ListProcesses, Process};

const VIEW: &str = "rust.debug.processes";

#[derive(Default)]
struct Processes {
    all: Vec<Process>,
    filtered: Vec<usize>,
    rows: Rc<Vec<TableRow>>,
    query: String,
    selected: Option<usize>,
    /// Present until the processes are listed.
    listing: Option<Running>,
    /// Present while the chosen one is looked for once more.
    finding: Option<Running>,
    problem: Option<String>,
}

impl Processes {
    fn list(&mut self, found: Result<Vec<Process>, String>) {
        self.listing = None;
        self.problem = found.as_ref().err().cloned();
        self.all = found.unwrap_or_default();
        self.filter(self.query.clone());
    }

    fn filter(&mut self, query: String) {
        let needle = query.trim().to_lowercase();
        self.filtered = self
            .all
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry.name.to_lowercase().contains(&needle)
                    || entry.pid.to_string().contains(&needle)
            })
            .map(|(index, _)| index)
            .collect();
        self.rows = Rc::new(
            self.filtered
                .iter()
                .map(|&index| {
                    let entry = &self.all[index];
                    TableRow {
                        kind: None,
                        cells: vec![entry.name.clone(), entry.pid.to_string()],
                        tone: Tone::Normal,
                    }
                })
                .collect(),
        );
        self.selected = (self.filtered.len() == 1).then_some(0);
        self.query = query;
    }

    fn selected(&self) -> Result<Process, CommandError> {
        (self.selected.and_then(|index| self.filtered.get(index)))
            .map(|&index| self.all[index].clone())
            .ok_or_else(|| CommandError::failed("select a process to attach"))
    }

    /// What is said below the list.
    fn summary(&self) -> String {
        if self.listing.is_some() {
            return "Looking for processes…".into();
        }
        self.problem.clone().unwrap_or_else(|| {
            let (shown, all) = (self.filtered.len(), self.all.len());
            format!("{shown} of {all} · Enter to attach")
        })
    }
}

struct Picker {
    debugger: Rc<Debugger>,
    state: Rc<RefCell<Processes>>,
}

impl Picker {
    /// Opens the dialog, which lists the processes as soon as they are known.
    fn open(&self, shell: &mut Shell) {
        let state = Rc::downgrade(&self.state);
        let listing = self.debugger.host.ask(ListProcesses, move |found, _| {
            if let Some(state) = state.upgrade() {
                state.borrow_mut().list(found);
            }
        });
        self.state.replace(Processes {
            listing: Some(listing),
            ..Processes::default()
        });
        let view = ViewId::literal(VIEW);
        shell.show_view(view.clone());
        shell.request_focus(FocusTarget::ViewInput(view));
    }

    /// Attaches to the chosen process if it is still there and the dialog as well.
    fn attach(&self) -> Result<(), CommandError> {
        let chosen = self.state.borrow().selected()?;
        let pid = chosen.pid;
        let (state, debugger) = (Rc::downgrade(&self.state), Rc::clone(&self.debugger));
        let finding = self
            .debugger
            .host
            .ask(FindProcess(chosen), move |found, cx| {
                let Some(state) = state.upgrade().filter(|_| cx.shell.is_view_shown(VIEW)) else {
                    return;
                };
                let attached = found
                    .map_err(CommandError::failed)
                    .and_then(|()| debugger.attach(pid, cx));
                let mut state = state.borrow_mut();
                state.finding = None;
                match attached {
                    Ok(()) => cx.shell.close_dialog(),
                    Err(problem) => state.problem = Some(problem.to_string()),
                }
            });
        self.state.borrow_mut().finding = Some(finding);
        Ok(())
    }
}

impl ViewProvider for Picker {
    fn content(&self, _: &Shell) -> ViewContent {
        let state = self.state.borrow();
        ViewContent::Table(TableModel {
            columns: vec![
                TableColumn::new("Process", None),
                TableColumn::new("PID", Some(100.)),
            ],
            rows: state.rows.clone(),
            selected: state.selected,
            filter: Some(FilterModel {
                text: state.query.clone(),
                placeholder: "Filter by name or PID".into(),
            }),
            summary: state.summary(),
        })
    }

    fn handle(&self, event: ViewEvent, _: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::FilterChanged(query) => {
                let mut state = self.state.borrow_mut();
                state.problem = None;
                state.filter(query);
            }
            ViewEvent::RowSelect(index) => {
                let mut state = self.state.borrow_mut();
                state.problem = None;
                state.selected = (index < state.filtered.len()).then_some(index);
            }
            ViewEvent::InputSubmitted(_) => return self.attach(),
            _ => {}
        }
        Ok(())
    }
}

pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    debugger: &Rc<Debugger>,
) -> Result<(), ActivationError> {
    let view = ViewId::literal(VIEW);
    let picker = Rc::new(Picker {
        debugger: debugger.clone(),
        state: Rc::default(),
    });
    cx.view(
        view,
        "Attach to Process",
        ViewLocation::Dialog,
        0,
        picker.clone(),
    )?;
    let command = CommandId::literal("rust.debug.attach");
    cx.register_command(
        CommandDefinition::new(command.clone(), "Attach to Process…", move |cx| {
            picker
                .debugger
                .attach_available()
                .map_err(CommandError::failed)?;
            picker.open(cx.shell);
            Ok(())
        })
        .available_when({
            let debugger = debugger.clone();
            move |_, _, _| debugger.attach_available()
        }),
    )?;
    cx.menu_item(
        MenuId::literal(super::MENU),
        "attach-to-process",
        "Attach to Process…",
        command,
        None,
        3,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_names_and_pids_and_clears_ambiguous_selection() {
        let listed = [(123, "Rust Test"), (124, "rust helper")].map(|(pid, name)| Process {
            pid,
            start: 1,
            name: name.into(),
        });
        let mut processes = Processes::default();
        // The user can type before the processes are known.
        processes.filter("RUST".into());
        assert!(processes.selected().is_err());
        processes.list(Ok(listed.into()));
        assert_eq!(processes.filtered, [0, 1]);
        assert!(processes.selected().is_err());
        processes.filter("124".into());
        assert_eq!(processes.filtered, [1]);
        assert_eq!(processes.selected().unwrap().pid, 124);
        assert_eq!(processes.summary(), "1 of 2 · Enter to attach");
    }
}
