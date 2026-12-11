//! Selects a live process in the current user's Linux PID namespace.

use std::{cell::RefCell, fs, rc::Rc};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    FilterModel, FocusTarget, MenuId, Shell, TableColumn, TableModel, TableRow, Tone, ViewContent,
    ViewEvent, ViewId, ViewLocation, ViewProvider,
};

use super::Debugger;

const VIEW: &str = "rust.debug.processes";

/// The start time distinguishes processes that reuse the same numeric PID.
#[derive(Debug, PartialEq, Eq)]
struct Process {
    pid: u32,
    start: u64,
    name: String,
}

impl Process {
    fn read(pid: u32, uid: u32) -> Option<Self> {
        let status = fs::read(format!("/proc/{pid}/status")).ok()?;
        let status = String::from_utf8_lossy(&status);
        let user = status.lines().find_map(|line| line.strip_prefix("Uid:"))?;
        if user.split_ascii_whitespace().nth(1)?.parse::<u32>().ok()? != uid {
            return None;
        }
        let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
        Self::parse(pid, &String::from_utf8_lossy(&stat))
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

#[derive(Default)]
struct Processes {
    all: Vec<Process>,
    filtered: Vec<usize>,
    rows: Rc<Vec<TableRow>>,
    query: String,
    selected: Option<usize>,
}

impl Processes {
    fn scan() -> Result<Self, CommandError> {
        let uid = rustix::process::geteuid().as_raw();
        let own = std::process::id();
        let mut all: Vec<_> = fs::read_dir("/proc")
            .map_err(|error| {
                CommandError::failed(format!("cannot list processes in /proc: {error}"))
            })?
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
            .filter(|&pid| pid != own)
            .filter_map(|pid| Process::read(pid, uid))
            .collect();
        all.sort_unstable_by(|a, b| a.name.cmp(&b.name).then(a.pid.cmp(&b.pid)));
        let mut processes = Self {
            all,
            ..Self::default()
        };
        processes.filter(String::new());
        Ok(processes)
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

    fn selected(&self) -> Result<u32, CommandError> {
        let original = self
            .selected
            .and_then(|index| self.filtered.get(index))
            .map(|&index| &self.all[index])
            .ok_or_else(|| CommandError::failed("select a process to attach"))?;
        let current = Process::read(original.pid, rustix::process::geteuid().as_raw());
        if !current.is_some_and(|process| process.start == original.start) {
            return Err(CommandError::failed(
                "the selected process exited or changed ownership; reopen Attach to Process",
            ));
        }
        Ok(original.pid)
    }
}

struct Picker {
    debugger: Rc<Debugger>,
    state: RefCell<Processes>,
}

impl ViewProvider for Picker {
    fn content(&self, _: &Shell) -> ViewContent {
        let state = self.state.borrow();
        ViewContent::Table(TableModel {
            columns: vec![
                TableColumn {
                    title: "Process".into(),
                    width: None,
                },
                TableColumn {
                    title: "PID".into(),
                    width: Some(100.),
                },
            ],
            rows: state.rows.clone(),
            selected: state.selected,
            filter: Some(FilterModel {
                text: state.query.clone(),
                placeholder: "Filter by name or PID".into(),
            }),
            summary: format!(
                "{} of {} · Enter to attach",
                state.filtered.len(),
                state.all.len()
            ),
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::FilterChanged(query) => self.state.borrow_mut().filter(query),
            ViewEvent::RowSelect(index) => {
                let mut state = self.state.borrow_mut();
                state.selected = (index < state.filtered.len()).then_some(index);
            }
            ViewEvent::InputSubmitted(_) => {
                let pid = self.state.borrow().selected()?;
                self.debugger.attach(pid, cx)?;
                cx.shell.close_dialog();
            }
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
        state: RefCell::default(),
    });
    cx.view(
        view.clone(),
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
            picker.state.replace(Processes::scan()?);
            cx.shell.show_view(view.clone());
            cx.shell.request_focus(FocusTarget::ViewInput(view.clone()));
            Ok(())
        })
        .available_when({
            let debugger = debugger.clone();
            move |_, _, _| debugger.attach_available()
        }),
    )?;
    cx.menu_item(
        MenuId::literal(retrowork_projects::MENU_RUN),
        "attach-to-process",
        "Attach to Process…",
        command,
        None,
        17,
    )
}

#[cfg(test)]
mod tests {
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
        let pid = std::process::id();
        let uid = rustix::process::geteuid().as_raw();
        assert!(Process::read(pid, uid).is_some());
        assert!(Process::read(pid, uid.wrapping_add(1)).is_none());
        assert!(
            Processes::scan()
                .unwrap()
                .all
                .iter()
                .all(|process| process.pid != pid)
        );
    }

    #[test]
    fn filters_names_and_pids_and_clears_ambiguous_selection() {
        let mut processes = Processes {
            all: [
                Process {
                    pid: 123,
                    start: 1,
                    name: "Rust Test".into(),
                },
                Process {
                    pid: 124,
                    start: 2,
                    name: "rust helper".into(),
                },
            ]
            .into(),
            ..Processes::default()
        };
        processes.filter("RUST".into());
        assert_eq!(processes.filtered, [0, 1]);
        assert!(processes.selected().is_err());
        processes.filter("124".into());
        assert_eq!(processes.filtered, [1]);
        assert_eq!(processes.selected, Some(0));
        processes.all[1].pid = u32::MAX;
        assert!(
            processes
                .selected()
                .unwrap_err()
                .to_string()
                .contains("exited")
        );
    }
}
