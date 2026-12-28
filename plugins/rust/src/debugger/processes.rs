//! Selects a live process of the user on the computer with the project.

use std::{cell::RefCell, path::Path, rc::Rc};

use retrowork_host::{
    files::Files,
    place::Place,
    work::{Lost, Question},
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    FilterModel, FocusTarget, MenuId, Shell, TableColumn, TableModel, TableRow, Tone, ViewContent,
    ViewEvent, ViewId, ViewLocation, ViewProvider, host::Running,
};
use serde::{Deserialize, Serialize};

use super::Debugger;

const VIEW: &str = "rust.debug.processes";

/// The start time distinguishes processes that reuse the same numeric PID.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Process {
    pid: u32,
    start: u64,
    name: String,
}

impl Process {
    /// The process with this id, if it belongs to the user.
    fn read(files: &Files, pid: u32, user: u32) -> Option<Self> {
        let read = |name: &str| {
            let text = files.read(&Path::new("/proc").join(pid.to_string()).join(name));
            Some(String::from_utf8_lossy(&text.ok()?).into_owned())
        };
        let status = read("status")?;
        let owner = status.lines().find_map(|line| line.strip_prefix("Uid:"))?;
        if owner.split_ascii_whitespace().nth(1)?.parse::<u32>().ok()? != user {
            return None;
        }
        Self::parse(pid, &read("stat")?)
    }

    fn parse(pid: u32, stat: &str) -> Option<Self> {
        let (_, fields) = stat.split_once(" (")?;
        let (name, fields) = fields.rsplit_once(") ")?;
        let mut fields = fields.split_ascii_whitespace();
        if matches!(fields.next()?, "Z" | "X") {
            return None;
        }
        // The state is field 3. The start time in clock ticks is field 22.
        Some(Self {
            pid,
            start: fields.nth(18)?.parse().ok()?,
            name: name.replace(char::is_control, " "),
        })
    }
}

/// Lists the processes that the user can debug, by their names.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ListProcesses;

impl Question for ListProcesses {
    const NAME: &'static str = "list processes";
    type Answer = Result<Vec<Process>, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let files = place.files();
        let entries = (files.read_dir(Path::new("/proc")))
            .map_err(|error| format!("cannot list processes in /proc: {error}"))?;
        let own = std::process::id();
        let mut all: Vec<_> = entries
            .flatten()
            .filter_map(|entry| entry.name.to_str()?.parse().ok())
            .filter(|&pid| pid != own)
            .filter_map(|pid| Process::read(files, pid, files.user()))
            .collect();
        all.sort_unstable_by(|a, b| a.name.cmp(&b.name).then(a.pid.cmp(&b.pid)));
        Ok(all)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Finds out whether a process that was listed is still there. Another one can have its
/// id by now.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct FindProcess(Process);

impl Question for FindProcess {
    const NAME: &'static str = "find a process";
    type Answer = Result<(), String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let Self(listed) = self;
        let found = Process::read(place.files(), listed.pid, place.files().user());
        (found.filter(|found| found.start == listed.start).map(drop)).ok_or_else(|| {
            "the selected process exited or changed ownership; reopen Attach to Process".into()
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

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
    use retrowork_host::work::Works;

    use super::*;

    #[test]
    fn parses_names_with_parentheses_and_skips_zombies() {
        let stat = format!("123 (a weird ) name) S {}42", "0 ".repeat(18));
        let process = Process::parse(123, &stat).unwrap();
        assert_eq!(
            (process.name.as_str(), process.start),
            ("a weird ) name", 42)
        );
        assert!(Process::parse(123, &stat.replace(") S ", ") Z ")).is_none());
        assert!(Process::parse(123, "123 (bad) S").is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn procfs_uses_effective_ownership_and_excludes_the_ide() {
        let place = Place::this_computer(Works::default());
        let (files, pid) = (place.files(), std::process::id());
        let mut own = Process::read(files, pid, files.user()).unwrap();
        assert_eq!(
            Process::read(files, pid, files.user().wrapping_add(1)),
            None
        );
        let listed = ListProcesses.answer(&place).unwrap();
        assert!(!listed.is_empty() && !listed.contains(&own));

        assert_eq!(FindProcess(own.clone()).answer(&place), Ok(()));
        own.start += 1;
        let reused = FindProcess(own.clone()).answer(&place);
        assert!(reused.unwrap_err().contains("exited"));
        own.pid = u32::MAX;
        assert!(FindProcess(own).answer(&place).is_err());
    }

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
