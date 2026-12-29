//! Finds other computers and containers, and opens windows for them.

use std::{
    cell::RefCell,
    collections::VecDeque,
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use glob::Pattern;
use retrowork_host::{
    RawPath,
    files::Files,
    place::Place,
    programs,
    task::{ProcessSpec, capture},
    work::{Lost, Question, Works},
};
use retrowork_platform::{
    ActivationContext, ActivationError, ChooserModel, ChooserRow, CommandContext, CommandError,
    CommandId, FocusTarget, MenuId, RowKind, Shell, ViewContent, ViewEvent, ViewId, ViewLocation,
    ViewProvider,
    core::{MENU_FILE, MENU_START},
    host::Running,
    matching_names,
};
use serde::{Deserialize, Serialize};

const OPEN: &str = "remote.open";
const VIEW: &str = "remote.computers";
/// What the list calls the computer of the user.
const HERE: &str = "This computer";

/// Most files with settings of `ssh` that are read.
const MAX_FILES: usize = 64;
/// Most bytes that a list of containers may have, and how long it may take.
const MAX_BYTES: usize = 1024 * 1024;
const LIST_LIMIT: Duration = Duration::from_secs(10);
/// A window that cannot open says so within this time.
const START_LIMIT: Duration = Duration::from_secs(3);

/// Something that a window can work on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Computer {
    /// What the option `--on` takes.
    name: String,
    /// What is known about it.
    detail: String,
}

/// Finds the computers that the user's `ssh` has settings for, and the containers that run.
#[derive(Serialize, Deserialize)]
struct FindComputers;

impl Question for FindComputers {
    const NAME: &'static str = "find other computers";
    type Answer = Vec<Computer>;

    fn answer(self, place: &Place) -> Vec<Computer> {
        let home = env::home_dir().unwrap_or_default();
        let mut found = hosts(place.files(), &home);
        for engine in ["podman", "docker"] {
            found.extend(containers(place, engine, &home));
        }
        found
    }

    fn lost(_: Lost) -> Vec<Computer> {
        Vec::new()
    }
}

/// The computers with a name of their own in the settings of `ssh`, in that order.
fn hosts(files: &Files, home: &Path) -> Vec<Computer> {
    let folder = home.join(".ssh");
    let mut names: Vec<String> = Vec::new();
    let mut waiting = VecDeque::from([folder.join("config")]);
    for _ in 0..MAX_FILES {
        let Some(file) = waiting.pop_front() else {
            break;
        };
        let text = files.read_to_string(&file).unwrap_or_default();
        for line in text.lines() {
            let line = line.trim();
            let end = line.find([' ', '\t', '=']).unwrap_or(line.len());
            let (word, values) = line.split_at(end);
            let values = shlex::split(values.trim_start_matches([' ', '\t', '=']));
            let values = values.unwrap_or_default().into_iter();
            if word.eq_ignore_ascii_case("host") {
                names.extend(values.filter(|name| !name.contains(['*', '?', '!'])));
            } else if word.eq_ignore_ascii_case("include") {
                waiting.extend(values.flat_map(|value| included(files, &folder, home, &value)));
            }
        }
    }
    let mut known = std::collections::BTreeSet::new();
    names.retain(|name| known.insert(name.clone()));
    (names.into_iter())
        .map(|name| Computer {
            name,
            detail: "SSH".into(),
        })
        .collect()
}

/// The files that a line of the settings adds. Only the last part of its path can be a
/// pattern.
fn included(files: &Files, folder: &Path, home: &Path, value: &str) -> Vec<PathBuf> {
    let path = match value.strip_prefix("~/") {
        Some(below) => home.join(below),
        None => folder.join(value),
    };
    if !value.contains(['*', '?', '[']) {
        return vec![path];
    }
    let pattern = path.file_name().and_then(|name| name.to_str());
    let pattern = pattern.and_then(|pattern| Pattern::new(pattern).ok());
    let Some((pattern, parent)) = pattern.zip(path.parent()) else {
        return Vec::new();
    };
    let entries = files.read_dir(parent).into_iter().flatten().flatten();
    let mut found: Vec<_> = entries
        .map(|entry| parent.join(entry.name))
        .filter(|file| pattern.matches_path(Path::new(file.file_name().unwrap_or_default())))
        .collect();
    found.sort();
    found
}

/// The containers that run in `engine`, if that is installed.
fn containers(place: &Place, engine: &str, home: &Path) -> Vec<Computer> {
    let path = env::var_os("PATH").unwrap_or_default();
    if programs::find(place, engine, &path).is_none() {
        return Vec::new();
    }
    let list = ProcessSpec::new(engine, home).args(["ps", "--format", "{{.Names}}\t{{.Image}}"]);
    let Ok(listed) = capture(place, &list, MAX_BYTES, LIST_LIMIT) else {
        return Vec::new();
    };
    (listed.stdout.lines())
        .filter_map(|line| line.split_once('\t'))
        .map(|(name, image)| Computer {
            name: format!("{engine}:{name}"),
            detail: image.into(),
        })
        .collect()
}

/// Opens another window of RetroWork.
#[derive(Serialize, Deserialize)]
struct OpenWindow {
    program: RawPath,
    /// What it is started with.
    words: Vec<String>,
}

impl Question for OpenWindow {
    const NAME: &'static str = "open another window";
    type Answer = Result<(), String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let home = env::home_dir().unwrap_or_else(|| "/".into());
        let words = self.words.into_iter().map(OsString::from);
        let ended = programs::launch(place, &self.program, words, &home)?;
        match ended.recv_timeout(START_LIMIT) {
            Ok(Ok(status)) if !status.success() => {
                Err(format!("the other window has ended: {status}"))
            }
            Ok(Err(error)) => Err(error.to_string()),
            // It is open, or the window that was open already has come to the front.
            _ => Ok(()),
        }
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

pub(crate) fn works(works: &mut Works) {
    works.add::<FindComputers>().add::<OpenWindow>();
}

/// The list to choose a computer or container from.
struct Chooser {
    /// What starts a window, and the words that each one of this user gets.
    program: PathBuf,
    words: Vec<String>,
    list: RefCell<List>,
}

#[derive(Default)]
struct List {
    typed: String,
    found: Vec<Computer>,
    reading: Option<Running>,
    /// The names in the rows, from the first one on.
    names: Vec<String>,
    rows: Rc<Vec<ChooserRow>>,
}

impl List {
    /// Lists what fits to the typed text, and that text itself as the name of a computer.
    fn update(&mut self) {
        let here = Computer {
            name: HERE.into(),
            detail: String::new(),
        };
        let known: Vec<_> = self.found.iter().chain([&here]).collect();
        let names = known.iter().map(|computer| computer.name.as_str());
        let matches = matching_names(names, &self.typed);
        let typed = self.typed.trim();
        let is_new = !typed.is_empty() && known.iter().all(|computer| computer.name != typed);
        let row = |label: &str, letters, detail: &str| ChooserRow {
            label: label.into(),
            letters,
            detail: detail.into(),
            kind: Some(RowKind::Computer),
            ..ChooserRow::default()
        };
        let mut rows: Vec<_> = (matches.into_iter())
            .map(|found| {
                let computer = known[found.index];
                row(&computer.name, found.letters, &computer.detail)
            })
            .collect();
        rows.extend(is_new.then(|| row(typed, Vec::new(), "SSH")));
        self.names = rows.iter().map(|row| row.label.clone()).collect();
        self.rows = Rc::new(rows);
    }
}

pub(crate) fn contribute(
    (program, words): (&Path, &[String]),
    menu: &MenuId,
    cx: &mut ActivationContext<'_>,
) -> Result<(), ActivationError> {
    let chooser = Rc::new(Chooser {
        program: program.to_owned(),
        words: words.to_vec(),
        list: RefCell::default(),
    });
    let view = ViewId::literal(VIEW);
    let title = "Open on Another Computer";
    cx.view(
        view,
        title,
        ViewLocation::Dialog,
        60,
        Rc::clone(&chooser) as _,
    )?;
    let command = CommandId::literal(OPEN);
    cx.command(command.clone(), "Open on Another Computer…", move |cx| {
        chooser.show(cx);
        Ok(())
    })?;
    cx.command_keywords(
        &command,
        &["remote", "ssh", "container", "docker", "podman", "host"],
    )?;
    for (menu, order) in [
        (menu.clone(), 10),
        (MenuId::literal(MENU_FILE), 15),
        (MenuId::literal(MENU_START), 102),
    ] {
        let title = "Open on Another Computer…";
        cx.menu_item(menu, "open-elsewhere", title, command.clone(), None, order)?;
    }
    Ok(())
}

impl Chooser {
    /// Shows the list, which fills once the computers were found.
    fn show(self: &Rc<Self>, cx: &mut CommandContext<'_>) {
        let chooser = Rc::clone(self);
        let reading = cx.services.own_host().ask(FindComputers, move |found, _| {
            let mut list = chooser.list.borrow_mut();
            list.found = found;
            list.reading = None;
            list.update();
        });
        let mut list = List {
            reading: Some(reading),
            found: std::mem::take(&mut self.list.borrow_mut().found),
            ..List::default()
        };
        list.update();
        self.list.replace(list);
        cx.shell.show_view(ViewId::literal(VIEW));
        cx.shell
            .request_focus(FocusTarget::ViewInput(ViewId::literal(VIEW)));
    }

    fn open(&self, name: &str, cx: &mut CommandContext<'_>) {
        cx.shell.close_dialog();
        let mut words = self.words.clone();
        if name != HERE {
            words.extend(["--on".to_owned(), name.to_owned()]);
        }
        let opened = |opened: Result<(), String>, cx: &mut CommandContext<'_>| {
            if let Err(reason) = opened {
                (cx.shell).report_failure(format!("Cannot open another window: {reason}"));
            }
        };
        let program = self.program.clone().into();
        let open = OpenWindow { program, words };
        cx.services.own_host().ask(open, opened).detach();
    }
}

impl ViewProvider for Chooser {
    fn content(&self, _: &Shell) -> ViewContent {
        let list = self.list.borrow();
        let summary = match list.reading {
            Some(_) => "Looking for computers and containers…",
            None => "Type the name of a computer that `ssh` reaches, or podman:NAME or docker:NAME",
        };
        ViewContent::Chooser(ChooserModel {
            placeholder: "A computer, such as me@example.org, or a container".into(),
            rows: Rc::clone(&list.rows),
            summary: summary.into(),
            action: Some("Open"),
            ..ChooserModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::FilterChanged(typed) => {
                let mut list = self.list.borrow_mut();
                list.typed = typed;
                list.update();
            }
            ViewEvent::RowActivate(row) => {
                let name = self.list.borrow().names.get(row).cloned();
                if let Some(name) = name {
                    self.open(&name, cx);
                }
            }
            ViewEvent::InputSubmitted(typed) if !typed.trim().is_empty() => {
                self.open(typed.trim(), cx);
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use retrowork_host::files::Memory;

    use super::*;

    fn names(files: &[(&str, &str)]) -> Vec<String> {
        let memory: Files = Arc::new(Memory::default());
        for (path, text) in files {
            let path = Path::new("/home/me").join(path);
            memory.create_dir_all(path.parent().unwrap()).unwrap();
            memory.write(&path, text.as_bytes()).unwrap();
        }
        let found = hosts(&memory, Path::new("/home/me"));
        found.into_iter().map(|computer| computer.name).collect()
    }

    #[test]
    fn computers_with_settings_are_found_and_patterns_are_not() {
        let config = "\
# Host commented
Host build  dev.example.org
  User me
host=\"quoted name\"
Host *.example.org !bad ten?
Host build
Match host other
";
        let found = names(&[(".ssh/config", config)]);
        assert_eq!(found, ["build", "dev.example.org", "quoted name"]);
    }

    #[test]
    fn settings_in_other_files_count() {
        let found = names(&[
            (
                ".ssh/config",
                "Include config.d/*.conf ~/elsewhere\nHost last",
            ),
            (".ssh/config.d/b.conf", "Host b"),
            (".ssh/config.d/a.conf", "Host a\nInclude b"),
            (".ssh/config.d/a.txt", "Host no"),
            ("elsewhere", "Host e\nInclude elsewhere"),
        ]);
        assert_eq!(found, ["last", "a", "b", "e"]);
    }

    #[test]
    fn settings_that_include_themselves_have_an_end() {
        let config = "Host one\nInclude config";
        assert_eq!(names(&[(".ssh/config", config)]), ["one"]);
    }

    #[test]
    fn a_window_that_does_not_open_says_so() {
        let place = Place::this_computer(Works::default());
        let open = |code: &str| {
            let words = ["-c", code].map(Into::into).into();
            let program = PathBuf::from("/bin/sh").into();
            OpenWindow { program, words }.answer(&place)
        };
        assert_eq!(open("exit 0"), Ok(()));
        let failed = "the other window has ended: exit status: 3";
        assert_eq!(open("exit 3"), Err(failed.into()));
    }

    #[test]
    fn the_typed_name_can_be_chosen_when_it_is_not_known() {
        let mut list = List {
            found: vec![Computer {
                name: "devbox".into(),
                detail: "SSH".into(),
            }],
            ..List::default()
        };
        list.update();
        assert_eq!(list.names, ["devbox", HERE]);
        list.typed = "dev".into();
        list.update();
        assert_eq!(list.names, ["devbox", "dev"]);
        list.typed = " devbox ".into();
        list.update();
        assert_eq!(list.names, ["devbox"]);
    }
}
