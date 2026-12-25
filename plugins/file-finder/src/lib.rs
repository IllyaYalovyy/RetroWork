//! File Finder: a bundled module that finds files by fuzzy name or path
//! across every open project.
//!
//! It contributes the **Find File** document (Ctrl+P), a filter field above a
//! table of matches that show the project of each file, so equal names in two
//! projects stay apart. Alt+Down and Alt+Up move the selection, a click selects
//! a row, and Enter or Ctrl+Enter opens the selected file in the Editor. The
//! Tools menu also offers each command.
//!
//! Which files are listed:
//!
//! - Ignore files (`.gitignore`, `.ignore`) are honoured. `.git`,
//!   `.retrowork` and `target` directories are never listed.
//! - Files a project declares as generated are hidden until **Include
//!   Generated Sources** is on. They are shown as Generated and dimmed.
//! - File contents are never read.
//!
//! The list follows the Projects module: it covers the projects that are open
//! now, and a file of a project that was closed cannot be opened. One worker
//! thread reads directories and matches; a project is read once, and later
//! file changes update only the paths that changed. All of it is bounded: a
//! walk visits at most 100,000 entries, the index holds at most that many files
//! and 32 MiB of relative paths, and at most 200 matches are shown. When a bound
//! is reached or changes may have been missed, the summary line says so, and
//! Refresh reads everything again.

mod catalog;
mod finder;
pub mod project_search;
mod replace;
mod scan;

use std::{cell::RefCell, rc::Rc, sync::Arc};

use catalog::{Candidate, Limits};
use finder::{Finder, Results};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    Dependency, DocumentFactory, DocumentKind, FilterModel, FocusTarget, MenuId, Module,
    ModuleManifest, ModuleResource, OpenedDocument, RowKind, Setting, SettingDefinition, Shell,
    TableColumn, TableModel, TableRow, Tone, ViewContent, ViewEvent, ViewProvider,
    core::MENU_TOOLS,
};
use retrowork_projects::ProjectWorkspace;
use semver::Version;

/// Module id.
pub const MODULE_ID: &str = "retrowork.file-finder";
/// Document kind of the Find File document.
pub const DOCUMENT_FINDER: &str = "finder.files";
/// The setting that limits how many matching files are listed.
pub const SETTING_RESULT_LIMIT: &str = "file-finder.result-limit";

/// Opens the Find File document and focuses its filter.
pub const COMMAND_FIND: &str = "finder.find";
/// Selects the next match.
pub const COMMAND_NEXT: &str = "finder.next";
/// Selects the previous match.
pub const COMMAND_PREVIOUS: &str = "finder.previous";
/// Opens the selected match in the Editor.
pub const COMMAND_OPEN: &str = "finder.open";
/// Reads every project again.
pub const COMMAND_REFRESH: &str = "finder.refresh";
/// Shows or hides files that projects declare as generated.
pub const COMMAND_GENERATED: &str = "finder.generated";

/// Shows or hides dependency source directories in Find File.
pub const COMMAND_DEPENDENCIES: &str = "finder.dependencies";

/// Each command with its Tools menu item, title and key.
const COMMANDS: [(&str, &str, &str, &str); 6] = [
    (COMMAND_FIND, "find-file", "Find File", "ctrl-p"),
    (COMMAND_NEXT, "next-result", "Next Result", "alt-down"),
    (
        COMMAND_PREVIOUS,
        "previous-result",
        "Previous Result",
        "alt-up",
    ),
    (
        COMMAND_OPEN,
        "open-selected-file",
        "Open Selected File",
        "ctrl-enter",
    ),
    (
        COMMAND_REFRESH,
        "refresh-file-list",
        "Refresh File List",
        "ctrl-shift-r",
    ),
    (
        COMMAND_GENERATED,
        "include-generated-sources",
        "Include Generated Sources",
        "ctrl-shift-g",
    ),
];

/// The File Finder module. It depends on Editor and Projects.
#[derive(Default)]
pub struct FileFinderModule;

impl Module for FileFinderModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "File Finder", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let limit = cx.setting(
            SettingDefinition::new(
                SETTING_RESULT_LIMIT,
                finder::RESULT_LIMIT,
                "Most matching files Find File lists.",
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
        project_search::contribute(cx, workspace.clone())?;
        let search = Search(Rc::new(Inner {
            workspace,
            limit,
            state: RefCell::new(State::default()),
        }));
        cx.document_factory(
            DocumentKind::literal(DOCUMENT_FINDER),
            Rc::new(search.clone()),
        )?;
        cx.manage(Rc::new(search.clone()));
        cx.provide(Rc::new(search.clone()))?;
        for (id, item, title, key) in COMMANDS {
            let command = CommandId::literal(id);
            let handler = search.clone();
            let availability = search.clone();
            cx.register_command(
                CommandDefinition::new(command.clone(), title, move |cx| handler.run(id, cx))
                    .available_when(move |shell, _, _| availability.available(id, shell)),
            )?;
            cx.key_binding(key, command.clone(), None)?;
            cx.menu_item(MenuId::literal(MENU_TOOLS), item, title, command, None, 10)?;
        }
        let dependencies = CommandId::literal(COMMAND_DEPENDENCIES);
        cx.command(
            dependencies.clone(),
            "Include Dependency Sources",
            move |cx| {
                search.toggle_dependencies(cx);
                Ok(())
            },
        )?;
        cx.menu_item(
            MenuId::literal(MENU_TOOLS),
            "include-dependency-sources",
            "Include Dependency Sources",
            dependencies,
            None,
            11,
        )?;
        cx.command_keywords(
            &CommandId::literal(COMMAND_FIND),
            &["go to file", "quick open"],
        )
    }
}

#[derive(Default)]
struct State {
    /// Started with the first Find File document.
    finder: Option<Finder>,
    include_generated: bool,
    include_dependencies: bool,
    query: String,
    results: Arc<Results>,
    /// The listed files: the first results, as many as the limit allows.
    rows: Rc<Vec<TableRow>>,
    /// The limit `rows` was built with.
    shown_limit: usize,
    selected: usize,
    /// Enter was pressed before the matches of the typed text were known.
    open_when_found: bool,
    /// A file is being checked before it opens; only one at a time.
    opening: bool,
}

struct Inner {
    workspace: Rc<ProjectWorkspace>,
    /// How many matching files are listed; read on every draw, so a changed
    /// setting applies at once.
    limit: Setting<usize>,
    state: RefCell<State>,
}

/// The finder's state, shared by its commands, its document and its service entry.
#[derive(Clone)]
struct Search(Rc<Inner>);

impl Search {
    /// Only the result commands need the Find File tab to be active.
    fn available(&self, command: &str, shell: &Shell) -> Result<(), String> {
        let state = self.0.state.borrow();
        match command {
            COMMAND_REFRESH if state.finder.is_none() => return Err("Open Find File first".into()),
            COMMAND_NEXT | COMMAND_PREVIOUS | COMMAND_OPEN => {}
            _ => return Ok(()),
        }
        if shell
            .active_document()
            .is_none_or(|document| document.kind.as_str() != DOCUMENT_FINDER)
        {
            return Err("Switch to Find File first".into());
        }
        if state.rows.is_empty() {
            return Err("There are no file results".into());
        }
        match command {
            COMMAND_NEXT if state.selected >= state.rows.len() - 1 => {
                Err("There is no next file result".into())
            }
            COMMAND_PREVIOUS if state.selected == 0 => {
                Err("There is no previous file result".into())
            }
            COMMAND_OPEN => self
                .selected_file(&state, shell)
                .map(drop)
                .map_err(str::to_owned),
            _ => Ok(()),
        }
    }

    fn run(&self, command: &str, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match command {
            COMMAND_FIND => self.find(cx),
            COMMAND_NEXT => self.step(1),
            COMMAND_PREVIOUS => self.step(-1),
            COMMAND_OPEN => self.open_selected(cx),
            COMMAND_REFRESH => self.refresh(),
            _ => self.toggle_generated(cx),
        }
    }

    fn find(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        cx.shell
            .open_document(DocumentKind::literal(DOCUMENT_FINDER), "files");
        cx.shell.request_focus(FocusTarget::DocumentFilter);
        Ok(())
    }

    fn step(&self, delta: isize) -> Result<(), CommandError> {
        let mut state = self.0.state.borrow_mut();
        let last = state.rows.len().saturating_sub(1);
        state.selected = state.selected.saturating_add_signed(delta).min(last);
        Ok(())
    }

    fn refresh(&self) -> Result<(), CommandError> {
        if let Some(finder) = &self.0.state.borrow().finder {
            finder.refresh();
        }
        Ok(())
    }

    fn toggle_generated(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let mut state = self.0.state.borrow_mut();
        state.include_generated = !state.include_generated;
        cx.shell.set_status(if state.include_generated {
            "Generated sources are included in file search"
        } else {
            "Generated sources are hidden from file search"
        });
        self.sync(&state, cx.shell);
        Ok(())
    }

    fn toggle_dependencies(&self, cx: &mut CommandContext<'_>) {
        let mut state = self.0.state.borrow_mut();
        state.include_dependencies = !state.include_dependencies;
        cx.shell.set_status(if state.include_dependencies {
            "Dependency sources are included in file search"
        } else {
            "Dependency sources are hidden from file search"
        });
        self.sync(&state, cx.shell);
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

    fn is_open(&self, candidate: &Candidate, include_dependencies: bool, shell: &Shell) -> bool {
        let (_, projects) = self.project_walks(shell);
        projects.iter().any(|project| {
            *project.root == *candidate.root
                && !project
                    .dependencies
                    .iter()
                    .any(|root| candidate.relative.starts_with(root))
        }) || (include_dependencies
            && self
                .0
                .workspace
                .dependency_projects()
                .iter()
                .any(|project| *project.root == *candidate.root))
    }

    /// Checks the visible selection against the latest results and project set.
    fn selected_file<'a>(
        &self,
        state: &'a State,
        shell: &Shell,
    ) -> Result<&'a Candidate, &'static str> {
        let candidate = state
            .results
            .files
            .get(..state.rows.len())
            .and_then(|files| files.get(state.selected))
            .ok_or("No file is selected")?;
        if state.opening {
            return Err("Another file is still opening");
        }
        let current = state
            .finder
            .as_ref()
            .is_some_and(|finder| finder.contains(candidate));
        if !current || !self.is_open(candidate, state.include_dependencies, shell) {
            return Err("Search results changed; select again");
        }
        Ok(candidate)
    }

    /// Takes the latest answer of the worker.
    fn take_results(&self, state: &mut State) {
        let results = state.finder.as_ref().map(Finder::poll).unwrap_or_default();
        let limit = self.0.limit.get();
        let changed = !Arc::ptr_eq(&results, &state.results);
        if (changed && results.files != state.results.files) || limit != state.shown_limit {
            state.rows = Rc::new(results.files.iter().take(limit).map(row).collect());
            state.shown_limit = limit;
        }
        if changed {
            state.results = results;
        }
        if !state.results.busy {
            state.selected = state.selected.min(state.rows.len().saturating_sub(1));
        }
    }

    /// Opens the selected match of the typed text. While the worker looks for
    /// matches, the first one opens as soon as it is known.
    fn submit(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        {
            let mut state = self.0.state.borrow_mut();
            self.take_results(&mut state);
            state.open_when_found = state.results.busy;
            if state.results.busy {
                return Ok(());
            }
            if state.rows.is_empty() {
                cx.shell.set_status("No file matches");
                return Ok(());
            }
        }
        self.open_selected(cx)
    }

    /// Opens the file that Enter asked for before it was found, unless the
    /// user went elsewhere.
    fn results_arrived(&self, cx: &mut CommandContext<'_>) {
        let waiting = std::mem::take(&mut self.0.state.borrow_mut().open_when_found);
        let in_front = (cx.shell.active_document())
            .is_some_and(|document| document.kind.as_str() == DOCUMENT_FINDER);
        if waiting
            && in_front
            && let Err(error) = self.submit(cx)
        {
            cx.shell.set_status(error.to_string());
        }
    }

    /// Checks the selected file on a worker, then checks its project again on delivery.
    fn open_selected(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let candidate = {
            let mut state = self.0.state.borrow_mut();
            let candidate = self
                .selected_file(&state, cx.shell)
                .map_err(CommandError::failed)?
                .clone();
            state.opening = true;
            candidate
        };
        let inbox = cx.services.inbox();
        let spawned = std::thread::Builder::new()
            .name("file-finder-open".into())
            .spawn(move || {
                let path = candidate.canonical_path();
                let _ = inbox.post_blocking(Box::new(move |cx| {
                    if let Some(search) = cx.services.get::<Search>() {
                        search.opened(&candidate, path, cx);
                    }
                }));
            });
        if let Err(error) = spawned {
            self.0.state.borrow_mut().opening = false;
            return Err(CommandError::failed(format!(
                "Cannot open the file: {error}"
            )));
        }
        Ok(())
    }

    /// Finishes opening once the file has been checked.
    fn opened(
        &self,
        candidate: &Candidate,
        path: Result<std::path::PathBuf, String>,
        cx: &mut CommandContext<'_>,
    ) {
        let included = {
            let mut state = self.0.state.borrow_mut();
            state.opening = false;
            state.include_dependencies
        };
        match path {
            Ok(path) if self.is_open(candidate, included, cx.shell) => {
                retrowork_editor::open_source_file(cx.shell, &path);
            }
            Ok(_) => cx.shell.set_status(format!(
                "{} was closed; the file was not opened",
                candidate.project
            )),
            Err(error) => cx.shell.set_status(error),
        }
    }
}

impl ModuleResource for Search {
    fn shutdown(&self) {
        self.0.state.borrow_mut().finder.take();
    }
}

impl DocumentFactory for Search {
    fn open(&self, _: &str, cx: &mut CommandContext<'_>) -> Result<OpenedDocument, CommandError> {
        let mut state = self.0.state.borrow_mut();
        if state.finder.is_none() {
            let inbox = cx.services.inbox();
            let finder = Finder::new(
                Limits::default(),
                Arc::new(move || {
                    let _ = inbox.try_post(Box::new(|cx| {
                        if let Some(search) = cx.services.get::<Search>() {
                            search.results_arrived(cx);
                        }
                    }));
                }),
            )
            .map_err(|error| CommandError::failed(format!("Cannot start file search: {error}")))?;
            state.finder = Some(finder);
        }
        self.sync(&state, cx.shell);
        Ok(OpenedDocument {
            title: "Find File".into(),
            provider: Rc::new(self.clone()),
        })
    }
}

fn row(file: &Candidate) -> TableRow {
    TableRow {
        kind: Some(if file.generated {
            RowKind::GeneratedSource
        } else {
            RowKind::File
        }),
        cells: vec![
            file.relative.display().to_string(),
            file.project.to_string(),
            if file.generated {
                "Generated"
            } else {
                "Source"
            }
            .into(),
        ],
        tone: if file.generated {
            Tone::Muted
        } else {
            Tone::Normal
        },
    }
}

fn summary(
    results: &Results,
    shown: usize,
    projects: usize,
    include_generated: bool,
    include_dependencies: bool,
) -> String {
    if results.busy {
        return "Updating…".into();
    }
    let mut text = format!(
        "{} of {} files | {projects} {} | generated {}",
        results.matched,
        results.total,
        if projects == 1 { "project" } else { "projects" },
        if include_generated {
            "included"
        } else {
            "excluded"
        },
    );
    if include_dependencies {
        text.push_str(" | dependencies included");
    }
    if (shown as u32) < results.matched {
        text.push_str(&format!(" | first {shown} shown"));
    }
    if results.truncated {
        text.push_str(" | LIMIT REACHED");
    }
    for error in &results.errors {
        text.push_str(" | ");
        text.push_str(error);
    }
    text
}

impl ViewProvider for Search {
    fn content(&self, shell: &Shell) -> ViewContent {
        let mut state = self.0.state.borrow_mut();
        let projects = self.sync(&state, shell);
        self.take_results(&mut state);
        let state = &*state;
        ViewContent::Table(TableModel {
            columns: vec![
                TableColumn {
                    title: "File / path".into(),
                    width: None,
                },
                TableColumn {
                    title: "Project".into(),
                    width: Some(160.),
                },
                TableColumn {
                    title: "Kind".into(),
                    width: Some(100.),
                },
            ],
            rows: state.rows.clone(),
            selected: (!state.rows.is_empty()).then_some(state.selected),
            filter: Some(FilterModel {
                text: state.query.clone(),
                placeholder: "Find file · Alt+↓/↑ selects · Enter opens".into(),
            }),
            summary: summary(
                &state.results,
                state.rows.len(),
                projects,
                state.include_generated,
                state.include_dependencies,
            ),
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::FilterChanged(query) => {
                let mut state = self.0.state.borrow_mut();
                if let Some(finder) = &state.finder {
                    finder.query(&query);
                }
                state.query = query;
                state.selected = 0;
                state.open_when_found = false;
            }
            ViewEvent::RowSelect(index) => {
                let mut state = self.0.state.borrow_mut();
                if index < state.rows.len() {
                    state.selected = index;
                }
            }
            ViewEvent::InputSubmitted(_) => self.submit(cx)?,
            _ => {}
        }
        Ok(())
    }
}
