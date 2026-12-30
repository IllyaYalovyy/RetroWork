//! Finds other computers and containers, and opens windows for them.

use std::{
    cell::RefCell,
    collections::{BTreeSet, VecDeque},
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
    work::{Cancellation, Link, Lost, Never, Question, Work, Works},
};
use retrowork_platform::{
    ActivationContext, ActivationError, ChooserModel, ChooserRow, CommandContext, CommandError,
    CommandId, FocusTarget, MenuId, RowKind, Shell, ViewContent, ViewEvent, ViewId, ViewLocation,
    ViewProvider,
    core::{MENU_FILE, MENU_START},
    host::Running,
    matching_names,
};
use retrowork_projects::ProjectWorkspace;
use serde::{Deserialize, Serialize};

use crate::window::{
    devcontainer::{descriptions, project_of},
    target::{Engine, LOCAL_FOLDER, PROJECT, Target},
};

const OPEN: &str = "remote.open";
const VIEW: &str = "remote.computers";
/// What the list calls the computer of the user.
const HERE: &str = "This computer";

/// Most files with settings of `ssh` that are read.
const MAX_FILES: usize = 64;
/// How long the list of containers may take.
const LIST_LIMIT: Duration = Duration::from_secs(10);
/// A window that cannot open says so within this time.
const START_LIMIT: Duration = Duration::from_secs(3);

/// Something that a window can work on.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Computer {
    /// What the option `--on` takes.
    name: String,
    /// What the user reads instead, if that says more.
    label: Option<String>,
    /// What is known about it.
    detail: String,
    /// The folder of its project, from where it begins, if it is there for one.
    opens: Option<String>,
}

/// Finds the containers that projects describe, the computers that the user's `ssh` has
/// settings for, and the containers that are there.
#[derive(Serialize, Deserialize)]
struct FindComputers {
    /// The folders that the user has opened here, also those that could not be opened.
    projects: Vec<PathBuf>,
}

impl Work for FindComputers {
    const NAME: &'static str = "find other computers";
    type Request = Never;
    type Event = Never;
    type Answer = Vec<Computer>;

    fn run(self, place: &Place, link: &Link<Never, Never>) -> Vec<Computer> {
        let home = env::home_dir().unwrap_or_default();
        let files = place.files();
        let described = (self.projects.iter()).flat_map(|root| described(files, &home, root));
        let containers = containers(place, link.over()).into_iter();
        let containers = containers.flat_map(|container| container.offered(files, &home));
        let mut known = BTreeSet::new();
        (described.chain(hosts(files, &home)).chain(containers))
            .filter(|computer| known.insert(computer.name.clone()))
            .collect()
    }

    fn lost(_: Lost) -> Vec<Computer> {
        Vec::new()
    }
}

/// The containers that the project at `root` describes.
fn described(files: &Files, home: &Path, root: &Path) -> Vec<Computer> {
    let found = descriptions(files, root);
    let is_only = found.len() == 1;
    let computers = found.iter().map(|file| {
        let folder = project_of(file);
        let named = if is_only { folder } else { file };
        let project = folder.file_name().unwrap_or(folder.as_os_str());
        let below = Path::new(".").join(root.strip_prefix(folder).unwrap_or(root));
        // Joined with nothing, it would end with a slash.
        let below: PathBuf = below.components().collect();
        Computer {
            name: format!("{PROJECT}{}", named.display()),
            label: Some(format!("Container of {}", project.display())),
            detail: match named.strip_prefix(home) {
                Ok(below) => Path::new("~").join(below).display().to_string(),
                Err(_) => named.display().to_string(),
            },
            opens: Some(below.display().to_string()),
        }
    });
    computers.collect()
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
    let mut known = BTreeSet::new();
    names.retain(|name| known.insert(name.clone()));
    (names.into_iter())
        .map(|name| Computer {
            name,
            detail: "SSH".into(),
            ..Computer::default()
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

/// A container that an engine lists.
struct Listed {
    id: String,
    /// The folder of the project that it was made for.
    project: Option<PathBuf>,
    computer: Computer,
}

impl Listed {
    /// The one of a project has a name by chance, and is made again when it is missing. So
    /// the project stands for it, as long as that describes one.
    fn offered(self, files: &Files, home: &Path) -> Vec<Computer> {
        let project = self.project.iter();
        let mut offered: Vec<_> = project
            .flat_map(|project| described(files, home, project))
            .collect();
        if offered.is_empty() {
            offered.push(self.computer);
        }
        offered
    }
}

/// The containers of the engines that are installed. One can be another name for the other.
fn containers(place: &Place, over: &Cancellation) -> Vec<Listed> {
    let path = env::var_os("PATH").unwrap_or_default();
    let mut known = BTreeSet::new();
    let engines = ["podman", "docker"].into_iter();
    engines
        .filter(|program| programs::find(place, program, &path).is_some())
        .flat_map(|program| {
            let engine = Engine {
                place,
                program,
                over,
            };
            let row = [
                "Names",
                "State",
                "Image",
                &format!("Label \"{LOCAL_FOLDER}\""),
                "ID",
            ];
            let row = row.map(|column| format!("{{{{.{column}}}}}")).join("\t");
            let listed = engine.run(&["ps", "--all", "--format", &row], LIST_LIMIT);
            read_containers(program, &listed.unwrap_or_default())
        })
        .filter(|container| known.insert(container.id.clone()))
        .collect()
}

/// Reads the names, state, image, project and ID of each container. Those that run come
/// first.
fn read_containers(program: &str, listed: &str) -> Vec<Listed> {
    let rows = listed.lines().filter_map(|row| {
        let [name, state, image, project, id] = *row.split('\t').collect::<Vec<_>>() else {
            return None;
        };
        // One that others are linked with has more names.
        let name = name.split(',').next()?;
        let project = Some(project).filter(|project| !project.is_empty());
        let what = project.map_or_else(|| image.to_owned(), |project| format!("for {project}"));
        let computer = Computer {
            name: format!("{program}:{name}"),
            detail: match state {
                "running" => what,
                state => format!("{state}, {what}"),
            },
            opens: project.map(|_| ".".to_owned()),
            label: None,
        };
        let container = Listed {
            id: id.to_owned(),
            project: project.map(Into::into),
            computer,
        };
        Some((state != "running", container))
    });
    let mut found: Vec<_> = rows.collect();
    found.sort_by_key(|(is_stopped, _)| *is_stopped);
    found.into_iter().map(|(_, container)| container).collect()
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
    projects: Rc<ProjectWorkspace>,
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
            ..Computer::default()
        };
        let known: Vec<_> = self.found.iter().chain([&here]).collect();
        let shown = |computer: &Computer| {
            let label = computer.label.as_ref();
            label.unwrap_or(&computer.name).clone()
        };
        let labels: Vec<_> = known.iter().map(|computer| shown(computer)).collect();
        let matches = matching_names(labels.iter().map(String::as_str), &self.typed);
        let typed = self.typed.trim();
        let is_new = !typed.is_empty() && known.iter().all(|computer| computer.name != typed);
        let row = |label: &str, letters, detail: &str| ChooserRow {
            label: label.into(),
            letters,
            detail: detail.into(),
            kind: Some(RowKind::Computer),
            ..ChooserRow::default()
        };
        let (mut names, mut rows): (Vec<_>, Vec<_>) = (matches.into_iter())
            .map(|found| {
                let computer = known[found.index];
                let row = row(&labels[found.index], found.letters, &computer.detail);
                (computer.name.clone(), row)
            })
            .unzip();
        if is_new {
            let detail = match Target::named(typed) {
                Ok(Target::Always(_)) => "SSH".to_owned(),
                Ok(_) => "Container".into(),
                Err(reason) => reason,
            };
            names.push(typed.to_owned());
            rows.push(row(typed, Vec::new(), &detail));
        }
        self.names = names;
        self.rows = Rc::new(rows);
    }
}

pub(crate) fn contribute(
    (program, words): (&Path, &[String]),
    menu: &MenuId,
    cx: &mut ActivationContext<'_>,
) -> Result<(), ActivationError> {
    let chooser = Rc::new(Chooser {
        projects: cx.require_service()?,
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
        let mut projects = Vec::new();
        if cx.shell.computer().name.is_none() {
            let open = self.projects.open_projects().into_iter();
            projects.extend(open.map(|project| project.root));
            // The tools of a project can be only in its container.
            projects.extend(self.projects.unopened_folders());
        }
        let finding = FindComputers { projects };
        let reading = cx.services.own_host().ask(finding, move |found, _| {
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
        let list = self.list.borrow();
        let known = list.found.iter().find(|computer| computer.name == name);
        words.extend(known.and_then(|computer| computer.opens.clone()));
        drop(list);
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
    fn a_project_offers_the_containers_that_it_describes() {
        let memory: Files = Arc::new(Memory::default());
        let describe = |file: &str| {
            let file = Path::new(file);
            memory.create_dir_all(file.parent().unwrap()).unwrap();
            memory.write(file, b"{}").unwrap();
        };
        describe("/work/app/.git");
        describe("/work/app/.devcontainer/devcontainer.json");
        let home = Path::new("/work");
        let texts = |found: Vec<Computer>| {
            let texts = found.into_iter().map(|found| {
                let (label, opens) = (found.label.unwrap(), found.opens.unwrap());
                [found.name, label, found.detail, opens].join(" | ")
            });
            texts.collect::<Vec<_>>()
        };
        let offered = |root: &str| texts(described(&memory, home, Path::new(root)));
        let only = "devcontainer:/work/app | Container of app | ~/app | ";
        assert_eq!(offered("/work/app"), [format!("{only}.")]);
        assert_eq!(
            offered("/work/app/crates/one"),
            [format!("{only}./crates/one")]
        );
        assert!(offered("/work").is_empty());
        // A container that was made for a project has a name by chance.
        let row = "witty_lamport\texited\tvsc-app\t/work/app\ta1";
        let made = || read_containers("podman", row).remove(0);
        assert_eq!(texts(made().offered(&memory, home)), [format!("{only}.")]);
        let nothing: Files = Arc::new(Memory::default());
        assert_eq!(made().offered(&nothing, home), [made().computer]);

        describe("/work/app/.devcontainer/go/devcontainer.json");
        let several = offered("/work/app");
        assert_eq!(several.len(), 2);
        assert!(several[1].starts_with(
            "devcontainer:/work/app/.devcontainer/go/devcontainer.json | Container of app | \
             ~/app/.devcontainer/go/devcontainer.json | "
        ));
    }

    #[test]
    fn containers_that_run_come_first_and_name_their_project() {
        let listed = "old\texited\tdebian:13\t\ta1\n\
                      app\tpaused\tvsc-app\t/home/me/app\ta2\n\
                      tools,web/tools\trunning\trust:1\t\ta3\n\
                      other\trunning\tvsc-other\t/home/me/other\ta4\n\
                      not a row\n";
        let found = read_containers("docker", listed);
        assert_eq!(found[0].id, "a3");
        let rows = found.iter().map(|found| {
            let computer = &found.computer;
            (&*computer.name, &*computer.detail, computer.opens.is_some())
        });
        assert_eq!(
            rows.collect::<Vec<_>>(),
            [
                ("docker:tools", "rust:1", false),
                ("docker:other", "for /home/me/other", true),
                ("docker:old", "exited, debian:13", false),
                ("docker:app", "paused, for /home/me/app", true),
            ]
        );
    }

    #[test]
    fn the_typed_name_can_be_chosen_when_it_is_not_known() {
        let mut list = List {
            found: vec![Computer {
                name: "devbox".into(),
                ..Computer::default()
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
        for (typed, detail) in [
            ("me@host", "SSH"),
            ("podman:tools", "Container"),
            ("devcontainer:/work/app", "Container"),
            (
                "two words",
                "`two words` is no name of a computer or container",
            ),
        ] {
            list.typed = typed.into();
            list.update();
            assert_eq!(list.rows.last().unwrap().detail, detail);
        }
    }
}
