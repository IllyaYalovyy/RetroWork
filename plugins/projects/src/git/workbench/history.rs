//! A pane with the commits of a repository, of a part of it or of some lines,
//! and what the selected one did. Opening a commit reviews it.

use gix::ObjectId;
use retrowork_platform::{
    BarModel, CommandDefinition, DesktopRequest, FieldInput, FieldValue, FocusTarget, Followed,
    FormField, InputAction, MarkdownModel, RowKind, counted, markdown_text,
};
use serde_json::{Value, json};
use std::{
    iter,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};

use super::{
    blame::{describe, made, now},
    review::Base,
    sync::{Operation, UNDO_COMMIT},
    *,
};
use crate::git::{
    blame::Authored,
    comparison::{Since, short},
    history::{self, Changes, Entry, Names, Subject},
};

const VIEW: &str = "git.history";
const SHOW: &str = "git.show-history";
const SHOW_FILE: &str = "git.show-file-history";
const SHOW_LINES: &str = "git.show-line-history";
const SEARCH: &str = "git.search-history";
const PICK: &str = "git.cherry-pick";
const REVERT: &str = "git.revert-commit";

/// The fields and the button above the list.
const QUERY: &str = "query";
const ABOUT: &str = "about";
const BRANCH: &str = "branch";
const MORE: &str = "more";
/// Starts the address of a link to a changed file, before its number.
const FILE_LINK: &str = "file:";

/// Where a command was called that is about the row there.
const IN_TREE: &str = "tree";
const IN_CHANGES: &str = "changes";
/// Tells the command that undoes the last commit that it is the selected one.
pub(super) const LISTED: &str = "listed";

/// How many commits are listed at first, and with each request for more.
const PAGE: usize = 1_000;
/// How often the list grows while the history is read.
const BATCH: Duration = Duration::from_millis(100);
/// How long the user rests before the text that they typed is looked for, or the
/// files of the commit that they went to are read.
const REST: Duration = Duration::from_millis(80);

/// The commits that the pane lists.
#[derive(Default)]
pub(super) struct History(RefCell<State>);

#[derive(Default)]
struct State {
    /// What the list can be about, from everything to a few lines.
    subjects: Vec<Subject>,
    about: usize,
    /// The full name of the branch that the user chose. Otherwise the list is about
    /// what is checked out.
    branch: Option<String>,
    query: String,
    limit: usize,
    /// The state of the worktrees that the list is for. A commit changes it.
    worktrees: usize,
    names: Names,
    entries: Vec<Entry>,
    /// A row for each of the entries.
    rows: Vec<TreeNode>,
    /// Whether the history goes on after the last one.
    is_cut: bool,
    problem: Option<String>,
    selected: Option<String>,
    shown: Shown,
    /// Stops the reading of the list. There is one as long as it goes on.
    reading: Option<Arc<AtomicBool>>,
    /// The same for the files of the selected commit.
    looking: Option<Arc<AtomicBool>>,
}

/// What the text beside the list tells.
#[derive(Default)]
struct Shown {
    /// The commit that it is about, with its branches and tags.
    about: Option<(Entry, String)>,
    text: Rc<str>,
    /// The files that it has links to.
    files: Vec<PathBuf>,
}

/// What a thread looks for in a repository.
struct Question {
    subject: Subject,
    branch: Option<String>,
    /// Each in lower case.
    words: Vec<String>,
    limit: usize,
    /// The list is up to date as long as these are.
    known: Option<Names>,
}

/// Commits that were found.
#[derive(Default)]
struct Found {
    /// Come with the first commits, which take the place of those before.
    names: Option<Names>,
    commits: Vec<Entry>,
    is_cut: bool,
}

/// Stops the work before and returns what stops the next.
fn restart(work: &mut Option<Arc<AtomicBool>>) -> Arc<AtomicBool> {
    let stop = Arc::<AtomicBool>::default();
    if let Some(before) = work.replace(stop.clone()) {
        before.store(true, Relaxed);
    }
    stop
}

impl Question {
    /// Reads the commits. Gives them to `tell` in parts when that takes long, and
    /// returns the rest. Returns `None` if no branch or tag moved since the list
    /// was read, or once it is to `stop`.
    fn answer(&self, stop: &AtomicBool, tell: &dyn Fn(Found)) -> gix::Result<Option<Found>> {
        let mut repo = history::open(&self.subject.root)?;
        let names = Names::read(&repo)?;
        if self.known.as_ref() == Some(&names) {
            return Ok(None);
        }
        let branch = names.other(self.branch.as_deref());
        let mut found = Found {
            names: Some(names),
            ..Found::default()
        };
        let (mut count, mut told) = (0, Instant::now());
        history::read(&mut repo, &self.subject, branch, |entry| {
            if let Some(entry) = entry.filter(|entry| self.is_about(&entry.commit)) {
                if count == self.limit {
                    found.is_cut = true;
                    return false;
                }
                count += 1;
                found.commits.push(entry);
            }
            let has_news = found.names.is_some() || !found.commits.is_empty();
            if has_news && told.elapsed() >= BATCH {
                told = Instant::now();
                tell(std::mem::take(&mut found));
            }
            !stop.load(Relaxed)
        })?;
        Ok(Some(found))
    }

    /// Whether a commit has every word that the user looks for.
    fn is_about(&self, commit: &Authored) -> bool {
        if self.words.is_empty() {
            return true;
        }
        let text = [&*commit.summary, &commit.body, &commit.author].join("\n");
        let text = text.to_lowercase();
        let has = |word: &String| text.contains(word) || commit.id.starts_with(word);
        self.words.iter().all(has)
    }
}

impl State {
    fn subject(&self) -> Option<&Subject> {
        self.subjects.get(self.about)
    }

    /// The commit that the user went to, or else the latest one.
    fn current(&self) -> Option<&Entry> {
        let selected = self.selected.as_ref();
        let selected = selected.and_then(|id| self.entries.iter().find(|it| it.commit.id == *id));
        selected.or_else(|| self.entries.first())
    }

    /// The branch that the list is about, unless it is what is checked out. The lines
    /// in an editor belong to that.
    fn other_branch(&self) -> Option<&str> {
        let has_lines = self.subject().is_some_and(|it| it.rows.is_some());
        self.branch.as_deref().filter(|_| !has_lines)
    }

    fn take(&mut self, found: Found) {
        if let Some(names) = found.names {
            self.branch = names.other(self.branch.as_deref()).map(str::to_owned);
            self.names = names;
            self.entries.clear();
            self.rows.clear();
            self.problem = None;
        }
        self.is_cut = found.is_cut;
        let names = &self.names;
        let rows = (found.commits.iter()).map(|it| row(&it.commit, names.of(&it.commit.id)));
        self.rows.extend(rows);
        self.entries.extend(found.commits);
    }

    fn summary(&self) -> String {
        let commits = counted(self.rows.len(), "commit");
        match self.rows.len() {
            0 => String::new(),
            _ if self.is_cut => format!("The latest {commits}"),
            _ => commits,
        }
    }

    /// Why the list is empty.
    fn hint(&self) -> &'static str {
        if self.reading.is_some() {
            return "Reading the history…";
        }
        match self.subject() {
            _ if !self.query.trim().is_empty() => "No commit has these words",
            Some(Subject { rows: Some(_), .. }) => "The last commit does not have these lines yet",
            Some(Subject { path: Some(_), .. }) => "The last commit does not have this yet",
            _ => "There is no commit yet",
        }
    }
}

/// Names what a history is about.
fn label(subject: &Subject) -> String {
    let Some(path) = &subject.path else {
        return "All Files".into();
    };
    let name = path.file_name().unwrap_or(path.as_os_str());
    let name = name.to_string_lossy();
    match &subject.rows {
        None => name.into_owned(),
        Some((rows, _)) if rows.len() == 1 => format!("Line {} of {name}", rows.end),
        Some((rows, _)) => format!("Lines {} to {} of {name}", rows.start + 1, rows.end),
    }
}

fn row(commit: &Authored, names: &[String]) -> TreeNode {
    let mut about: Vec<_> = names.iter().map(String::as_str).collect();
    let day = made(commit.time, "%-d %b %Y");
    about.extend([&*commit.author, &day]);
    let summary = match &*commit.summary {
        "" => "No message",
        summary => summary,
    };
    TreeNode {
        detail: Some(about.join(" · ")),
        title: Some(summary.to_owned()),
        ..TreeNode::leaf(&*commit.id, summary).of_kind(RowKind::Commit)
    }
}

impl Shown {
    /// Tells about a commit what its message says.
    fn new(entry: Entry, names: String) -> Self {
        let mut text = describe(&entry.commit, &names, now());
        text.push('\n');
        Self {
            about: Some((entry, names)),
            text: text.into(),
            files: Vec::new(),
        }
    }

    /// Goes on with the files that the commit changed.
    fn add(&mut self, changes: Result<Changes, String>) {
        let more = match changes {
            Ok(changes) => {
                let more = describe_changes(&changes);
                self.files = changes.files.into_iter().map(|file| file.path).collect();
                more
            }
            Err(error) => markdown_text(&error),
        };
        self.text = format!("{}\n---\n\n{more}\n", self.text).into();
    }
}

/// The lines that the history is about, and the files that a commit changed, with
/// links.
fn describe_changes(changes: &Changes) -> String {
    let mut text = String::new();
    if !changes.lines.is_empty() {
        // The lines may have such a block themselves.
        let mut fence = "```".to_owned();
        while changes.lines.contains(&fence) {
            fence.push('`');
        }
        text.push_str(&format!("{fence}diff\n{}{fence}\n\n", changes.lines));
    }
    let shown = |path: &Path| markdown_text(&path.display().to_string());
    let count = changes.files.len() + changes.others;
    let counts = changes.files.iter().filter_map(|file| file.counts);
    let sum = |sum: (u32, u32), it: (u32, u32)| (sum.0 + it.0, sum.1 + it.1);
    let total = line_counts(counts.fold((0, 0), sum));
    text.push_str(&format!("{} changed{total}\n", counted(count, "file")));
    for (number, file) in changes.files.iter().enumerate() {
        let sign = file.kind.mark().sign;
        let from = file.from.as_deref().map(shown);
        let from = from.map(|from| format!("{from} → ")).unwrap_or_default();
        let (path, counts) = (
            shown(&file.path),
            line_counts(file.counts.unwrap_or_default()),
        );
        text.push_str(&format!(
            "\n- `{sign}` {from}[{path}]({FILE_LINK}{number}){counts}"
        ));
    }
    if changes.others > 0 {
        let others = counted(changes.others, "more file");
        text.push_str(&format!("\n- {others}"));
    }
    text
}

/// The numbers of added and removed lines, such as ` +12 −4`.
fn line_counts((added, removed): (u32, u32)) -> String {
    let count = |sign, count| match count {
        0 => String::new(),
        _ => format!(" {sign}{count}"),
    };
    count('+', added) + &count('−', removed)
}

/// Tells what a history can be about, from everything to a few lines.
type Subjects = fn(&Git, &Shell, Option<&Value>) -> Result<Vec<Subject>, String>;

impl Git {
    pub(super) fn contribute_history(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        let view = ViewId::literal(VIEW);
        let pane = Rc::new(Pane(self.clone()));
        cx.view(view.clone(), "History", ViewLocation::Bottom, 50, pane)?;
        cx.view_on_demand(&view)?;
        let shows: [(_, _, Subjects); 3] = [
            (SHOW, "Git History", Git::whole_history),
            (SHOW_FILE, "Git File History", Git::file_history),
            (SHOW_LINES, "Git Line History", Git::line_history),
        ];
        for (name, title, subjects) in shows {
            let id = CommandId::literal(name);
            let (git, asked) = (self.clone(), self.clone());
            let command = CommandDefinition::new(id.clone(), title, move |cx| {
                let subjects = subjects(&git, cx.shell, cx.args);
                git.show_history(subjects.map_err(CommandError::failed)?, cx)
            });
            let command = command
                .available_when(move |shell, _, args| subjects(&asked, shell, args).map(drop))
                .in_context_when_available();
            cx.register_command(command)?;
            cx.command_keywords(&id, &["log", "commits", "author"])?;
        }
        let [all, file, lines] = [SHOW, SHOW_FILE, SHOW_LINES].map(CommandId::literal);
        cx.key_binding("ctrl-alt-y", all.clone(), None)?;
        let menu = MenuId::literal(MENU_GIT);
        cx.menu_item(menu.clone(), "history", "History", all, None, 5)?;
        let title = "File History";
        cx.menu_item(menu, "file-history", title, file.clone(), None, 6)?;
        let editor = MenuContext::Editor;
        cx.context_menu_item(
            editor.clone(),
            "file-history",
            title,
            file.clone(),
            None,
            340,
        )?;
        cx.context_menu_item(
            editor,
            "line-history",
            "Line History",
            lines.clone(),
            None,
            341,
        )?;
        cx.view_action(ViewId::literal(blame::VIEW), "git-graph", lines, None, 1)?;
        for (view, place, order) in [
            (VIEW_TREE, IN_TREE, 390),
            (VIEW_FILES, IN_TREE, 390),
            (super::VIEW, IN_CHANGES, 1),
        ] {
            let context = MenuContext::TreeNode(ViewId::literal(view));
            let args = Some(json!(place));
            cx.context_menu_item(context, "file-history", title, file.clone(), args, order)?;
        }
        self.contribute_commit_commands(cx)
    }

    /// What can be done with the selected commit, and with the pane itself.
    fn contribute_commit_commands(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        type Run = fn(&Git, &mut CommandContext<'_>) -> Result<(), CommandError>;
        let commands: [(_, _, _, _, Run); 7] = [
            (
                "git.review-commit",
                "Review This Commit",
                None,
                0,
                |git, cx| git.review_listed(None, cx.shell),
            ),
            (
                "git.compare-with-commit",
                "Compare With This Commit",
                None,
                1,
                |git, cx| {
                    let (root, id) = git.listed_commit()?;
                    let base = Base::Since(Since::Commit(id));
                    review::open_with_base(cx.shell, &root, base, None);
                    Ok(())
                },
            ),
            (
                "git.branch-at-commit",
                "New Branch Here…",
                None,
                100,
                Git::branch_at_listed,
            ),
            (PICK, "Cherry-Pick This Commit", None, 101, |git, cx| {
                git.apply_listed(Operation::Pick, cx)
            }),
            (REVERT, "Revert This Commit", None, 102, |git, cx| {
                git.apply_listed(Operation::Revert, cx)
            }),
            (
                "git.copy-listed-commit-id",
                "Copy Commit Id",
                Some("ctrl-c"),
                200,
                |git, cx| {
                    let (_, id) = git.listed_commit()?;
                    cx.shell.ask_desktop(DesktopRequest::Copy(id.to_string()));
                    Ok(())
                },
            ),
            (SEARCH, "Search History", Some("ctrl-f"), 300, |_, cx| {
                cx.shell.request_field(ViewId::literal(VIEW), QUERY);
                Ok(())
            }),
        ];
        let context = MenuContext::TreeNode(ViewId::literal(VIEW));
        for (name, title, key, order, run) in commands {
            let id = CommandId::literal(name);
            let (git, asked) = (self.clone(), self.clone());
            let command = CommandDefinition::new(id.clone(), title, move |cx| run(&git, cx))
                .available_when(move |shell, _, _| {
                    if !shell.is_view_shown(VIEW) {
                        return Err("Show the history first".into());
                    }
                    if name == SEARCH {
                        return Ok(());
                    }
                    let is_elsewhere = asked.history.0.borrow().other_branch().is_some();
                    match name {
                        PICK if !is_elsewhere => {
                            return Err("What is checked out has this commit already".into());
                        }
                        REVERT if is_elsewhere => {
                            return Err(
                                "Only a commit of what is checked out can be reverted".into()
                            );
                        }
                        _ => {}
                    }
                    asked.listed_commit().map(drop).map_err(|it| it.to_string())
                });
            cx.register_command(command.hide_when_unavailable())?;
            let item = name.trim_start_matches("git.");
            cx.context_menu_item(context.clone(), item, title, id, None, order)?;
            if let Some(key) = key {
                cx.context_menu_key(&context, item, key)?;
            }
        }
        for (name, words) in [(PICK, &["copy", "apply"] as &[_]), (REVERT, &["undo"])] {
            cx.command_keywords(&CommandId::literal(name), words)?;
        }
        let undo = CommandId::literal(UNDO_COMMIT);
        let args = Some(json!(LISTED));
        cx.context_menu_item(context, "undo-commit", "Undo This Commit", undo, args, 103)
    }

    fn whole_history(&self, shell: &Shell, _: Option<&Value>) -> Result<Vec<Subject>, String> {
        let place = self.review_or_place(shell);
        let (root, _) = place.ok_or_else(|| self.no_worktree().to_owned())?;
        Ok(vec![Subject::whole(root)])
    }

    /// The history of the file in front, or of the file or folder whose row the
    /// command was called for.
    fn file_history(&self, shell: &Shell, args: Option<&Value>) -> Result<Vec<Subject>, String> {
        let place = match args.and_then(Value::as_str) {
            Some(IN_TREE) => {
                (self.workspace.highlighted_path()).and_then(|path| self.place_in_worktree(&path))
            }
            Some(IN_CHANGES) => {
                let selection = self.selection.borrow();
                let row = selection.selected.as_deref().and_then(changes::row_place);
                row.map(|(root, path)| (root, path.unwrap_or_default()))
            }
            _ => (shell.active_document())
                .and_then(|document| self.place_in_worktree(document.backing_file()?)),
        };
        let (root, path) = place.ok_or("Open a file of a Git worktree first")?;
        let whole = Subject::whole(root);
        if path.as_os_str().is_empty() {
            return Ok(vec![whole]);
        }
        let part = Subject {
            path: Some(path),
            ..whole.clone()
        };
        Ok(vec![whole, part])
    }

    /// The history of the selected lines, or of the line of the caret.
    fn line_history(&self, shell: &Shell, _: Option<&Value>) -> Result<Vec<Subject>, String> {
        let mut subjects = self.file_history(shell, None)?;
        let session = (shell.active_document())
            .and_then(|document| document.provider.session())
            .ok_or("Only the lines of a file that can be edited have a history")?;
        if let Some(file) = subjects.last() {
            let line = session.cursor().line;
            let rows = session.selected_rows().unwrap_or(line - 1..line);
            let lines = Subject {
                rows: Some((rows, session.text())),
                ..file.clone()
            };
            subjects.push(lines);
        }
        Ok(subjects)
    }

    /// Lists the commits about the last of `subjects`, and gives the list the
    /// keyboard. The user can choose the others.
    fn show_history(
        &self,
        subjects: Vec<Subject>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let view = ViewId::literal(VIEW);
        cx.shell.show_view(view.clone());
        cx.shell.request_focus(FocusTarget::ViewTree(view));
        {
            let mut state = self.history.0.borrow_mut();
            state.about = subjects.len() - 1;
            state.subjects = subjects;
            state.branch = None;
            state.query.clear();
            state.limit = PAGE;
            state.worktrees = self.worktrees_read();
            state.selected = None;
        }
        self.read_history(None, Duration::ZERO)
    }

    /// Tells the states of the worktrees that were read one after the other apart.
    fn worktrees_read(&self) -> usize {
        Arc::as_ptr(&self.repositories.borrow()).addr()
    }

    /// Reads the history again after a commit or anything else that moved a branch,
    /// while the pane is on screen.
    pub(super) fn follow_history(&self, cx: &mut CommandContext<'_>) {
        let worktrees = self.worktrees_read();
        if !cx.shell.is_view_shown(VIEW) || self.history.0.borrow().worktrees == worktrees {
            return;
        }
        let known = {
            let whole = self.whole_history(cx.shell, None).unwrap_or_default();
            let mut state = self.history.0.borrow_mut();
            state.worktrees = worktrees;
            let is_there = (state.subjects.first())
                .is_some_and(|it| self.place_in_worktree(&it.root).is_some());
            if !is_there {
                // It was closed, or the pane was not used yet.
                let (query, limit) = (std::mem::take(&mut state.query), PAGE);
                *state = State {
                    subjects: whole,
                    query,
                    limit,
                    worktrees,
                    ..State::default()
                };
            }
            // What the user asked for is still to be listed while it is read.
            (is_there && state.reading.is_none()).then(|| state.names.clone())
        };
        if let Err(error) = self.read_history(known, Duration::ZERO) {
            cx.shell.report_failure(error.to_string());
        }
    }

    /// Reads the commits that the list is about, unless no branch or tag moved
    /// since it was read, with the `known` names.
    fn read_history(&self, known: Option<Names>, rest: Duration) -> Result<(), CommandError> {
        let (question, stop) = {
            let mut state = self.history.0.borrow_mut();
            let Some(subject) = state.subject().cloned() else {
                return Ok(());
            };
            let words = state.query.split_whitespace();
            let question = Question {
                branch: state.other_branch().map(str::to_owned),
                subject,
                words: words.map(str::to_lowercase).collect(),
                limit: state.limit,
                known,
            };
            (question, restart(&mut state.reading))
        };
        let (inbox, stopped) = (self.inbox.clone(), stop.clone());
        let tell = move |found: Found| {
            let stopped = stopped.clone();
            let _ = inbox.post_blocking(Box::new(move |cx| {
                if let Some(git) = cx.services.get::<Git>()
                    && !stopped.load(Relaxed)
                {
                    git.list_commits(found, cx);
                }
            }));
        };
        let stopped = stop.clone();
        let answer = move || {
            thread::sleep(rest);
            if stopped.load(Relaxed) {
                return Ok(None);
            }
            let found = question.answer(&stopped, &tell);
            found.map_err(|error| error.to_string())
        };
        self.in_background(answer, move |git, found, cx| {
            if stop.load(Relaxed) {
                return;
            }
            git.history.0.borrow_mut().reading = None;
            match found {
                Ok(Some(found)) => git.list_commits(found, cx),
                Ok(None) => {}
                Err(error) => git.history.0.borrow_mut().problem = Some(error),
            }
        })
        .map(drop)
    }

    fn list_commits(&self, found: Found, cx: &mut CommandContext<'_>) {
        self.history.0.borrow_mut().take(found);
        if let Err(error) = self.look_at_commit() {
            cx.shell.report_failure(error.to_string());
        }
    }

    /// Tells about the selected commit: what its message says at once, and which
    /// files it changed as soon as they were read.
    fn look_at_commit(&self) -> Result<(), CommandError> {
        let (root, entry, stop) = {
            let mut state = self.history.0.borrow_mut();
            let (Some(subject), Some(entry)) = (state.subject(), state.current()) else {
                state.shown = Shown::default();
                return Ok(());
            };
            let names = state.names.of(&entry.commit.id).join(", ");
            let (root, about) = (subject.root.clone(), (entry.clone(), names));
            if state.shown.about.as_ref() == Some(&about) {
                return Ok(());
            }
            let entry = about.0.clone();
            state.shown = Shown::new(about.0, about.1);
            (root, entry, restart(&mut state.looking))
        };
        let stopped = stop.clone();
        let read = move || {
            thread::sleep(REST);
            if stopped.load(Relaxed) {
                return None;
            }
            let changes = history::open(&root)
                .and_then(|repo| history::changes(&repo, &entry.commit.id, entry.part.as_ref()));
            Some(changes.map_err(|error| error.to_string()))
        };
        self.in_background(read, move |git, changes, _| {
            if let Some(changes) = changes.filter(|_| !stop.load(Relaxed)) {
                git.history.0.borrow_mut().shown.add(changes);
            }
        })
        .map(drop)
    }

    /// The worktree and the id of the selected commit.
    fn listed_commit(&self) -> Result<(PathBuf, ObjectId), CommandError> {
        let state = self.history.0.borrow();
        let id = |entry: &Entry| ObjectId::from_hex(entry.commit.id.as_bytes()).ok();
        let root = state.subject().map(|subject| subject.root.clone());
        (root.zip(state.current().and_then(id)))
            .ok_or_else(|| CommandError::failed("There is no commit"))
    }

    /// The worktree whose last commit is the selected one.
    pub(super) fn last_listed(&self) -> Option<PathBuf> {
        let (root, id) = self.listed_commit().ok()?;
        let state = self.history.0.borrow();
        (state.other_branch().is_none() && state.names.head == Some(id)).then_some(root)
    }

    /// Asks for the name of a branch that starts at the selected commit.
    fn branch_at_listed(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.idle()?;
        let (root, id) = self.listed_commit()?;
        let state = self.history.0.borrow();
        let summary = state.current().map(|entry| entry.commit.summary.clone());
        let start = (id, summary.unwrap_or_default());
        self.ask_for_branch(&root, String::new(), Some(start), cx.shell)
    }

    /// Makes a commit with the changes of the selected one, or with their reverse. Of
    /// a merge, these are the changes that it brought in.
    fn apply_listed(
        &self,
        operation: Operation,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (root, id) = self.listed_commit()?;
        let is_merge = (self.history.0.borrow().current()).is_some_and(|entry| entry.is_merge);
        let id = id.to_string();
        let names: &[_] = if is_merge {
            &[&id, "--mainline=1"]
        } else {
            &[&id]
        };
        self.start_sync(operation, &root, names, cx)
    }

    /// Reviews what the selected commit changed. Goes to `file` in the review, or
    /// else to what the history is about.
    fn review_listed(&self, file: Option<PathBuf>, shell: &mut Shell) -> Result<(), CommandError> {
        let (root, id) = self.listed_commit()?;
        let place = file.map(|file| (file, None)).or_else(|| {
            let state = self.history.0.borrow();
            let subject = state.subject()?;
            let line = subject.rows.as_ref().map(|(rows, _)| rows.start);
            Some((subject.path.clone()?, line))
        });
        review::open_with_base(shell, &root, Base::Since(Since::Only(id)), place);
        Ok(())
    }
}

/// The view of [`Git`]'s [`History`].
struct Pane(Rc<Git>);

impl ViewProvider for Pane {
    fn content(&self, _: &Shell) -> ViewContent {
        let state = self.0.history.0.borrow();
        if state.subjects.is_empty() {
            return ViewContent::Tree(TreeModel {
                empty_hint: self.0.no_worktree().into(),
                ..TreeModel::default()
            });
        }
        let query = FieldValue::text(&state.query, "Message, author or id");
        let mut fields = vec![FormField::new(QUERY, "Search", query).with_icon("search")];
        if state.subjects.len() > 1 {
            let about = FieldValue::OneOf {
                options: state.subjects.iter().map(label).collect(),
                chosen: Some(state.about),
                otherwise: String::new(),
            };
            fields.push(FormField::new(ABOUT, "History Of", about));
        }
        let has_lines = state.subject().is_some_and(|it| it.rows.is_some());
        if !has_lines && state.names.others().next().is_some() {
            let current = (state.names.branch.as_deref()).map_or("Checked Out", short);
            let others = state.names.others();
            let chosen = (state.branch.as_ref())
                .and_then(|branch| others.clone().position(|other| other == branch));
            let branch = FieldValue::OneOf {
                options: (iter::once(current).chain(others.map(|name| short(name))))
                    .map(str::to_owned)
                    .collect(),
                chosen: Some(chosen.map_or(0, |other| other + 1)),
                otherwise: String::new(),
            };
            fields.push(FormField::new(BRANCH, "Branch", branch));
        }
        let more = state.is_cut.then(|| InputAction {
            id: MORE,
            label: "Show More".into(),
            enabled: state.reading.is_none(),
        });
        let tree = TreeModel {
            bar: Some(BarModel {
                fields,
                actions: more.into_iter().collect(),
                summary: Some(state.summary()),
                problem: state.problem.clone(),
                busy: state.reading.is_some(),
            }),
            roots: state.rows.clone(),
            selected: state.current().map(|entry| entry.commit.id.clone()),
            follows: Some(Followed::Nothing),
            busy: state.reading.is_some(),
            empty_hint: state.hint().into(),
            ..TreeModel::default()
        };
        if state.rows.is_empty() {
            return ViewContent::Tree(tree);
        }
        let text = MarkdownModel {
            text: state.shown.text.clone(),
            ..MarkdownModel::default()
        };
        ViewContent::TreeMarkdown(tree, text)
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let git = &self.0;
        let mut state = git.history.0.borrow_mut();
        let rest = match event {
            ViewEvent::FieldChanged(_, FieldInput::Text(query)) => {
                state.query = query;
                state.limit = PAGE;
                REST
            }
            ViewEvent::FieldChanged(field, FieldInput::Option(chosen)) => {
                if field == BRANCH {
                    let other = chosen.checked_sub(1);
                    state.branch = other.and_then(|at| state.names.others().nth(at).cloned());
                } else {
                    state.about = chosen;
                }
                state.limit = PAGE;
                Duration::ZERO
            }
            ViewEvent::InputAction { .. } => {
                state.limit += PAGE;
                Duration::ZERO
            }
            ViewEvent::TreeSelect(id) => {
                state.selected = Some(id);
                drop(state);
                return git.look_at_commit();
            }
            ViewEvent::TreeActivate(id) => {
                state.selected = Some(id);
                drop(state);
                git.look_at_commit()?;
                return git.review_listed(None, cx.shell);
            }
            ViewEvent::OpenLink(link) => {
                let number = link.strip_prefix(FILE_LINK);
                let number = number.and_then(|number| number.parse::<usize>().ok());
                let file = number.and_then(|number| state.shown.files.get(number).cloned());
                drop(state);
                return file.map_or(Ok(()), |file| git.review_listed(Some(file), cx.shell));
            }
            _ => return Ok(()),
        };
        drop(state);
        git.read_history(None, rest)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use retrowork_platform::{PathRequest, Platform, TextPoint, ViewTarget, review::ReviewModel};

    use super::{super::tests::platform, *};
    use crate::{
        config::{Group, LogicalRoot, ProjectConfig},
        git::repository::tests::{git, init},
    };

    /// The pane of an open project whose repository has three commits.
    struct Fixture {
        platform: Platform,
        root: PathBuf,
        _directory: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            init(&root);
            // The commits that the application makes need an author, too.
            for (key, value) in [
                ("user.name", "RetroWork"),
                ("user.email", "test@example.invalid"),
                ("commit.gpgsign", "false"),
                ("core.hooksPath", ".git/hooks"),
            ] {
                git(&root, &["config", key, value]);
            }
            let sources = LogicalRoot {
                group: Group::Sources,
                path: "src".into(),
            };
            ProjectConfig::new("app".into(), "projects.files".into(), vec![sources])
                .create(retrowork_platform::here().files(), &root)
                .unwrap();
            fs::create_dir(root.join("src")).unwrap();
            let mut fixture = Self {
                platform: platform(),
                root,
                _directory: directory,
            };
            fixture.commit("src/list.txt", "one\ntwo\nthree\n", "Add the list");
            fixture.commit("src/note.txt", "note\n", "Add a note");
            let message = "Correct the list\n\nIt was *wrong*.";
            fixture.commit("src/list.txt", "one\nTWO\nthree\n", message);
            let directory = json!({ "directory": fixture.root });
            let open = CommandId::literal(COMMAND_OPEN);
            fixture.platform.execute(&open, Some(&directory)).unwrap();
            fixture.wait("the project", |platform| {
                (platform.command_disabled_reason(&CommandId::literal(SHOW), None)).is_none()
            });
            fixture
        }

        fn commit(&self, name: &str, text: &str, message: &str) {
            fs::write(self.root.join(name), text).unwrap();
            git(&self.root, &["add", "--all"]);
            git(&self.root, &["commit", "-m", message]);
        }

        fn wait(&mut self, what: &str, ready: impl Fn(&Platform) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !ready(&self.platform) {
                let status = self.platform.shell().status();
                assert!(Instant::now() < deadline, "waiting for {what}: {status}");
                self.platform.wait(Duration::from_millis(20));
                self.platform.pump();
            }
        }

        fn run(&mut self, command: &'static str) {
            let command = CommandId::literal(command);
            self.platform.execute(&command, None).unwrap();
        }

        fn send(&mut self, event: ViewEvent) {
            let pane = ViewTarget::View(ViewId::literal(VIEW));
            self.platform.view_event(&pane, event).unwrap();
        }

        /// Waits until these commits are listed and the text beside them has
        /// `part`.
        fn await_commits(&mut self, subjects: &[&str], part: &str) {
            self.wait(part, |platform| {
                let (tree, text) = pane(platform);
                let rows = tree.roots.iter().map(|row| row.label.as_str());
                rows.eq(subjects.iter().copied()) && text.contains(part)
            });
        }

        /// Selects the commit with this subject.
        fn select(&mut self, subject: &str) {
            let (tree, _) = pane(&self.platform);
            let row = tree.roots.iter().find(|row| row.label == subject).unwrap();
            self.send(ViewEvent::TreeSelect(row.id.clone()));
        }

        /// Lists the commits of the branch with this name, and returns the others.
        fn choose_branch(&mut self, name: &str) {
            let (tree, _) = pane(&self.platform);
            let fields = tree.bar.unwrap().fields;
            let branch = fields.into_iter().find(|field| field.id == BRANCH).unwrap();
            let FieldValue::OneOf { options, .. } = branch.value else {
                panic!("{branch:?}");
            };
            let at = options.iter().position(|option| option == name).unwrap();
            let chosen = FieldInput::Option(at);
            self.send(ViewEvent::FieldChanged(BRANCH.into(), chosen));
        }

        /// The review in front once it was read.
        fn review(&mut self) -> Rc<ReviewModel> {
            let model = |platform: &Platform| {
                let front = platform.shell().front_document()?;
                match front.provider.content(platform.shell()) {
                    ViewContent::Review(model) if !model.is_reading && !model.files.is_empty() => {
                        Some(model)
                    }
                    _ => None,
                }
            };
            self.wait("a review", |platform| model(platform).is_some());
            model(&self.platform).unwrap()
        }
    }

    /// The list and the text beside it.
    fn pane(platform: &Platform) -> (TreeModel, Rc<str>) {
        match platform.view_content(&ViewId::literal(VIEW)).unwrap() {
            ViewContent::TreeMarkdown(tree, text) => (tree, text.text),
            ViewContent::Tree(tree) => (tree, "".into()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_commit_is_found_and_reviewed() {
        let mut fixture = Fixture::new();
        fixture.run(SHOW);
        let all = ["Correct the list", "Add a note", "Add the list"];
        fixture.await_commits(&all, "[src\\/list\\.txt](file:0) +1 −1");
        let (tree, text) = pane(&fixture.platform);
        assert!(text.contains("It was \\*wrong\\*\\."), "{text}");
        assert!(text.contains("main"), "{text}");
        let detail = tree.roots[0].detail.as_deref().unwrap();
        assert!(detail.starts_with("main · RetroWork · "), "{detail}");
        assert_eq!(tree.selected.as_ref(), Some(&tree.roots[0].id));
        assert_eq!(tree.bar.unwrap().summary.unwrap(), "3 commits");
        let focus = fixture.platform.shell_mut().take_focus_request();
        let list = FocusTarget::ViewTree(ViewId::literal(VIEW));
        assert_eq!(focus, Some(list));

        let type_text = |text: &str| {
            let text = FieldInput::Text(text.into());
            ViewEvent::FieldChanged(QUERY.into(), text)
        };
        fixture.send(type_text("retrowork WRONG"));
        fixture.await_commits(&all[..1], "");
        fixture.send(type_text("nothing"));
        fixture.await_commits(&[], "");
        assert_eq!(
            pane(&fixture.platform).0.empty_hint,
            "No commit has these words"
        );
        fixture.send(type_text(" "));
        fixture.await_commits(&all, "");

        // Opening a commit shows what it changed in the files as they are now.
        let note = tree.roots[1].id.clone();
        fixture.send(ViewEvent::TreeActivate(note.clone()));
        let review = fixture.review();
        let paths = |review: &ReviewModel| {
            let paths = review.files.iter().map(|file| file.path.clone());
            paths.collect::<Vec<_>>()
        };
        assert_eq!(paths(&review), ["src/note.txt"]);
        assert!(review.bases[review.base].label.ends_with(": Add a note"));

        // A link to a file goes to it as soon as its commit is shown.
        fixture.send(ViewEvent::TreeSelect(tree.roots[0].id.clone()));
        fixture.await_commits(&all, "(file:0)");
        fixture.send(ViewEvent::OpenLink("file:0".into()));
        fixture.wait("the other commit", |platform| {
            let front = platform.shell().front_document().unwrap();
            let ViewContent::Review(model) = front.provider.content(platform.shell()) else {
                return false;
            };
            paths(&model) == ["src/list.txt"]
                && model.reveal.as_ref().map(|place| &place.file) == Some(&model.files[0].id)
        });

        fixture.send(ViewEvent::TreeSelect(note.clone()));
        fixture.run("git.copy-listed-commit-id");
        let copied = fixture.platform.shell_mut().take_desktop_request();
        assert_eq!(copied, Some(DesktopRequest::Copy(note)));

        // A commit that is made elsewhere appears by itself.
        fixture.commit("src/note.txt", "other\n", "Change the note");
        let more = ["Change the note", all[0], all[1], all[2]];
        fixture.await_commits(&more, "Add a note");
    }

    #[test]
    fn a_listed_commit_is_reverted_undone_and_taken_to_another_branch() {
        let mut fixture = Fixture::new();
        let all = ["Correct the list", "Add a note", "Add the list"];
        let note = fixture.root.join("src/note.txt");
        let message = |platform: &Platform| {
            let git = platform.services().get::<Git>().unwrap();
            git.commit_input().unwrap().initial_text
        };
        let ends = |platform: &Platform, words: &str| platform.shell().status().ends_with(words);
        fixture.run(SHOW);
        fixture.await_commits(&all, "");

        fixture.select(all[1]);
        fixture.run(REVERT);
        let reverted = "Revert \"Add a note\"";
        fixture.await_commits(&[reverted, all[0], all[1], all[2]], "");
        assert!(!note.exists());

        // The files stay as they are, and the message can be used again.
        fixture.select(reverted);
        let undo = CommandId::literal(UNDO_COMMIT);
        (fixture.platform.execute(&undo, Some(&json!(LISTED)))).unwrap();
        fixture.await_commits(&all, "");
        assert!(!note.exists());
        let kept = message(&fixture.platform);
        assert!(kept.starts_with(reverted), "{kept}");

        git(&fixture.root, &["reset", "--hard"]);
        fixture.select(all[2]);
        fixture.run("git.branch-at-commit");
        let Some(PathRequest::Name(request)) = fixture.platform.shell_mut().take_path_request()
        else {
            panic!("the branch needs a name");
        };
        fixture.platform.answer_name(request, "early".into());
        fixture.await_commits(&all[2..], "early");
        assert!(!note.exists());

        // The commits of the other branch can be read, and taken over once.
        for told in ["completed", "the branch has all of it already"] {
            fixture.choose_branch("main");
            fixture.await_commits(&all, "");
            fixture.select(all[1]);
            fixture.run(PICK);
            fixture.wait(told, |platform| ends(platform, told));
            assert!(note.exists());
            fixture.choose_branch("early");
            fixture.await_commits(&all[1..], "early");
        }
    }

    #[test]
    fn a_chosen_branch_is_listed_when_git_has_news_at_the_same_moment() {
        let mut fixture = Fixture::new();
        git(&fixture.root, &["branch", "early", "HEAD~2"]);
        let all = ["Correct the list", "Add a note", "Add the list"];
        fixture.run(SHOW);
        fixture.await_commits(&all, "");
        let service = fixture.platform.services().get::<Git>().unwrap();
        let news = Repositories::read(std::slice::from_ref(&fixture.root));
        *service.repositories.borrow_mut() = Arc::new(news);
        fixture.choose_branch("early");
        fixture.await_commits(&all[2..], "early");
    }

    #[test]
    fn the_history_of_a_line_leads_through_its_changes() {
        let mut fixture = Fixture::new();
        let file = fixture.root.join("src/list.txt");
        retrowork_editor::open_source_file(fixture.platform.shell_mut(), &file);
        fixture.platform.flush_requests().unwrap();
        let session = |platform: &Platform| platform.shell().active_document()?.provider.session();
        fixture.wait("the file", |platform| session(platform).is_some());
        fixture.run(SHOW_FILE);
        let both = ["Correct the list", "Add the list"];
        fixture.await_commits(
            &both,
            "```diff\n@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n three\n```",
        );

        let caret = session(&fixture.platform).unwrap();
        caret.set_cursor(TextPoint::new(2, 1));
        fixture.run(SHOW_LINES);
        fixture.await_commits(&both, "+TWO");
        caret.set_cursor(TextPoint::new(1, 1));
        fixture.run(SHOW_LINES);
        fixture.await_commits(&both[1..], "+one");
        let (tree, _) = pane(&fixture.platform);
        let about = tree.bar.unwrap().fields.remove(1).value;
        let options = ["All Files", "list.txt", "Line 1 of list.txt"];
        assert_eq!(
            about,
            FieldValue::OneOf {
                options: options.map(str::to_owned).to_vec(),
                chosen: Some(2),
                otherwise: String::new(),
            }
        );
        let whole = ViewEvent::FieldChanged(ABOUT.into(), FieldInput::Option(0));
        fixture.send(whole);
        fixture.await_commits(&["Correct the list", "Add a note", "Add the list"], "");
    }
}
