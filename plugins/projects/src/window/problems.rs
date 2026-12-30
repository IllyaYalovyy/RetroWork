//! The Problems view: what the tools found, beside everything the tool said
//! about one of the problems.
//!
//! Problems lists errors first, then warnings, then notes, each in the order
//! the tools reported them. One problem is chosen: the one that was opened
//! last, or the one on the line the caret was moved to. It is kept by what
//! identifies it rather than by its row, so a refresh that reorders, adds or
//! removes rows never moves the choice. Once it is gone, the problem that took
//! its row is the next one to work on.
//!
//! What tools found in the file of an open document is marked in its text and
//! moves with it, and so do its rows. Saving the document keeps the new places.
//! A row is muted once its text was edited, which may have solved the problem.

use std::collections::{HashMap, HashSet};

use retrowork_editor::{MENU_GO, look_at_source, open_source};
use retrowork_platform::{
    DesktopRequest, DocumentId, Fix, FocusTarget, MarkdownModel, StatusAction, StatusLabel,
    StatusPart,
    core::MENU_VIEW,
    counted,
    document_session::{self, DocumentSession},
    markdown_text,
};

use super::*;
use crate::{Diagnostic, Project};

const SHOW: &str = "projects.show-problems";
const SHOW_AT_CARET: &str = "projects.show-problem";
const NEXT: &str = "projects.next-problem";
const PREVIOUS: &str = "projects.previous-problem";
const COPY: &str = "projects.copy-problem";

/// Starts the address of a link to a place that a tool named, before its
/// number.
const PLACE_LINK: &str = "place:";
/// Starts the address of a link that makes a change that a tool suggests,
/// before its number.
const FIX_LINK: &str = "fix:";

/// A file and a place in it.
type Place = (PathBuf, TextPoint);

/// A row of Problems: what a tool found, who reported it and its project.
#[derive(Clone, Copy)]
struct Problem<'a> {
    severity: Severity,
    message: &'a str,
    place: Option<(&'a Path, TextPoint)>,
    details: &'a DiagnosticDetails,
    source: &'a str,
    /// The project that ran the task or owns the file.
    project: Option<&'a Project>,
    /// Whether its text was edited since the tool looked.
    edited: bool,
}

/// An open file, what a language server says about its text, where the
/// problems that other tools found in it are now, and what its editor marks.
struct OpenFile {
    path: PathBuf,
    analysis: Rc<[document_session::Diagnostic]>,
    found: Rc<[document_session::Diagnostic]>,
    marked: Rc<[document_session::Diagnostic]>,
}

/// Where the problems in open files are now, and whether their text was edited
/// since. They are known by their details, which all copies of a problem share.
type Moved = HashMap<*const DiagnosticDetails, (TextPoint, bool)>;

/// What a tool reports on a line of a file, in short.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reported {
    /// The file.
    pub file: PathBuf,
    /// The line where it is now, counted from one.
    pub line: usize,
    /// How serious it is.
    pub severity: Severity,
    /// The name of the tool.
    pub source: String,
    /// The tool's name for problems of this kind, such as `dead_code`.
    pub code: Option<String>,
    /// The first line of the message.
    pub message: String,
}

/// The problem that was chosen last.
#[derive(Clone, Debug)]
pub(super) struct Choice {
    project: Option<PathBuf>,
    severity: Severity,
    message: String,
    code: Option<String>,
    place: Option<Place>,
    /// Where it was in the list.
    row: usize,
}

/// How the editor shows a place: for a look, or to work there.
type GoTo = fn(&mut Shell, &Path, TextPoint);

/// What the choice and the caret mean for the list.
#[derive(Default)]
pub(super) struct Chosen {
    choice: Option<Choice>,
    /// The place that is being opened from here. The caret goes there without
    /// choosing another problem on the same line.
    opened: Option<Place>,
    /// The title of the fix to apply there.
    fix: Option<String>,
    /// The document, its revision and the caret in it when they were last
    /// looked at.
    caret: Option<(DocumentId, u64, TextPoint)>,
}

impl Chosen {
    /// A new task reports its problems from the start: when the chosen one is
    /// not among them, the first one is the next to work on.
    pub(super) fn start_again(&mut self) {
        if let Some(choice) = &mut self.choice {
            choice.row = 0;
        }
    }
}

impl<'a> Problem<'a> {
    fn reported(
        diagnostic: &'a Diagnostic,
        source: &'a str,
        project: Option<&'a Project>,
        moved: &Moved,
    ) -> Self {
        let now = moved.get(&Arc::as_ptr(&diagnostic.details));
        let place = diagnostic.location.as_ref().map(|place| {
            let point = now.map_or_else(|| place.point(), |(point, _)| *point);
            (place.file.as_path(), point)
        });
        Self {
            severity: diagnostic.severity,
            message: &diagnostic.message,
            place,
            details: &diagnostic.details,
            source,
            project,
            edited: now.is_some_and(|(_, edited)| *edited),
        }
    }

    fn analyzed(
        diagnostic: &'a document_session::Diagnostic,
        file: &'a Path,
        project: Option<&'a Project>,
    ) -> Self {
        Self {
            severity: diagnostic.severity,
            message: &diagnostic.message,
            place: Some((file, diagnostic.start)),
            details: &diagnostic.details,
            source: &diagnostic.source,
            project,
            edited: false,
        }
    }

    fn root(&self) -> Option<&'a Path> {
        self.project.map(|project| project.root.as_path())
    }

    /// Its message without the lines that explain it.
    fn title(&self) -> &'a str {
        self.message.lines().next().unwrap_or_default()
    }
}

impl Choice {
    fn new(problem: &Problem, row: usize) -> Self {
        Self {
            project: problem.root().map(Path::to_owned),
            severity: problem.severity,
            message: problem.message.to_owned(),
            code: problem.details.code.clone(),
            place: (problem.place).map(|(file, point)| (file.to_owned(), point)),
            row,
        }
    }

    /// The row this problem has in the list now, whichever tool reports it.
    /// Its place can be another one since: among equal problems in its file it
    /// is the nearest.
    fn row_in(&self, problems: &[Problem]) -> Option<usize> {
        let (file, before) = self
            .place
            .as_ref()
            .map(|(file, point)| (&**file, *point))
            .unzip();
        let is_it = |problem: &Problem| {
            problem.severity == self.severity
                && problem.message == self.message
                && problem.details.code == self.code
                && problem.place.map(|(file, _)| file) == file
                && problem.root() == self.project.as_deref()
        };
        let distance = |problem: &Problem| {
            let ((_, now), before) = problem.place.zip(before)?;
            let columns = now.column.abs_diff(before.column);
            Some((now.line.abs_diff(before.line), columns))
        };
        (problems.iter().enumerate())
            .filter(|(_, problem)| is_it(problem))
            .min_by_key(|(_, problem)| distance(problem))
            .map(|(row, _)| row)
    }
}

/// The problem that the view shows in full.
#[derive(Clone, Copy)]
struct Current {
    row: usize,
    /// Whether the user was there, so that the next one is the one after it.
    visited: bool,
}

/// The chosen problem, or the one that took its row when it is gone. `None`
/// when there are no problems.
fn current(chosen: &Chosen, problems: &[Problem]) -> Option<Current> {
    let choice = chosen.choice.as_ref();
    let found = choice.and_then(|choice| choice.row_in(problems));
    let row = found.or(choice.map(|choice| choice.row));
    (!problems.is_empty()).then(|| Current {
        row: row.filter(|row| *row < problems.len()).unwrap_or(0),
        visited: found.is_some(),
    })
}

/// The row of the problem on the line of `caret`: the last one that starts at
/// or before it, or else the first after it. Among those that start together
/// it is `chosen`, or else the most severe.
fn at_caret(
    problems: &[Problem],
    (file, caret): (&Path, TextPoint),
    chosen: Option<usize>,
) -> Option<usize> {
    (problems.iter().enumerate())
        .filter_map(|(row, problem)| {
            let (path, start) = problem.place?;
            (start.line == caret.line && path == file).then_some((row, start.column))
        })
        .min_by_key(|&(row, column)| {
            let after = column > caret.column;
            let distance = column.abs_diff(caret.column);
            (after, distance, Some(row) != chosen)
        })
        .map(|(row, _)| row)
}

/// The file and the caret of the source the user works in.
fn caret(shell: &Shell) -> Option<Place> {
    let session = shell.active_document()?.provider.session()?;
    Some((session.path(), session.cursor()))
}

fn sessions(shell: &Shell) -> impl Iterator<Item = DocumentSession> {
    (shell.documents().iter()).filter_map(|document| document.provider.session())
}

/// The changes that the tool suggests for `problem` and that still fit.
fn fixes(problem: &Problem, shell: &Shell) -> Vec<Fix> {
    let suggested = &problem.details.fixes;
    let open = (problem.place.filter(|_| !suggested.is_empty()))
        .and_then(|(file, _)| sessions(shell).find(|session| session.path() == file));
    open.map_or_else(
        || suggested.clone(),
        |session| session.fixes(problem.details),
    )
}

fn open_files(shell: &Shell) -> Vec<OpenFile> {
    sessions(shell)
        .map(|session| OpenFile {
            path: session.path(),
            analysis: session.analysis_diagnostics(),
            found: session.saved_diagnostics(),
            marked: session.diagnostics(),
        })
        .collect()
}

fn moved(files: &[OpenFile]) -> Moved {
    let known = |problem: &document_session::Diagnostic| Arc::as_ptr(&problem.details);
    (files.iter())
        .flat_map(|file| {
            let marked: HashSet<_> = file.marked.iter().map(known).collect();
            (file.found.iter()).map(move |problem| {
                let edited = !marked.contains(&known(problem));
                (known(problem), (problem.start, edited))
            })
        })
        .collect()
}

/// What Problems lists, and the summary of the check or build whose result it
/// shows.
fn shown<'a>(
    state: &'a State,
    files: &'a [OpenFile],
    shell: &Shell,
) -> (Vec<Problem<'a>>, Option<String>) {
    if state.active.shows_verification(shell, VIEW_PROBLEMS)
        && let Some((summary, source, found)) = state.active.verification.shown_problems()
    {
        let (project, moved) = (state.active.project(), moved(files));
        let found =
            (found.iter()).map(|problem| Problem::reported(problem, source, project, &moved));
        return (ordered(found), Some(summary));
    }
    (listed(state, files), None)
}

/// The problems of the active project's last task and background tools, then
/// those of every open document in tab order.
fn listed<'a>(state: &'a State, files: &'a [OpenFile]) -> Vec<Problem<'a>> {
    let (project, moved) = (state.active.project(), moved(files));
    let own = (state.active.found())
        .map(|(problem, source)| Problem::reported(problem, source, project, &moved));
    let documents = files.iter().flat_map(|file| {
        let project = owner(state, &file.path);
        (file.analysis.iter()).map(move |problem| Problem::analyzed(problem, &file.path, project))
    });
    ordered(own.chain(documents))
}

/// Errors first, then warnings, then notes, keeping the order within each.
/// What several tools say about the same line is listed once, as the first of
/// them reported it. Each words an error in its own way, so its line is enough
/// to know it again. Warnings have their code or their message in common.
fn ordered<'a>(problems: impl Iterator<Item = Problem<'a>>) -> Vec<Problem<'a>> {
    let (mut first, mut seen) = (HashMap::new(), HashSet::new());
    let mut problems: Vec<_> = problems
        .filter(|problem| {
            let code = problem.details.code.as_deref();
            let line = problem.place.map(|(file, point)| (file, point.line));
            let what = match problem.severity {
                Severity::Error => "",
                _ => code.unwrap_or(problem.message),
            };
            let place = (line, what, problem.edited);
            let source = *first.entry(place).or_insert(problem.source);
            source == problem.source && seen.insert((problem.place, problem.message, code))
        })
        .collect();
    problems.sort_by_key(|problem| problem.severity);
    problems
}

impl Session {
    /// What the last task and the background tools found, with the tool's name.
    fn found(&self) -> impl Iterator<Item = (&Diagnostic, &str)> {
        let tool = (self.current.as_ref())
            .and_then(|current| current.provider.as_ref())
            .map_or("", |provider| provider.name());
        let task = self.problems.iter().map(move |problem| (problem, tool));
        let background = (self.background_problems.iter())
            .flat_map(|(source, problems)| problems.iter().map(move |problem| (problem, *source)));
        task.chain(background)
    }

    fn found_mut(&mut self) -> impl Iterator<Item = &mut Diagnostic> {
        let background = (self.background_problems.iter_mut()).flat_map(|(_, problems)| problems);
        self.problems.iter_mut().chain(background)
    }
}

impl ProjectWorkspace {
    /// What the tools of all open projects and the language servers report on these
    /// files, errors first.
    pub fn reported_on(&self, files: &[PathBuf], shell: &Shell) -> Vec<Reported> {
        let state = self.state.borrow();
        let open = open_files(shell);
        let moved = moved(&open);
        let found = (std::iter::once(&state.active).chain(state.others.values()))
            .flat_map(Session::found)
            .map(|(problem, source)| Problem::reported(problem, source, None, &moved));
        let analyzed = open.iter().flat_map(|file| {
            (file.analysis.iter()).map(|problem| Problem::analyzed(problem, &file.path, None))
        });
        let is_on_them = |problem: &Problem| {
            (problem.place).is_some_and(|(file, _)| files.iter().any(|wanted| wanted == file))
        };
        (ordered(found.chain(analyzed).filter(is_on_them)).iter())
            .filter_map(|problem| {
                let (file, point) = problem.place?;
                Some(Reported {
                    file: file.to_owned(),
                    line: point.line,
                    severity: problem.severity,
                    source: problem.source.to_owned(),
                    code: problem.details.code.clone(),
                    message: problem.title().to_owned(),
                })
            })
            .collect()
    }
}

/// The mark in the text for a problem that `source` found, if it has a place.
fn mark(problem: &Diagnostic, source: &str) -> Option<document_session::Diagnostic> {
    let start = problem.location.as_ref()?.point();
    Some(document_session::Diagnostic {
        start,
        end: problem.end.map_or(start, |end| end.max(start)),
        severity: problem.severity,
        message: problem.message.clone(),
        source: source.to_owned(),
        details: Arc::clone(&problem.details),
    })
}

/// The open project with the deepest root around `file`.
fn owner<'a>(state: &'a State, file: &Path) -> Option<&'a Project> {
    std::iter::once(&state.active)
        .chain(state.others.values())
        .filter_map(Session::project)
        .filter(|project| file.starts_with(&project.root))
        .max_by_key(|project| project.root.components().count())
}

/// Registers the ways to a problem: the list, the caret and the keys that go
/// from one to the next.
pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    workspace: &Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    let view = ViewId::literal(VIEW_PROBLEMS);
    cx.view(
        view.clone(),
        "Problems",
        ViewLocation::Bottom,
        30,
        Rc::new(ProblemsView(Rc::clone(workspace))),
    )?;
    let show = CommandId::literal(SHOW);
    cx.command(show.clone(), "Problems", |cx| {
        cx.shell.show_view(ViewId::literal(VIEW_PROBLEMS));
        Ok(())
    })?;
    cx.menu_item(
        MenuId::literal(MENU_VIEW),
        "problems",
        "Problems",
        show,
        None,
        103,
    )?;

    type Run = fn(&ProjectWorkspace, &mut CommandContext<'_>);
    let commands: [(&str, &str, Run, &[&str]); 4] = [
        (
            NEXT,
            "Next Problem",
            |workspace, cx| workspace.step(true, cx),
            &["error", "warning"],
        ),
        (
            PREVIOUS,
            "Previous Problem",
            |workspace, cx| workspace.step(false, cx),
            &["error", "warning"],
        ),
        (
            SHOW_AT_CARET,
            "Show Problem at Caret",
            |workspace, cx| workspace.show_problem_at_caret(cx.shell),
            &["error", "warning", "description", "explain"],
        ),
        (
            COPY,
            "Copy Problem",
            |workspace, cx| workspace.copy_problem(cx.shell),
            &["error", "message"],
        ),
    ];
    for (id, title, run, words) in commands {
        let id = CommandId::literal(id);
        let (runs, checked) = (Rc::clone(workspace), Rc::clone(workspace));
        cx.register_command(
            CommandDefinition::new(id.clone(), title, move |cx| {
                run(&runs, cx);
                Ok(())
            })
            .available_when(move |shell, _, _| checked.has_problems(shell)),
        )?;
        cx.command_keywords(&id, words)?;
    }
    let go = MenuId::literal(MENU_GO);
    for (id, title, command, key, order) in [
        ("next-problem", "Next Problem", NEXT, "ctrl-.", 300),
        (
            "previous-problem",
            "Previous Problem",
            PREVIOUS,
            "ctrl->",
            301,
        ),
        (
            "problem",
            "Show Problem at Caret",
            SHOW_AT_CARET,
            "ctrl-f1",
            302,
        ),
    ] {
        let command = CommandId::literal(command);
        cx.menu_item(go.clone(), id, title, command.clone(), None, order)?;
        cx.key_binding(key, command, None)?;
    }
    for (icon, command, order) in [
        ("arrow-up", PREVIOUS, 0),
        ("arrow-down", NEXT, 1),
        ("copy", COPY, 2),
    ] {
        cx.view_action(view.clone(), icon, CommandId::literal(command), None, order)?;
    }
    let copy = CommandId::literal(COPY);
    cx.context_menu_item(
        MenuContext::ListRow(view),
        "copy",
        "Copy Problem",
        copy,
        None,
        0,
    )?;
    contribute_status(cx, workspace)
}

/// Shows how many problems there are in the status bar, and what is wrong at
/// the caret.
fn contribute_status(
    cx: &mut ActivationContext<'_>,
    workspace: &Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    let projects = Rc::clone(workspace);
    cx.status_indicator(
        "status.problems",
        20,
        Some(StatusAction::Command(CommandId::literal(SHOW))),
        move |shell| {
            let state = projects.state.borrow();
            state.active.current.as_ref()?;
            let files = open_files(shell);
            let problems = listed(&state, &files);
            let count = |severity| {
                let problems = problems.iter();
                problems.filter(|item| item.severity == severity).count()
            };
            let (errors, warnings) = (count(Severity::Error), count(Severity::Warning));
            let mut label = StatusLabel::new(format!(
                "{}, {}",
                counted(errors, "error"),
                counted(warnings, "warning")
            ));
            let part = |severity: Severity, number: usize| {
                let tone = if number == 0 {
                    Tone::Muted
                } else {
                    severity.tone()
                };
                StatusPart::icon(icon(severity), number.to_string(), tone)
            };
            label.parts = vec![
                part(Severity::Error, errors),
                part(Severity::Warning, warnings),
            ];
            Some(label)
        },
    );
    let workspace = Rc::clone(workspace);
    // It stands after the others, which keep their places as it comes and goes.
    cx.status_indicator(
        "status.problem",
        1000,
        Some(StatusAction::Command(CommandId::literal(SHOW_AT_CARET))),
        move |shell| {
            let (file, caret) = caret(shell)?;
            let state = workspace.state.borrow();
            let files = open_files(shell);
            let problems = listed(&state, &files);
            let chosen = current(&state.active.chosen_problem, &problems).map(|it| it.row);
            let problem = problems[at_caret(&problems, (&file, caret), chosen)?];
            let mut label = StatusLabel::new(problem.title());
            label.parts = vec![StatusPart::icon(
                icon(problem.severity),
                problem.title(),
                problem.severity.tone(),
            )];
            label.detail = Some(format!("Read all of what {} reported", problem.source));
            Some(label)
        },
    );
    Ok(())
}

/// The icon that stands for `severity` in the status bar.
fn icon(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "circle-x",
        Severity::Warning => "triangle-alert",
        Severity::Note => "info",
    }
}

impl ProjectWorkspace {
    /// Marks what tools found in the files of open documents. A document that
    /// has the marks already keeps them where its text moved them.
    pub(super) fn mark_problems(&self, shell: &Shell) {
        let state = self.state.borrow();
        let projects = std::iter::once(&state.active).chain(state.others.values());
        let mut found: HashMap<&Path, Vec<_>> = HashMap::new();
        for (problem, source) in projects.flat_map(Session::found) {
            if let Some(place) = &problem.location {
                let problems = found.entry(&place.file).or_default();
                problems.push((problem, source));
            }
        }
        for document in sessions(shell) {
            let problems = found.get(&*document.path()).map_or(&[][..], Vec::as_slice);
            let marks = document.saved_diagnostics();
            let marked = marks.iter().map(|mark| Arc::as_ptr(&mark.details));
            if !marked.eq((problems.iter()).map(|(problem, _)| Arc::as_ptr(&problem.details))) {
                let marks = problems.iter();
                document.set_saved_diagnostics(
                    marks
                        .filter_map(|(problem, source)| mark(problem, source))
                        .collect(),
                );
            }
        }
    }

    /// Keeps the places that the problems of a file have in the text that was
    /// just saved to it.
    pub(super) fn keep_places(&self, path: &Path, shell: &Shell) {
        let marks: HashMap<_, _> = sessions(shell)
            .filter(|document| document.path() == path)
            .flat_map(|document| document.saved_diagnostics().to_vec())
            .map(|mark| (Arc::as_ptr(&mark.details), (mark.start, mark.end)))
            .collect();
        let state = &mut *self.state.borrow_mut();
        let projects = std::iter::once(&mut state.active).chain(state.others.values_mut());
        for problem in projects.flat_map(Session::found_mut) {
            if let Some((start, end)) = marks.get(&Arc::as_ptr(&problem.details))
                && let Some(place) = &mut problem.location
            {
                (place.line, place.column) = (start.line, start.column);
                problem.end = Some(*end);
            }
        }
    }

    /// Chooses the problem in the row that `pick` finds for the list and its
    /// current problem, and shows its place with `go`. A problem without a
    /// place has nothing to show but its text.
    fn show_problem(
        &self,
        shell: &mut Shell,
        go: GoTo,
        pick: impl FnOnce(&[Problem], Current) -> usize,
    ) {
        let files = open_files(shell);
        let choice = {
            let state = self.state.borrow();
            let (problems, _) = shown(&state, &files, shell);
            (current(&state.active.chosen_problem, &problems))
                .map(|current| pick(&problems, current))
                .and_then(|row| Some(Choice::new(problems.get(row)?, row)))
        };
        let Some(choice) = choice else {
            return;
        };
        let place = choice.place.clone();
        self.state.borrow_mut().active.chosen_problem.choice = Some(choice);
        match place {
            Some(place) => self.go_to(place, go, shell),
            None => shell.show_view(ViewId::literal(VIEW_PROBLEMS)),
        }
    }

    fn go_to(&self, (file, point): Place, go: GoTo, shell: &mut Shell) {
        go(shell, &file, point);
        let chosen = &mut self.state.borrow_mut().active.chosen_problem;
        chosen.opened = Some((file, point));
        chosen.fix = None;
    }

    /// Goes to the problem after the current one, or to the one before it,
    /// round the ends of the list.
    fn step(&self, forward: bool, cx: &mut CommandContext<'_>) {
        self.show_problem(cx.shell, look_at_source, |problems, current| {
            let count = problems.len();
            match (forward, current.visited) {
                (true, true) => (current.row + 1) % count,
                (true, false) => current.row,
                (false, _) => (current.row + count - 1) % count,
            }
        });
        cx.shell.request_focus(FocusTarget::DocumentEditor);
    }

    /// Keeps the chosen problem with the list and the caret after each change.
    /// Moving the caret to a line with a problem chooses that one. Typing moves
    /// the caret too, but then the text about the chosen problem is still being
    /// read.
    pub(super) fn follow_problems(&self, shell: &mut Shell) {
        let now = shell.active_document().and_then(|document| {
            let session = document.provider.session()?;
            Some((document.id, session.revision(), session.cursor()))
        });
        let (moved, fix) = {
            let chosen = &mut self.state.borrow_mut().active.chosen_problem;
            let before = std::mem::replace(&mut chosen.caret, now);
            let typed = matches!((before, now), (Some(before), Some(now))
                if before.0 == now.0 && before.1 != now.1);
            if chosen.opened.is_some() && chosen.opened == caret(shell) {
                // An editor undoes a change only in a text that it has shown.
                let shows = now.is_some_and(|(id, _, at)| shell.cursor(id) == Some(at));
                let fix = chosen.fix.take_if(|_| shows);
                chosen.opened.take_if(|_| chosen.fix.is_none());
                (false, fix)
            } else {
                (before.is_some() && before != now && !typed, None)
            }
        };
        self.choose_problem(moved, shell);
        if let Some(title) = fix {
            self.apply_fix(&title, shell);
        }
    }

    /// Makes the change `title` that the tool suggests for the current problem.
    /// Its file is in front.
    fn apply_fix(&self, title: &str, shell: &mut Shell) {
        let fixes = self.current_fixes(shell);
        let session = shell.active_document().and_then(|it| it.provider.session());
        let made = match (fixes.iter().find(|fix| fix.title == title), session) {
            (Some(fix), Some(session)) => session.apply_fix(fix),
            _ => Err("The code changed since the tool read it".into()),
        };
        match made {
            Ok(()) => shell.set_status(format!("Applied: {title}")),
            Err(reason) => shell.report_failure(format!("Not applied: {title}. {reason}")),
        }
    }

    fn current_fixes(&self, shell: &Shell) -> Vec<Fix> {
        let files = open_files(shell);
        let state = self.state.borrow();
        let (problems, _) = shown(&state, &files, shell);
        current(&state.active.chosen_problem, &problems)
            .map_or_else(Vec::new, |current| fixes(&problems[current.row], shell))
    }

    /// Chooses the problem on the line of the caret, if there is one and it is
    /// asked for. Otherwise remembers where the chosen one is now.
    fn choose_problem(&self, at_the_caret: bool, shell: &Shell) {
        let files = open_files(shell);
        let choice = {
            let state = self.state.borrow();
            let (problems, _) = shown(&state, &files, shell);
            let current = current(&state.active.chosen_problem, &problems);
            let here = at_the_caret.then(|| caret(shell)).flatten();
            let here = here.and_then(|(file, point)| {
                at_caret(
                    &problems,
                    (&file, point),
                    current.map(|current| current.row),
                )
            });
            let known = current.filter(|current| current.visited);
            (here.or(known.map(|current| current.row))).map(|row| Choice::new(&problems[row], row))
        };
        if choice.is_some() {
            self.state.borrow_mut().active.chosen_problem.choice = choice;
        }
    }

    /// Shows everything about the problem on the line of the caret, or about
    /// the current one when there is none.
    fn show_problem_at_caret(&self, shell: &mut Shell) {
        shell.show_view(ViewId::literal(VIEW_PROBLEMS));
        self.choose_problem(true, shell);
    }

    /// Puts what the tool printed about the current problem on the clipboard.
    fn copy_problem(&self, shell: &mut Shell) {
        let files = open_files(shell);
        let report = {
            let state = self.state.borrow();
            let (problems, _) = shown(&state, &files, shell);
            current(&state.active.chosen_problem, &problems)
                .map(|current| report(&problems[current.row]))
        };
        if let Some(report) = report {
            let lines: Vec<_> = report.iter().map(|line| line.text.as_str()).collect();
            shell.ask_desktop(DesktopRequest::Copy(lines.join("\n")));
        }
    }

    fn has_problems(&self, shell: &Shell) -> Result<(), String> {
        let state = self.state.borrow();
        let files = open_files(shell);
        let is_empty = shown(&state, &files, shell).0.is_empty();
        if is_empty {
            Err("There are no problems".into())
        } else {
            Ok(())
        }
    }

    /// Does what a link in the text about the current problem is for: makes a
    /// change that its tool suggests, or opens a place that it named or a page
    /// in the browser.
    fn follow_link(&self, link: &str, shell: &mut Shell) {
        if let Some(number) = link.strip_prefix(FIX_LINK) {
            let fix = (number.parse().ok())
                .and_then(|it: usize| self.current_fixes(shell).get(it).cloned());
            if let Some(fix) = fix {
                self.show_problem(shell, open_source, |_, current| current.row);
                self.state.borrow_mut().active.chosen_problem.fix = Some(fix.title);
                shell.request_focus(FocusTarget::DocumentEditor);
            }
            return;
        }
        let Some(number) = link.strip_prefix(PLACE_LINK) else {
            if link.starts_with("https://") || link.starts_with("http://") {
                shell.ask_desktop(DesktopRequest::Browse(link.to_owned()));
            }
            return;
        };
        let files = open_files(shell);
        let place = {
            let state = self.state.borrow();
            let (problems, _) = shown(&state, &files, shell);
            (current(&state.active.chosen_problem, &problems))
                .zip(number.parse::<usize>().ok())
                .and_then(|(current, number)| {
                    let remarks = &problems[current.row].details.related;
                    let (file, point) = remarks.get(number)?.place.clone()?;
                    Some((file.into(), point))
                })
        };
        if let Some(place) = place {
            self.go_to(place, open_source, shell);
            shell.request_focus(FocusTarget::DocumentEditor);
        }
    }
}

struct ProblemsView(Rc<ProjectWorkspace>);

impl ViewProvider for ProblemsView {
    fn content(&self, shell: &Shell) -> ViewContent {
        let state = self.0.state.borrow();
        let files = open_files(shell);
        let (problems, summary) = shown(&state, &files, shell);
        let row = current(&state.active.chosen_problem, &problems).map(|current| current.row);
        let text = row.map(|row| {
            let problem = &problems[row];
            MarkdownModel {
                report: report(problem).into(),
                text: remarks(problem, &fixes(problem, shell)).into(),
                ..MarkdownModel::default()
            }
        });
        let table = TableModel {
            columns: vec![
                TableColumn::new("Message", None),
                TableColumn::new("Location", Some(170.)).keeping_end(),
                TableColumn::new("Source", Some(95.)),
            ],
            rows: Rc::new(rows(&problems, state.active.project())),
            selected: row,
            filter: None,
            summary: match summary {
                Some(summary) => summary,
                None if problems.is_empty() => "No problems.".into(),
                None => String::new(),
            },
        };
        ViewContent::TableText(table, text.unwrap_or_default())
    }

    /// Choosing a row shows its place and keeps the keyboard in the list.
    /// Opening the row goes on in the editor.
    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::RowSelect(row) => {
                self.0.show_problem(cx.shell, look_at_source, |_, _| row);
            }
            ViewEvent::RowActivate(row) => {
                self.0.show_problem(cx.shell, open_source, |_, _| row);
                cx.shell.request_focus(FocusTarget::DocumentEditor);
            }
            ViewEvent::OpenLink(link) => self.0.follow_link(&link, cx.shell),
            _ => {}
        }
        Ok(())
    }
}

fn rows(problems: &[Problem], project: Option<&Project>) -> Vec<TableRow> {
    let root = project.map(|project| project.root.as_path());
    (problems.iter())
        .map(|problem| TableRow {
            kind: Some(RowKind::Problem(problem.severity)),
            tone: if problem.edited {
                Tone::Muted
            } else {
                Tone::Normal
            },
            cells: vec![
                problem.title().to_owned(),
                (problem.place).map_or_else(String::new, |place| written(root, place)),
                problem.source.to_owned(),
            ],
        })
        .collect()
}

/// A place in words, with its file relative to `root` if it is inside it.
fn written(root: Option<&Path>, (file, point): (&Path, TextPoint)) -> String {
    let file = root
        .and_then(|root| file.strip_prefix(root).ok())
        .unwrap_or(file);
    format!("{}:{point}", file.display())
}

/// What the tool printed about `problem`. What a language server reports in
/// parts is written the way a compiler prints it.
fn report(problem: &Problem) -> Vec<TextLine> {
    let details = problem.details;
    if !details.rendered.is_empty() {
        return details.rendered.clone();
    }
    // The numbers are the codes of a terminal for bold text and for colours.
    let place = |place| format!("\n  \x1b[34m-->\x1b[0m {}", written(problem.root(), place));
    let color = match problem.severity {
        Severity::Error => 31,
        Severity::Warning => 33,
        _ => 32,
    };
    let mut report = format!("\x1b[1;{color}m{}", problem.severity.label());
    if let Some(code) = &details.code {
        report.push_str(&format!("[{code}]"));
    }
    report.push_str(&format!("\x1b[0;1m: {}\x1b[0m", problem.message));
    report.extend(problem.place.map(place));
    for remark in &details.related {
        let kind = if remark.kind.is_empty() {
            "note"
        } else {
            &remark.kind
        };
        report.push_str(&format!("\n\x1b[1;32m{kind}\x1b[0m: {}", remark.message));
        report.extend((remark.place.as_ref()).map(|(file, point)| place((file, *point))));
    }
    TextLine::styled(&report)
}

/// What stands below the report as formatted text: links that make the changes
/// `fixes`, links to the other places it names and what is known about the kind
/// of problem.
fn remarks(problem: &Problem, fixes: &[Fix]) -> String {
    let details = problem.details;
    let line = |(file, point): (&Path, TextPoint)| (file.to_owned(), point.line);
    let mut named: HashSet<_> = problem.place.map(line).into_iter().collect();
    let mut text = String::new();
    for (number, fix) in fixes.iter().enumerate() {
        let title = markdown_text(&fix.title);
        text.push_str(&format!("- [Apply]({FIX_LINK}{number}) {title}\n"));
    }
    if problem.edited {
        text.push_str("_This code was edited. The next build or check tells if that helped._\n\n");
    }
    for (number, remark) in details.related.iter().enumerate() {
        if let Some((file, point)) = &remark.place
            && named.insert(line((file, *point)))
        {
            let place = written(problem.root(), (file, *point));
            let message = remark.message.lines().next().unwrap_or_default();
            text.push_str(&format!(
                "- [{}]({PLACE_LINK}{number}) {}\n",
                markdown_text(&place),
                markdown_text(message)
            ));
        }
    }
    let about = match &details.code {
        Some(code) => format!("About {}", markdown_text(code)),
        None => "More about this".to_owned(),
    };
    if let Some(link) = &details.link {
        text.push_str(&format!("\n[{about}]({link})\n"));
    }
    if let Some(explanation) = &details.explanation {
        text.push_str(&format!("\n**{about}**\n\n{explanation}\n"));
    }
    text
}
