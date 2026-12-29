//! File Finder: a bundled module that finds files by fuzzy name or path
//! across every open project.
//!
//! **Find File** (Ctrl+P) opens a list over the window. Typing narrows it, and
//! Enter or a click opens a file in the Editor. Text such as `main.rs:12` also
//! names the line to go to. While nothing is typed, the list holds the files
//! that were used last, so that Ctrl+P and Enter lead back to the previous one.
//! If there is more than one project, each file is shown with its own.
//!
//! Which files are listed:
//!
//! - Ignore files (`.gitignore`, `.ignore`) are honoured. `.git`,
//!   `.retrowork` and `target` directories are never listed.
//! - Files a project declares as generated are hidden until **Include
//!   Generated Sources** is on. They are marked and dimmed.
//! - File contents are never read.
//!
//! The list follows the Projects module: it covers the projects that are open
//! now, and a file of a project that was closed cannot be opened. The folders are
//! read and the names are matched beside the files; a project is read once, and
//! later file changes update only the paths that changed. Where changes are not
//! noticed, the projects are read again with each new search. All of it is
//! bounded: a walk visits at most 100,000 entries, the index holds at most that
//! many files and 32 MiB of relative paths, and at most 200 matches are shown. When
//! a bound is reached or changes may have been missed, the line below the list says
//! so, and Refresh reads everything again.
//!
//! **Find in Projects** (Ctrl+Shift+F) and **Replace in Projects** (Ctrl+Shift+H)
//! look for a text in the files; see [`project_search`].

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod catalog;
mod finder;
pub mod project_search;
mod replace;
mod scan;

use std::{cell::RefCell, path::Path, rc::Rc};

use catalog::{Candidate, FindListed};
use finder::{FindFiles, Finder, Found, Results};
use retrowork_editor::{BUTTONS_SEARCH, MENU_GO};
use retrowork_host::{
    RawPath,
    work::{Told, Works},
};
use retrowork_platform::{
    ActivationContext, ActivationError, ChooserCommand, ChooserModel, ChooserRow, CommandContext,
    CommandDefinition, CommandError, CommandId, Dependency, DocumentObserver, MenuId, Module,
    ModuleManifest, ProfileSpec, RowKind, SessionState, Setting, SettingDefinition, Shell,
    TextPoint, Tone, ViewContent, ViewEvent, ViewId, ViewLocation, ViewProvider, core::MENU_START,
    document_file::moved_path, host::Host, places::name_and_place,
};
use retrowork_projects::ProjectWorkspace;
use semver::Version;
use serde_json::{Value, json};

/// Module id.
pub const MODULE_ID: &str = "retrowork.file-finder";
/// The list of files.
pub const VIEW_FILES: &str = "finder.files";
/// The setting that limits how many matching files are listed.
pub const SETTING_RESULT_LIMIT: &str = "file-finder.result-limit";

/// Opens the list of files.
pub const COMMAND_FIND: &str = "finder.find";
/// Reads every project again.
pub const COMMAND_REFRESH: &str = "finder.refresh";
/// Shows or hides files that projects declare as generated.
pub const COMMAND_GENERATED: &str = "finder.generated";
/// Shows or hides the sources of dependencies.
pub const COMMAND_DEPENDENCIES: &str = "finder.dependencies";

/// How many recently used files are remembered.
const MAX_RECENT: usize = 50;

/// The File Finder module. It depends on Editor and Projects.
#[derive(Default)]
pub struct FileFinderModule;

impl Module for FileFinderModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "File Finder", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }

    fn works(&self, works: &mut Works) {
        (works.add::<FindFiles>())
            .add::<FindListed>()
            .add::<scan::SearchTexts>();
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let limit = cx.setting(
            SettingDefinition::new(
                SETTING_RESULT_LIMIT,
                finder::RESULT_LIMIT,
                "How many files Find File lists at most.",
            )
            .check(|limit| {
                if (1..=finder::RESULT_LIMIT).contains(limit) {
                    Ok(())
                } else {
                    Err(format!("must be between 1 and {}", finder::RESULT_LIMIT))
                }
            }),
        )?;
        let workspace = cx.require_service::<ProjectWorkspace>()?;
        let search = Search(Rc::new(Inner {
            text_search: project_search::contribute(cx, workspace.clone())?,
            workspace,
            host: cx.host(),
            limit,
            state: RefCell::default(),
        }));
        cx.view(
            ViewId::literal(VIEW_FILES),
            "Find File",
            ViewLocation::Dialog,
            0,
            Rc::new(search.clone()),
        )?;
        cx.observe_documents(Rc::new(search.clone()));
        cx.session_state(Rc::new(search.clone()))?;
        cx.provide(Rc::new(search.clone()))?;
        search.register_commands(cx)?;
        contribute_profile(cx)
    }
}

/// Registers the search buttons and the profile for finding one's way in a
/// project.
fn contribute_profile(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let buttons = [
        (COMMAND_FIND, "Find File", "file-search"),
        (
            project_search::COMMAND_SEARCH,
            "Find in Projects",
            "text-search",
        ),
        (
            project_search::COMMAND_REPLACE,
            "Replace in Projects",
            "replace",
        ),
    ];
    cx.toolbar_buttons(BUTTONS_SEARCH, 500, &buttons)?;
    let files = ViewId::literal(retrowork_projects::VIEW_FILES);
    cx.profile(
        ProfileSpec::new("search", "Search", 30)
            .view(files, ViewLocation::Left)
            .view(
                ViewId::literal(project_search::VIEW_SEARCH),
                ViewLocation::Bottom,
            )
            .buttons(BUTTONS_SEARCH),
    )
}

#[derive(Default)]
struct State {
    /// Started with the first search.
    finder: Option<Finder>,
    include_generated: bool,
    include_dependencies: bool,
    /// Where to go in the file, if the typed text says so.
    place: Option<TextPoint>,
    /// The newest results, until they are shown.
    arrived: Option<Results>,
    results: Results,
    /// The first results as rows.
    rows: Rc<Vec<ChooserRow>>,
    /// How many rows there may be, and whether they name their projects.
    shown: (usize, bool),
    /// Enter was pressed before the matches of the typed text were known.
    open_when_found: bool,
    /// Files in the order they were last in front, the newest first.
    recent: Vec<RawPath>,
    /// The activations of documents that `recent` includes.
    activations: u64,
}

struct Inner {
    workspace: Rc<ProjectWorkspace>,
    /// Where the files are.
    host: Host,
    /// What it searched for last is kept for the next start.
    text_search: project_search::Search,
    /// How many matching files are listed; read on every draw, so a changed
    /// setting applies at once.
    limit: Setting<usize>,
    state: RefCell<State>,
}

/// The finder's state, shared by its commands, its list and its service entry.
#[derive(Clone)]
struct Search(Rc<Inner>);

impl Search {
    fn register_commands(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let find = CommandId::literal(COMMAND_FIND);
        let (search, available) = (self.clone(), self.clone());
        cx.register_command(
            CommandDefinition::new(find.clone(), "Find File", move |cx| search.find(cx))
                .available_when(move |_, _, _| {
                    let project = available.0.workspace.project();
                    project.map(drop).ok_or("No project is open".into())
                }),
        )?;
        cx.key_binding("ctrl-p", find.clone(), None)?;
        for (menu, order) in [(MENU_GO, 100), (MENU_START, 0)] {
            let menu = MenuId::literal(menu);
            cx.menu_item(menu, "find-file", "Find File", find.clone(), None, order)?;
        }
        cx.command_keywords(&find, &["go to file", "quick open", "recent files"])?;

        let refresh = CommandId::literal(COMMAND_REFRESH);
        let (search, started) = (self.clone(), self.clone());
        cx.register_command(
            CommandDefinition::new(refresh.clone(), "Refresh File List", move |_| {
                if let Some(finder) = &search.0.state.borrow().finder {
                    finder.refresh();
                }
                Ok(())
            })
            .available_when(move |_, _, _| {
                let started = started.0.state.borrow().finder.is_some();
                started.then_some(()).ok_or("Open Find File first".into())
            }),
        )?;
        cx.key_binding("ctrl-shift-r", refresh, None)?;

        let generated = CommandId::literal(COMMAND_GENERATED);
        self.register_option(
            cx,
            generated.clone(),
            "Include Generated Sources",
            |state| &mut state.include_generated,
        )?;
        cx.key_binding("ctrl-shift-g", generated, None)?;
        self.register_option(
            cx,
            CommandId::literal(COMMAND_DEPENDENCIES),
            "Include Dependency Sources",
            |state| &mut state.include_dependencies,
        )
    }

    /// Adds a command that switches an option of the search on and off.
    fn register_option(
        &self,
        cx: &mut ActivationContext<'_>,
        id: CommandId,
        title: &str,
        option: fn(&mut State) -> &mut bool,
    ) -> Result<(), ActivationError> {
        let (search, checked) = (self.clone(), self.clone());
        cx.register_command(
            CommandDefinition::new(id, title, move |cx| {
                let mut state = search.0.state.borrow_mut();
                let on = option(&mut state);
                *on = !*on;
                search.sync(&state, cx.shell);
                Ok(())
            })
            .checked_when(move |_| *option(&mut checked.0.state.borrow_mut())),
        )
    }

    /// Opens the list without any text.
    fn find(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let mut state = self.0.state.borrow_mut();
        if state.finder.is_none() {
            state.finder = Some(self.start());
        }
        state.place = None;
        state.open_when_found = false;
        state.arrived = None;
        state.results = Results::default();
        state.rows = Rc::default();
        self.sync(&state, cx.shell);
        if let Some(finder) = &state.finder {
            let front = (cx.shell.active_document()).and_then(|document| document.backing_file());
            let recent = (state.recent.iter()).filter(|file| Some(&***file) != front);
            finder.start_over(recent.cloned().collect());
        }
        cx.shell.show_view(ViewId::literal(VIEW_FILES));
        Ok(())
    }

    /// Starts to look for files, and shows what is found.
    fn start(&self) -> Finder {
        let running = self.0.host.start(FindFiles::default(), |told, cx| {
            let Some(search) = cx.services.get::<Self>() else {
                return;
            };
            match told {
                Told::Event(results) => {
                    search.0.state.borrow_mut().arrived = Some(results);
                    search.results_arrived(cx);
                }
                Told::Ended(ended) => {
                    // The next search starts it again.
                    let ended_finder = search.0.state.borrow_mut().finder.take();
                    drop(ended_finder);
                    if let Err(reason) = ended {
                        let failure = format!("Files are not found any more: {reason}");
                        cx.shell.report_failure(failure);
                    }
                }
            }
        });
        Finder::new(move |ask| running.send(ask))
    }

    /// Ordinary walks exclude caches even before Cargo resolves a graph.
    fn project_walks(&self, shell: &Shell) -> (usize, Vec<retrowork_projects::OpenProject>) {
        let mut projects = self.0.workspace.open_projects();
        let count = projects.len();
        projects.retain_mut(|project| {
            if shell
                .read_only_source_roots()
                .any(|cache| project.root.starts_with(cache))
            {
                return false;
            }
            project
                .dependencies
                .extend(shell.read_only_source_roots().filter_map(|cache| {
                    cache
                        .strip_prefix(&project.root)
                        .ok()
                        .map(std::path::Path::to_owned)
                }));
            true
        });
        (count, projects)
    }

    /// Gives the worker the projects that are open now and returns how many there are.
    fn sync(&self, state: &State, shell: &Shell) -> usize {
        let (count, mut projects) = self.project_walks(shell);
        if let Some(finder) = &state.finder {
            if state.include_dependencies {
                projects.extend(self.0.workspace.dependency_projects());
            }
            finder.set_projects(projects, state.include_generated);
        }
        count
    }

    fn is_open(&self, candidate: &Candidate, shell: &Shell) -> bool {
        let (_, projects) = self.project_walks(shell);
        projects.iter().any(|project| {
            *project.root == *candidate.root
                && !project
                    .dependencies
                    .iter()
                    .any(|root| candidate.relative.starts_with(root))
        }) || (self.0.state.borrow().include_dependencies
            && self
                .0
                .workspace
                .dependency_projects()
                .iter()
                .any(|project| *project.root == *candidate.root))
    }

    /// Takes the newest results. Returns whether those of the last request are still to
    /// come, and then the rows stay as they are.
    fn take_results(&self, state: &mut State, name_projects: bool) -> bool {
        let newest = state.arrived.as_ref().unwrap_or(&state.results);
        let finder = state.finder.as_ref();
        if finder.is_some_and(|finder| !finder.is_answered_by(newest)) {
            return true;
        }
        let shown = (self.0.limit.get(), name_projects);
        let arrived = state.arrived.take();
        if arrived.is_some() || shown != state.shown {
            state.results = arrived.unwrap_or_else(|| std::mem::take(&mut state.results));
            let found = state.results.files.iter().take(shown.0);
            state.rows = Rc::new(found.map(|found| row(found, name_projects)).collect());
            state.shown = shown;
        }
        false
    }

    /// Opens the first match of the typed text as soon as it is known.
    fn submit(&self, cx: &mut CommandContext<'_>) {
        let first = {
            let mut state = self.0.state.borrow_mut();
            let (_, name_projects) = state.shown;
            state.open_when_found = self.take_results(&mut state, name_projects);
            if state.open_when_found {
                return;
            }
            state.results.files.first().map(|found| found.file.clone())
        };
        match first {
            Some(file) => self.open(file, cx),
            None => cx.shell.set_status("No file matches"),
        }
    }

    /// Opens the file that Enter asked for before it was found, unless the list
    /// was closed.
    fn results_arrived(&self, cx: &mut CommandContext<'_>) {
        let waiting = std::mem::take(&mut self.0.state.borrow_mut().open_when_found);
        if waiting && cx.shell.is_view_shown(VIEW_FILES) {
            self.submit(cx);
        }
    }

    /// Closes the list and opens `file` once it was found on disk.
    fn open(&self, file: Candidate, cx: &mut CommandContext<'_>) {
        cx.shell.close_dialog();
        let place = self.0.state.borrow().place;
        let found = self.0.host.ask(FindListed(file.clone()), move |path, cx| {
            if let Some(search) = cx.services.get::<Self>() {
                search.opened(&file, path, place, cx);
            }
        });
        found.detach();
    }

    /// Finishes opening once the file has been checked.
    fn opened(
        &self,
        candidate: &Candidate,
        path: Result<RawPath, String>,
        place: Option<TextPoint>,
        cx: &mut CommandContext<'_>,
    ) {
        match path {
            Ok(path) if self.is_open(candidate, cx.shell) => match place {
                Some(point) => retrowork_editor::open_source(cx.shell, &path, point),
                None => retrowork_editor::open_source_file(cx.shell, &path),
            },
            Ok(_) => cx.shell.set_status(format!(
                "{} was closed; the file was not opened",
                candidate.project
            )),
            Err(error) => cx.shell.report_failure(error),
        }
    }

    /// What to search for a typed name. A path that starts with the folder of
    /// an open project, as in a message of a program, becomes the path in that
    /// project and the project's name.
    fn name(&self, text: &str) -> String {
        let path = Path::new(text);
        (self.0.workspace.open_projects().iter())
            .filter(|project| path.starts_with(&project.root))
            .max_by_key(|project| project.root.as_os_str().len())
            .and_then(|project| {
                let inside = path.strip_prefix(&project.root).ok()?.to_str()?;
                Some(format!("{inside} {}", project.name))
            })
            .unwrap_or_else(|| text.to_owned())
    }
}

impl DocumentObserver for Search {
    /// Remembers which file is in front.
    fn documents_changed(&self, shell: &Shell) {
        let mut state = self.0.state.borrow_mut();
        let activations = shell.document_activations();
        if state.activations == activations {
            return;
        }
        state.activations = activations;
        if let Some(file) = (shell.active_document()).and_then(|document| document.backing_file()) {
            state.recent.retain(|known| **known != *file);
            state.recent.insert(0, file.into());
            state.recent.truncate(MAX_RECENT);
        }
    }

    fn files_moved(&self, source: &Path, destination: &Path, _: &mut CommandContext<'_>) {
        for file in &mut self.0.state.borrow_mut().recent {
            if let Some(path) = moved_path(file, source, destination) {
                *file = path.into();
            }
        }
    }
}

impl SessionState for Search {
    fn save(&self) -> Value {
        let recent = &self.0.state.borrow().recent;
        json!({ "recent": recent, "search": self.0.text_search.save() })
    }

    fn restore(&self, saved: &Value, _: bool, _: &mut CommandContext<'_>) {
        self.0.text_search.restore(&saved["search"]);
        let saved = serde_json::from_value::<Vec<RawPath>>(saved["recent"].clone());
        let mut state = self.0.state.borrow_mut();
        // The documents that were just reopened came to the front in no order
        // that means anything.
        let mut recent = saved.unwrap_or_default();
        recent.truncate(MAX_RECENT);
        let reopened = std::mem::take(&mut state.recent);
        recent.extend(
            reopened
                .into_iter()
                .filter(|file| !recent.contains(file))
                .collect::<Vec<_>>(),
        );
        state.recent = recent;
    }
}

/// A file with its name first, then its folder. Files of several projects are
/// shown with their project.
fn row(found: &Found, name_project: bool) -> ChooserRow {
    let file = &found.file;
    let path = file.relative.display().to_string();
    let (folder, name) = match path.rsplit_once('/') {
        Some((folder, name)) => (folder, name),
        None => ("", path.as_str()),
    };
    let folder_length = folder.chars().count();
    let start = path.chars().count() - name.chars().count();
    let (before, after): (Vec<_>, Vec<_>) =
        (found.letters.iter()).partition(|letter| **letter < start);
    let project = name_project.then(|| file.project.to_string());
    let generated = file.generated.then(|| "generated".to_owned());
    ChooserRow {
        label: name.to_owned(),
        letters: (after.into_iter().map(|letter| letter - start))
            .filter(|letter| *letter < name.chars().count())
            .collect(),
        note: folder.to_owned(),
        note_letters: (before.into_iter().copied())
            .filter(|letter| *letter < folder_length)
            .collect(),
        detail: (project.into_iter().chain(generated))
            .collect::<Vec<_>>()
            .join(" · "),
        kind: Some(if file.generated {
            RowKind::GeneratedSource
        } else {
            RowKind::File
        }),
        tone: if file.generated {
            Tone::Muted
        } else {
            Tone::Normal
        },
    }
}

/// How many files there are, and what is missing in the list.
fn summary(results: &Results, shown: usize) -> String {
    let mut text = if results.recent {
        "Files used last".to_owned()
    } else {
        format!("{} of {} files", results.matched, results.total)
    };
    if (shown as u32) < results.matched {
        text.push_str(&format!(" · first {shown} shown"));
    }
    if results.truncated {
        text.push_str(" · some files are missing, there are too many");
    }
    for error in &results.errors {
        text.push_str(" · ");
        text.push_str(error);
    }
    text
}

impl ViewProvider for Search {
    fn content(&self, shell: &Shell) -> ViewContent {
        let mut state = self.0.state.borrow_mut();
        let projects = self.sync(&state, shell);
        let busy = self.take_results(&mut state, projects > 1);
        let command = |label: &str, id| ChooserCommand {
            label: label.into(),
            command: CommandId::literal(id),
        };
        ViewContent::Chooser(ChooserModel {
            placeholder: "Part of a name or path; name:12 goes to line 12".into(),
            rows: state.rows.clone(),
            busy,
            empty_hint: match busy {
                true => "Looking for files…",
                false if projects == 0 => "Open a project to find its files",
                false => "No file matches",
            }
            .into(),
            summary: summary(&state.results, state.rows.len()),
            commands: vec![
                command("Generated", COMMAND_GENERATED),
                command("Dependencies", COMMAND_DEPENDENCIES),
                command("Refresh", COMMAND_REFRESH),
            ],
            ..ChooserModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::FilterChanged(text) => {
                let (name, place) = name_and_place(&text);
                let name = self.name(name);
                let mut state = self.0.state.borrow_mut();
                if let Some(finder) = &state.finder {
                    finder.query(&name);
                }
                state.place = place;
                state.open_when_found = false;
            }
            ViewEvent::RowActivate(index) => {
                let found = (self.0.state.borrow().results.files.get(index))
                    .map(|found| found.file.clone());
                if let Some(file) = found {
                    self.open(file, cx);
                }
            }
            ViewEvent::InputSubmitted(_) => self.submit(cx),
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matched_letters_are_marked_in_the_name_and_in_the_folder() {
        let found = Found {
            file: Candidate {
                project: "alpha".into(),
                root: Path::new("/alpha").into(),
                relative: Path::new("src/deep/main.rs").into(),
                generated: true,
            },
            // The last one belongs to the name of the project.
            letters: vec![0, 4, 9, 11, 17],
        };
        let row = row(&found, true);
        assert_eq!((&*row.label, &*row.note), ("main.rs", "src/deep"));
        assert_eq!(row.detail, "alpha · generated");
        assert_eq!(row.letters, [0, 2]);
        assert_eq!(row.note_letters, [0, 4]);
    }
}
