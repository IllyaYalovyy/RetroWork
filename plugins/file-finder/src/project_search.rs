//! Find and Replace in Projects: the text to look for with its options in a bar,
//! and below it the lines that have it.
//!
//! The list follows what the user types. For a replacement each line shows its new
//! text. What the user leaves checked is replaced as one edit, which can be
//! undone.

use crate::{
    replace::{Pending, Plan, SessionVersions},
    scan::{FIELD_BYTES, FileHits, Job, Limit, ProjectScan, Scope, SearchOptions, Skipped, Update},
};
use retrowork_editor::found::{FoundFile, FoundList, FoundLists, SeenText};
use retrowork_platform::{
    ActivationContext, ActivationError, BarModel, CommandContext, CommandDefinition, CommandError,
    CommandId, DocumentObserver, FieldInput, FieldValue, Followed, FormField, InputAction,
    MenuContext, MenuId, ModuleResource, Shell, Tone, TreeModel, ViewContent, ViewEvent, ViewId,
    ViewLocation, ViewProvider,
    core::MENU_START,
    counted,
    workspace_edit::{DiskCompletion, EditError, WorkspaceEdit},
};
use retrowork_projects::{OpenProject, ProjectWorkspace};
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{
            AtomicBool,
            Ordering::{Acquire, Relaxed},
        },
        mpsc,
    },
    time::Duration,
};

/// The view with the text to look for and the lines that have it.
pub const VIEW_SEARCH: &str = "finder.search";
/// Shows the view with the keyboard in the text to look for.
pub const COMMAND_SEARCH: &str = "finder.find-in-projects";
/// Shows the view with a text to replace what is found with.
pub const COMMAND_REPLACE: &str = "finder.replace-in-projects";
/// Shows the view for the folder that is highlighted in a project tree.
pub const COMMAND_SEARCH_FOLDER: &str = "finder.find-in-folder";
/// Takes the last replacement back as one edit.
pub const COMMAND_UNDO_REPLACE: &str = "finder.undo-project-replacement";

/// The ids of the fields and buttons in the bar.
const QUERY: &str = "query";
const CASE: &str = "case";
const WORD: &str = "word";
const REGEX: &str = "regex";
const REPLACING: &str = "replacing";
const REPLACEMENT: &str = "replacement";
const FILES: &str = "files";
const SCOPE: &str = "scope";
const GENERATED: &str = "generated";
const ACTION_STOP: &str = "stop";
const ACTION_REPLACE: &str = "replace";
const ACTION_UNDO: &str = "undo";

/// A search starts once the user has not changed anything for this long.
const PAUSE: Duration = Duration::from_millis(80);

pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    workspace: Rc<ProjectWorkspace>,
) -> Result<Search, ActivationError> {
    let lists = cx.require_service::<FoundLists>()?;
    let search = Search(Rc::new(Inner {
        workspace,
        list: lists.list(),
        state: RefCell::default(),
    }));
    let view = ViewId::literal(VIEW_SEARCH);
    cx.view(
        view.clone(),
        "Search",
        ViewLocation::Bottom,
        44,
        Rc::new(search.clone()),
    )?;
    cx.view_on_demand(&view)?;
    cx.manage(Rc::new(search.clone()));
    cx.observe_documents(Rc::new(search.clone()));
    cx.provide(Rc::new(search.clone()))?;
    let edit = MenuId::literal(retrowork_editor::MENU_EDIT);
    for (id, key, title, replacing, order) in [
        (
            COMMAND_SEARCH,
            "ctrl-shift-f",
            "Find in Projects",
            false,
            210,
        ),
        (
            COMMAND_REPLACE,
            "ctrl-shift-h",
            "Replace in Projects",
            true,
            211,
        ),
    ] {
        let command = CommandId::literal(id);
        let (search, available) = (search.clone(), search.clone());
        cx.register_command(
            CommandDefinition::new(command.clone(), title, move |cx| {
                search.show(replacing, cx);
                Ok(())
            })
            .available_when(move |shell, _, _| {
                // Open files can be searched without a project.
                let has_text =
                    available.0.workspace.project().is_some() || shell.active_document().is_some();
                has_text
                    .then_some(())
                    .ok_or("No project or file is open".into())
            }),
        )?;
        cx.key_binding(key, command.clone(), None)?;
        let item = id.trim_start_matches("finder.");
        if !replacing {
            let start = MenuId::literal(MENU_START);
            cx.menu_item(start, item, title, command.clone(), None, 1)?;
        }
        cx.menu_item(edit.clone(), item, title, command, None, order)?;
    }
    let folder = CommandId::literal(COMMAND_SEARCH_FOLDER);
    let title = "Find in Folder";
    let (searched, available) = (search.clone(), search.clone());
    cx.register_command(
        CommandDefinition::new(folder.clone(), title, move |cx| searched.show_folder(cx))
            .available_when(move |_, _, _| available.folder().map(drop))
            .hide_when_unavailable(),
    )?;
    for tree in [
        retrowork_projects::VIEW_FILES,
        retrowork_projects::VIEW_TREE,
    ] {
        let row = MenuContext::TreeNode(ViewId::literal(tree));
        cx.context_menu_item(row, "find-in-folder", title, folder.clone(), None, 304)?;
    }
    let undo = CommandId::literal(COMMAND_UNDO_REPLACE);
    let title = "Undo Project Replacement";
    let (undone, available) = (search.clone(), search.clone());
    cx.register_command(
        CommandDefinition::new(undo.clone(), title, move |cx| undone.undo(cx))
            .available_when(move |_, _, _| available.0.state.borrow().can_undo()),
    )?;
    cx.menu_item(edit, "undo-project-replacement", title, undo, None, 212)?;
    cx.command_keywords(
        &CommandId::literal(COMMAND_SEARCH),
        &["search", "grep", "text in files"],
    )?;
    Ok(search)
}

struct Inner {
    workspace: Rc<ProjectWorkspace>,
    /// The lines that were found.
    list: FoundList,
    state: RefCell<State>,
}

/// The search of the application, shared by its commands and its view.
#[derive(Clone)]
pub(crate) struct Search(Rc<Inner>);

/// What the lines in the list are.
#[derive(Debug, Default)]
enum Outcome {
    /// There are none, because nothing was searched for.
    #[default]
    Nothing,
    /// What was found so far.
    Searching,
    /// What was found until the user stopped the search.
    Stopped,
    /// What was found, unless a limit was reached or files were left out.
    Found(Option<Limit>, Skipped),
    /// What was replaced, as this says.
    Replaced(String),
}

/// A search that goes on.
struct Running {
    cancelled: Arc<AtomicBool>,
    /// Whether it has not told anything yet. The list still has the lines of the
    /// one before.
    is_silent: bool,
}

#[derive(Default)]
struct State {
    options: SearchOptions,
    /// Whether what is found is to be replaced, and with what.
    replacing: bool,
    replacement: String,
    worker: Option<Worker>,
    /// Numbers the searches. What an earlier one still finds is not listed.
    generation: u64,
    running: Option<Running>,
    /// The folders of the projects that were searched. Without them, the search
    /// has to be done again as soon as the user sees the list.
    searched: Option<Vec<PathBuf>>,
    /// What to call the projects above their files, if there are several.
    names: HashMap<PathBuf, String>,
    outcome: Outcome,
    /// What is wrong with what the user typed.
    problem: Option<String>,
    matches: usize,
    /// The files with matches, without the lines, for a replacement.
    files: Vec<FileHits>,
    versions: SessionVersions,
    /// The rows that stay unchecked in the list of the search that runs.
    unchecked: BTreeSet<String>,
    /// The replacement that is being written.
    pending: Option<Pending>,
    /// The last one, which can be taken back.
    last: Option<WorkspaceEdit>,
}

impl State {
    /// Stops the search that runs. The lines that it found stay.
    fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            running.cancelled.store(true, Relaxed);
        }
    }

    /// Forgets what was found.
    fn clear(&mut self) {
        self.outcome = Outcome::Nothing;
        self.matches = 0;
        self.files.clear();
    }

    fn can_undo(&self) -> Result<(), String> {
        if self.pending.is_some() {
            return Err("A project replacement is in progress".into());
        }
        let last = self.last.as_ref().map(|_| ());
        last.ok_or_else(|| "There is no project replacement to undo".into())
    }

    /// Changes the value of the field `id`.
    fn change(&mut self, id: &str, input: FieldInput) {
        let options = &mut self.options;
        match (id, input) {
            (QUERY, FieldInput::Text(text)) => options.query = text,
            (FILES, FieldInput::Text(text)) => options.files = text,
            (REPLACEMENT, FieldInput::Text(text)) => self.replacement = text,
            (CASE, FieldInput::Switch(on)) => options.case_sensitive = on,
            (WORD, FieldInput::Switch(on)) => options.whole_word = on,
            (REGEX, FieldInput::Switch(on)) => options.regex = on,
            (GENERATED, FieldInput::Switch(on)) => options.include_generated = on,
            (REPLACING, FieldInput::Switch(on)) => self.replacing = on,
            (SCOPE, FieldInput::Option(0)) => options.scope = Scope::Project,
            (SCOPE, FieldInput::Option(1)) => options.scope = Scope::OpenFiles,
            (SCOPE, FieldInput::Option(_)) => options.scope = Scope::Projects,
            _ => {}
        }
    }

    /// The fields of the bar, for `current`, the name of the current project, and
    /// whether there are others.
    fn fields(&self, current: String, has_others: bool) -> Vec<FormField> {
        let options = &self.options;
        let text =
            |id, label: &str, text: &str| FormField::new(id, label, FieldValue::text(text, label));
        let switch =
            |id, label, icon, on| FormField::new(id, label, FieldValue::Switch(on)).with_icon(icon);
        let mut fields = vec![
            text(QUERY, "Find", &options.query).with_icon("search"),
            switch(CASE, "Match Case", "case-sensitive", options.case_sensitive),
            switch(WORD, "Whole Words", "whole-word", options.whole_word),
            switch(REGEX, "Regular Expression", "regex", options.regex),
            switch(REPLACING, "Replace", "replace", self.replacing),
        ];
        if self.replacing {
            fields.push(text(REPLACEMENT, "Replace with", &self.replacement));
        }
        let files = "Files, such as *.rs, !tests";
        fields.push(text(FILES, files, &options.files).with_icon("list-filter"));
        let mut scopes = vec![current, "Open Files".to_owned()];
        if has_others {
            scopes.push("All Open Projects".to_owned());
        }
        let chosen = match options.scope {
            Scope::Project => 0,
            Scope::OpenFiles => 1,
            Scope::Projects => 2,
        };
        let scope = FieldValue::OneOf {
            // The only project is all of them.
            chosen: Some(if chosen < scopes.len() { chosen } else { 0 }),
            options: scopes,
            otherwise: String::new(),
        };
        fields.push(FormField::new(SCOPE, "Where to Search", scope));
        fields.push(switch(
            GENERATED,
            "Include Generated Files and Libraries",
            "sparkles",
            options.include_generated,
        ));
        fields
    }

    /// What the list has, for `files` and `lines` in it.
    fn summary(&self, (files, lines): (usize, usize)) -> String {
        let found = if files == 0 {
            "No matches".to_owned()
        } else {
            let matches = counted(self.matches, "match");
            format!("{matches} in {}", counted(files, "file"))
        };
        if let Some(pending) = &self.pending {
            return match pending.plan.forward {
                true => "Replacing…".to_owned(),
                false => "Taking the replacement back…".to_owned(),
            };
        }
        match &self.outcome {
            Outcome::Nothing => String::new(),
            Outcome::Searching if files == 0 => "Searching…".to_owned(),
            Outcome::Searching => format!("{found} so far…"),
            Outcome::Stopped => format!("{found}, stopped"),
            Outcome::Replaced(message) => message.clone(),
            Outcome::Found(limit, skipped) => {
                let mut parts = vec![match limit {
                    None => found,
                    Some(Limit::Lines) => format!(
                        "The first {} with matches, in {}",
                        counted(lines, "line"),
                        counted(files, "file")
                    ),
                    Some(Limit::Memory) => format!("{found}, and more than fit in one replacement"),
                    Some(Limit::Utf8) => {
                        "The pattern matches parts of characters, which cannot be replaced"
                            .to_owned()
                    }
                }];
                if skipped.oversized > 0 {
                    let files = counted(skipped.oversized, "file");
                    parts.push(format!("{files} too large to search"));
                }
                if skipped.unreadable > 0 {
                    let files = counted(skipped.unreadable, "file");
                    parts.push(format!("{files} could not be read"));
                }
                parts.join(" · ")
            }
        }
    }
}

/// Searches one after the other. Only the latest waits behind the one that runs.
struct Worker {
    pending: Arc<Mutex<Option<(u64, Job)>>>,
    wake: mpsc::SyncSender<()>,
}

impl Worker {
    fn new(inbox: retrowork_platform::Inbox) -> std::io::Result<Self> {
        let pending = Arc::new(Mutex::new(None::<(u64, Job)>));
        let jobs = pending.clone();
        let (wake, receive) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("project-search".into())
            .spawn(move || {
                while receive.recv().is_ok() {
                    while receive.recv_timeout(PAUSE).is_ok() {}
                    let next = jobs.lock().expect("project search job slot").take();
                    let Some((generation, job)) = next else {
                        continue;
                    };
                    let cancelled = job.cancelled.clone();
                    job.run(|update| {
                        let deliver = Box::new(move |cx: &mut CommandContext<'_>| {
                            if let Some(search) = cx.services.get::<Search>() {
                                search.deliver(generation, update, cx.shell);
                            }
                        });
                        if inbox.post_blocking(deliver).is_err() {
                            cancelled.store(true, Relaxed);
                        }
                    });
                }
            })?;
        Ok(Self { pending, wake })
    }

    fn submit(&self, generation: u64, job: Job) {
        *self.pending.lock().expect("project search job slot") = Some((generation, job));
        let _ = self.wake.try_send(());
    }
}

/// What to type to search only `folder`, which is a path in the project. A
/// character with a meaning of its own there stands for any other.
fn files_below(folder: &Path) -> String {
    if folder.as_os_str().is_empty() {
        return String::new();
    }
    let has_meaning = |character| "*?[]{}\\,".contains(character);
    format!("/{}", folder.display()).replace(has_meaning, "?")
}

/// The text that is selected in the active source, if it is a part of one line.
fn selected_text(shell: &Shell) -> Option<String> {
    let session = shell.active_document()?.provider.analysis_session()?;
    let range = session
        .selection()
        .filter(|range| range.len() <= FIELD_BYTES)?;
    let selected = session.text().try_slice(range).ok()?.to_string();
    (!selected.trim().is_empty() && !selected.contains('\n')).then_some(selected)
}

impl Search {
    /// Shows the view with the keyboard in the text to look for, and searches. A
    /// text that is selected in the active source becomes that one.
    fn show(&self, replacing: bool, cx: &mut CommandContext<'_>) {
        let selected = selected_text(cx.shell);
        let field = if replacing && selected.is_some() {
            REPLACEMENT
        } else {
            QUERY
        };
        {
            let mut state = self.0.state.borrow_mut();
            state.replacing = replacing;
            if let Some(text) = selected {
                state.options.query = text;
                state.options.regex = false;
            }
        }
        let view = ViewId::literal(VIEW_SEARCH);
        cx.shell.show_view(view.clone());
        cx.shell.request_field(view, field);
        self.start(false, cx);
    }

    /// Which files to search for the folder that is highlighted in a project tree.
    fn folder(&self) -> Result<String, String> {
        let workspace = &self.0.workspace;
        let folder = (workspace.highlighted_path())
            .filter(|path| path.is_dir())
            .ok_or("highlight a folder of a project first")?;
        let project = workspace.project().ok_or("no project is open")?;
        let inside = (folder.strip_prefix(&project.root))
            .map_err(|_| "the folder is not in the current project")?;
        Ok(files_below(inside))
    }

    /// Shows the view as [`Self::show`] does, for the highlighted folder.
    fn show_folder(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let files = self.folder().map_err(CommandError::failed)?;
        {
            let options = &mut self.0.state.borrow_mut().options;
            options.files = files;
            options.scope = Scope::Project;
        }
        self.show(false, cx);
        Ok(())
    }

    /// The open projects to search. When the open files are searched, the last one
    /// stands for everything outside of the projects.
    fn projects(&self, scope: Scope) -> Vec<OpenProject> {
        let mut projects = self.0.workspace.open_projects();
        match scope {
            Scope::Projects => {}
            Scope::Project => {
                let current = self.0.workspace.project();
                let current = current.as_ref().map(|current| &current.root);
                projects.retain(|project| Some(&project.root) == current);
            }
            Scope::OpenFiles => projects.push(OpenProject {
                name: "Other Files".to_owned(),
                root: PathBuf::from("/"),
                generated: Vec::new(),
                dependencies: Vec::new(),
            }),
        }
        projects
    }

    /// The folders of the projects to search.
    fn roots(&self, scope: Scope) -> Option<Vec<PathBuf>> {
        let projects = self.projects(scope).into_iter();
        Some(projects.map(|project| project.root).collect())
    }

    /// Searches for what the bar says. The check boxes of the lines stay as they
    /// are if `keeps_checks` is set.
    fn start(&self, keeps_checks: bool, cx: &mut CommandContext<'_>) {
        let mut state = self.0.state.borrow_mut();
        if state.pending.is_some() {
            state.searched = None;
            return;
        }
        state.stop();
        state.generation += 1;
        state.problem = None;
        state.unchecked = if keeps_checks {
            self.0.list.unchecked()
        } else {
            BTreeSet::new()
        };
        let projects = self.projects(state.options.scope);
        state.names = names(&projects);
        let roots = projects.iter().map(|project| project.root.clone());
        state.searched = Some(roots.collect());
        if state.options.query.is_empty() || projects.is_empty() {
            state.clear();
            self.0.list.show(Vec::new(), cx.shell);
            return;
        }
        if state.replacing && state.replacement.len() > FIELD_BYTES {
            state.problem = Some("The new text is too long".to_owned());
            return;
        }
        if state.worker.is_none() {
            match Worker::new(cx.services.inbox()) {
                Ok(worker) => state.worker = Some(worker),
                Err(error) => {
                    state.problem = Some(format!("Cannot start the search: {error}"));
                    return;
                }
            }
        }
        state.versions = if state.replacing {
            versions(cx.shell)
        } else {
            SessionVersions::new()
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        state.running = Some(Running {
            cancelled: cancelled.clone(),
            is_silent: true,
        });
        let projects = projects.into_iter().map(|project| ProjectScan {
            libraries: self.0.workspace.library_roots(&project.root),
            project,
        });
        let job = Job {
            options: state.options.clone(),
            projects: projects.collect(),
            open: SeenText::of_open_documents(cx.shell),
            cancelled,
            replacement: state.replacing.then(|| state.replacement.clone()),
        };
        let generation = state.generation;
        if let Some(worker) = &state.worker {
            worker.submit(generation, job);
        }
    }

    /// Lists what the search with the number `generation` found.
    fn deliver(&self, generation: u64, update: Update, shell: &mut Shell) {
        let mut state = self.0.state.borrow_mut();
        if state.generation != generation {
            return;
        }
        let Some(running) = &mut state.running else {
            return;
        };
        let is_first = std::mem::take(&mut running.is_silent);
        let (files, end) = match update {
            Update::Error(error) => {
                // The lines of the last pattern that made sense stay.
                state.running = None;
                state.problem = Some(error);
                return;
            }
            Update::Files(files) => (files, None),
            Update::Done(limit, skipped) => (Vec::new(), Some(Outcome::Found(limit, skipped))),
        };
        if is_first {
            state.clear();
            state.outcome = Outcome::Searching;
        }
        let mut found = Vec::with_capacity(files.len());
        for mut hits in files {
            state.matches += hits.matches;
            found.push(FoundFile {
                name: name(&hits.path, &hits.root),
                group: state.names.get(&hits.root).cloned().unwrap_or_default(),
                kind: hits.kind,
                lines: std::mem::take(&mut hits.lines),
                seen: hits.seen.take(),
                workspace: None,
                path: hits.path.clone(),
            });
            if hits.replaced.is_some() {
                state.files.push(hits);
            }
        }
        if !is_first {
            self.0.list.add(found, shell);
        } else {
            found.sort_by(|a, b| (&a.group, &a.path).cmp(&(&b.group, &b.path)));
            self.0.list.show(found, shell);
            if state.replacing {
                let unchecked = std::mem::take(&mut state.unchecked);
                self.0.list.show_checks(unchecked);
            }
        }
        if let Some(outcome) = end {
            state.running = None;
            state.outcome = outcome;
        }
    }

    fn can_replace(&self, state: &State) -> bool {
        state.replacing
            && state.running.is_none()
            && state.pending.is_none()
            && state.problem.is_none()
            && matches!(state.outcome, Outcome::Found(..))
            && self.0.list.has_checked()
    }

    /// Replaces what was found in the lines that are checked.
    fn replace(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let plan = {
            let state = self.0.state.borrow();
            if !self.can_replace(&state) {
                return Ok(());
            }
            let unchecked = self.0.list.unchecked_lines();
            Plan::new(&state.files, &unchecked, &state.versions, cx.shell)
                .map_err(|error| CommandError::failed(error.to_string()))?
        };
        self.carry_out(plan, cx);
        Ok(())
    }

    /// Takes the last replacement back.
    fn undo(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let last = {
            let mut state = self.0.state.borrow_mut();
            state.can_undo().map_err(CommandError::failed)?;
            state.last.take()
        };
        if let Some(last) = last {
            self.carry_out(Plan::undo(last), cx);
        }
        Ok(())
    }

    fn carry_out(&self, plan: Plan, cx: &mut CommandContext<'_>) {
        if plan.edit.is_empty() {
            return self.completed(plan, Ok(0), cx.shell);
        }
        let forward = plan.forward;
        let started = plan.edit.prepare(cx.shell, forward).and_then(|job| {
            job.spawn_replacement(
                cx.services.inbox(),
                move |skipped, cx| {
                    let search = cx.services.get::<Search>()?;
                    let mut state = search.0.state.borrow_mut();
                    let plan = &mut state.pending.as_mut()?.plan;
                    let result =
                        (plan.edit).accept_replacement_preflight(cx.shell, forward, skipped);
                    let skipped = result.iter().flatten().map(EditError::to_string);
                    plan.skipped.extend(skipped);
                    Some(result)
                },
                move |cx, published| {
                    let search = cx.services.get::<Search>()?;
                    let open = search.0.workspace.open_projects();
                    let is_open = |root: &Path| open.iter().any(|project| project.root == root);
                    let mut state = search.0.state.borrow_mut();
                    let plan = &mut state.pending.as_mut()?.plan;
                    let mut roots = plan.roots.iter().filter(|root| is_in_project(root));
                    if let Some(closed) = roots.find(|root| !is_open(root)) {
                        return Some(Err(EditError::at(closed, "the project was closed")));
                    }
                    Some(plan.edit.commit_buffers(cx.shell, forward, published))
                },
                |result, cx| {
                    if let Some(search) = cx.services.get::<Search>() {
                        search.finish(result, cx.shell);
                    }
                },
            )
            .map_err(|error| EditError::at(Path::new("the replacement"), error))
        });
        match started {
            Ok(worker) => {
                self.0.state.borrow_mut().pending = Some(Pending {
                    plan,
                    _worker: worker,
                });
            }
            Err(error) => self.completed(plan, Err(error), cx.shell),
        }
    }

    fn finish(&self, result: DiskCompletion, shell: &mut Shell) {
        let pending = self.0.state.borrow_mut().pending.take();
        if let Some(Pending { mut plan, .. }) = pending {
            let result = plan.edit.finish(result, shell);
            self.completed(plan, result, shell);
        }
    }

    /// Says what became of a replacement, or of the way back. The lines are
    /// searched again when those in the list are not what is in the files.
    fn completed(&self, plan: Plan, result: Result<usize, EditError>, shell: &mut Shell) {
        let mut state = self.0.state.borrow_mut();
        for reason in &plan.skipped {
            let message = format!("Not replaced: {reason}");
            shell.output().append(&message, Tone::Warning);
        }
        let message = match result {
            Ok(count) if plan.forward && count > 0 => {
                let files = plan.edit.preview().into_iter();
                let files: HashSet<_> = files.map(|file| file.path).collect();
                let matches = files.iter().filter_map(|file| plan.matches.get(file)).sum();
                let mut message = format!(
                    "Replaced {} in {}",
                    counted(matches, "match"),
                    counted(files.len(), "file")
                );
                if !plan.skipped.is_empty() {
                    let left_out = counted(plan.skipped.len(), "file");
                    message.push_str(&format!(", {left_out} left out"));
                }
                self.0.list.replace(|path| files.contains(path), shell);
                state.files.clear();
                state.outcome = Outcome::Replaced(message.clone());
                state.last = Some(plan.edit);
                message
            }
            Ok(_) if plan.forward => {
                state.searched = None;
                match &plan.skipped[..] {
                    [] => "Nothing was replaced".to_owned(),
                    [reason] => format!("Nothing was replaced: {reason}"),
                    [reason, more @ ..] => {
                        let more = counted(more.len(), "more file");
                        format!("Nothing was replaced: {reason}, and {more}")
                    }
                }
            }
            Ok(count) => {
                state.searched = None;
                let files = counted(count, "file");
                format!("Took the replacement back in {files}")
            }
            Err(error) => {
                let what = if plan.forward {
                    state.searched = None;
                    "Nothing was replaced"
                } else {
                    state.last = Some(plan.edit);
                    "Cannot take the replacement back"
                };
                let message = format!("{what}: {error}");
                shell.output().append(&message, Tone::Error);
                message
            }
        };
        shell.set_status(message);
    }

    /// What the user set, for the next start.
    pub(crate) fn save(&self) -> Value {
        serde_json::to_value(&self.0.state.borrow().options).unwrap_or_default()
    }

    /// Takes what [`Self::save`] gave.
    pub(crate) fn restore(&self, saved: &Value) {
        if let Ok(options) = serde_json::from_value(saved.clone()) {
            self.0.state.borrow_mut().options = options;
        }
    }
}

/// What to call each project above its files, by its folder. One that is alone
/// has no name there.
fn names(projects: &[OpenProject]) -> HashMap<PathBuf, String> {
    let count = projects
        .iter()
        .filter(|project| is_in_project(&project.root));
    if count.count() < 2 {
        return HashMap::new();
    }
    let names = projects.iter().map(|project| {
        let same_name = projects.iter().filter(|other| other.name == project.name);
        let name = if same_name.count() == 1 {
            project.name.clone()
        } else {
            project.root.display().to_string()
        };
        (project.root.clone(), name)
    });
    names.collect()
}

/// Whether `root` is the folder of a project and not the one that stands for
/// everything outside of them.
fn is_in_project(root: &Path) -> bool {
    root.parent().is_some()
}

/// The path as it is listed: the one in the project `root`, or all of it if the
/// file is in no project.
fn name(path: &Path, root: &Path) -> String {
    let inside = path.strip_prefix(root).ok();
    let inside = inside.filter(|_| is_in_project(root));
    inside.unwrap_or(path).display().to_string()
}

/// The open documents that can be edited, by path, with their revisions and what
/// is known of their files.
fn versions(shell: &Shell) -> SessionVersions {
    (shell.documents().iter())
        .filter_map(|document| {
            let session = document.provider.session()?;
            let saved = session.baseline().load(Acquire);
            let version = (document.id, session.revision(), saved);
            Some((session.backing_path()?, version))
        })
        .collect()
}

impl ModuleResource for Search {
    fn shutdown(&self) {
        let mut state = self.0.state.borrow_mut();
        state.stop();
        state.worker.take();
    }
}

impl DocumentObserver for Search {
    /// Searches again when the user sees a list that is for other projects than
    /// those that are open, or not what is in the files.
    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        let is_due = cx.shell.is_view_shown(VIEW_SEARCH) && {
            let state = self.0.state.borrow();
            state.pending.is_none()
                && !state.options.query.is_empty()
                && state.searched != self.roots(state.options.scope)
        };
        if is_due {
            self.start(false, cx);
        }
    }
}

impl ViewProvider for Search {
    fn content(&self, _: &Shell) -> ViewContent {
        let state = self.0.state.borrow();
        let current = (self.0.workspace.project()).map(|project| project.name.clone());
        let has_project = current.is_some();
        let has_others = self.0.workspace.open_projects().len() > 1;
        let fields = state.fields(current.unwrap_or("No Project".into()), has_others);
        let action = |id, label: &str, enabled| InputAction {
            id,
            label: label.to_owned(),
            enabled,
        };
        let mut actions = Vec::new();
        let is_silent = state.running.as_ref().map(|running| running.is_silent);
        if is_silent == Some(false) {
            actions.push(action(ACTION_STOP, "Stop", true));
        }
        let is_replaced = matches!(state.outcome, Outcome::Replaced(_));
        if is_replaced && state.can_undo().is_ok() {
            actions.push(action(ACTION_UNDO, "Undo", true));
        } else if state.replacing {
            actions.push(action(ACTION_REPLACE, "Replace", self.can_replace(&state)));
        }
        let roots = self.0.list.rows();
        let summary = state.summary(self.0.list.counts());
        let empty_hint = if !has_project && state.options.scope != Scope::OpenFiles {
            "Open a project to search in it".to_owned()
        } else if state.options.query.is_empty() {
            "Type a text to find it in the project".to_owned()
        } else {
            summary.clone()
        };
        ViewContent::Tree(TreeModel {
            bar: Some(BarModel {
                fields,
                actions,
                summary: Some(if roots.is_empty() && !is_replaced {
                    String::new()
                } else {
                    summary
                }),
                problem: state.problem.clone(),
                busy: is_silent == Some(true),
            }),
            roots,
            selected: self.0.list.selected(),
            follows: Some(Followed::Nothing),
            busy: is_silent.is_some(),
            empty_hint,
            ..TreeModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::FieldChanged(id, input) => {
                self.0.state.borrow_mut().change(&id, input);
                self.start(id == REPLACEMENT, cx);
                Ok(())
            }
            ViewEvent::InputAction { action, .. } => match action.as_str() {
                ACTION_REPLACE => self.replace(cx),
                ACTION_UNDO => self.undo(cx),
                _ => {
                    let mut state = self.0.state.borrow_mut();
                    state.stop();
                    state.outcome = Outcome::Stopped;
                    Ok(())
                }
            },
            event => {
                self.0.list.handle(&event, cx.shell);
                Ok(())
            }
        }
    }
}
