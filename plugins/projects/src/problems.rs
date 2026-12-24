//! The Problems view and the details of the problem selected in it.
//!
//! Problems lists errors first, then warnings, then notes, each in the order
//! the tools reported them. The selection is kept by what identifies the
//! problem rather than by its row, so a refresh that reorders, adds or
//! removes rows never moves it to another problem. Problem Details looks the
//! selection up only in the list Problems applies, and while that list does
//! not hold it, nothing is selected and Problem Details is empty.

use retrowork_platform::{StatusAction, StatusLabel, StatusPart, core::MENU_VIEW};

use super::*;

/// A row of Problems: a diagnostic, who reported it and its project.
#[derive(Clone)]
struct Problem {
    diagnostic: Diagnostic,
    source: String,
    /// The name and root of the project that ran the task or owns the file.
    project: Option<(String, PathBuf)>,
}

/// What identifies a problem in a refreshed list: its project, who reported
/// it and everything it reported. Identical problems share it; the first of
/// them stands for all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProblemKey {
    project: Option<PathBuf>,
    source: String,
    diagnostic: Diagnostic,
}

impl Problem {
    fn key(&self) -> ProblemKey {
        ProblemKey {
            project: self.project.as_ref().map(|(_, root)| root.clone()),
            source: self.source.clone(),
            diagnostic: self.diagnostic.clone(),
        }
    }

    /// `file` relative to the problem's project, if it is inside it.
    fn path<'a>(&self, file: &'a Path) -> std::path::Display<'a> {
        let root = self.project.as_ref().map(|(_, root)| root.as_path());
        root.and_then(|root| file.strip_prefix(root).ok())
            .unwrap_or(file)
            .display()
    }
}

/// The rows of Problems and, while `view` shows the result of a check or
/// build, that result's summary. `view` is Problems, or Problem Details
/// opened from Problems.
fn shown(state: &State, shell: &Shell, view: &str) -> (Vec<Problem>, Option<String>) {
    if state.active.shows_verification(shell, view)
        && let Some((summary, rows)) = result_rows(state)
    {
        return (rows, Some(summary));
    }
    (ordinary_rows(state, shell), None)
}

/// The problems of the check or build result the active project shows.
fn result_rows(state: &State) -> Option<(String, Vec<Problem>)> {
    let (summary, source, diagnostics) = state.active.verification.shown_problems()?;
    let project = active_project(state);
    let rows = (diagnostics.iter()).map(|diagnostic| Problem {
        diagnostic: diagnostic.clone(),
        source: source.to_owned(),
        project: project.clone(),
    });
    Some((summary, sorted(rows)))
}

/// The diagnostics of the active project's last task and background tools,
/// then those of every open document in tab order.
fn ordinary_rows(state: &State, shell: &Shell) -> Vec<Problem> {
    let session = &state.active;
    let project = active_project(state);
    let tool = match &session.current {
        Some(ProjectSession {
            provider: Some(provider),
            ..
        }) => provider.name(),
        _ => "",
    };
    let task = (session.problems.iter()).map(|diagnostic| (diagnostic.clone(), tool.to_owned()));
    let background = (session.background_problems.iter()).flat_map(|(source, diagnostics)| {
        (diagnostics.iter()).map(|diagnostic| (diagnostic.clone(), (*source).to_owned()))
    });
    let own = (task.chain(background)).map(|(diagnostic, source)| Problem {
        diagnostic,
        source,
        project: project.clone(),
    });
    let documents = (shell.documents().iter())
        .filter_map(|document| document.provider.session())
        .flat_map(|document| {
            let file = document.path();
            let project = owner(state, &file);
            (document.analysis_diagnostics().iter())
                .map(|diagnostic| Problem {
                    diagnostic: Diagnostic {
                        severity: diagnostic.severity,
                        message: diagnostic.message.clone(),
                        location: Some(Location {
                            file: file.clone(),
                            line: diagnostic.start.line,
                            column: diagnostic.start.column,
                        }),
                        details: Arc::clone(&diagnostic.details),
                    },
                    source: diagnostic.source.clone(),
                    project: project.clone(),
                })
                .collect::<Vec<_>>()
        });
    sorted(own.chain(documents))
}

/// How many errors and warnings there are in the active project's last task,
/// its background tools and the open documents.
fn count(state: &State, shell: &Shell) -> [usize; 2] {
    let session = &state.active;
    let background = (session.background_problems.iter()).flat_map(|(_, problems)| problems);
    let own = (session.problems.iter().chain(background)).map(|problem| problem.severity);
    let documents = (shell.documents().iter())
        .filter_map(|document| document.provider.session())
        .flat_map(|document| {
            let problems = document.analysis_diagnostics();
            (0..problems.len()).map(move |index| problems[index].severity)
        });
    let mut counts = [0; 2];
    for severity in own.chain(documents) {
        match severity {
            Severity::Error => counts[0] += 1,
            Severity::Warning => counts[1] += 1,
            Severity::Note => {}
        }
    }
    counts
}

/// Shows how many problems there are in the status bar. A click opens
/// Problems.
pub(super) fn contribute_status(
    cx: &mut ActivationContext<'_>,
    workspace: &Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    let command = CommandId::literal("projects.show-problems");
    cx.command(command.clone(), "Problems", |cx| {
        cx.shell.show_view(ViewId::literal(VIEW_PROBLEMS));
        Ok(())
    })?;
    cx.menu_item(
        MenuId::literal(MENU_VIEW),
        "problems",
        "Problems",
        command.clone(),
        None,
        890,
    )?;
    let workspace = Rc::clone(workspace);
    cx.status_indicator(
        "status.problems",
        20,
        Some(StatusAction::Command(command)),
        move |shell| {
            let state = workspace.state.borrow();
            state.active.current.as_ref()?;
            let [errors, warnings] = count(&state, shell);
            let many = |number: usize, what: &str| {
                format!("{number} {what}{}", if number == 1 { "" } else { "s" })
            };
            let mut label = StatusLabel::new(format!(
                "{}, {}",
                many(errors, "error"),
                many(warnings, "warning")
            ));
            let part = |icon, number: usize, tone| {
                let tone = if number == 0 { Tone::Muted } else { tone };
                StatusPart::icon(icon, number.to_string(), tone)
            };
            label.parts = vec![
                part("circle-x", errors, Tone::Error),
                part("triangle-alert", warnings, Tone::Warning),
            ];
            Some(label)
        },
    );
    Ok(())
}

/// Errors first, then warnings, then notes, keeping the order within each.
fn sorted(problems: impl Iterator<Item = Problem>) -> Vec<Problem> {
    let mut problems: Vec<_> = problems.collect();
    problems.sort_by_key(|problem| problem.diagnostic.severity);
    problems
}

fn active_project(state: &State) -> Option<(String, PathBuf)> {
    let project = &state.active.current.as_ref()?.project;
    Some((project.name.clone(), project.root.clone()))
}

/// The open project with the deepest root around `file`.
fn owner(state: &State, file: &Path) -> Option<(String, PathBuf)> {
    std::iter::once(&state.active)
        .chain(state.others.values())
        .filter_map(|session| Some(&session.current.as_ref()?.project))
        .filter(|project| file.starts_with(&project.root))
        .max_by_key(|project| project.root.components().count())
        .map(|project| (project.name.clone(), project.root.clone()))
}

pub(super) struct ProblemsView(pub(super) Rc<ProjectWorkspace>);

impl ProblemsView {
    fn location_text(root: &Path, location: &Location) -> String {
        let file = location.file.strip_prefix(root).unwrap_or(&location.file);
        format!("{}:{}:{}", file.display(), location.line, location.column)
    }
}

impl ViewProvider for ProblemsView {
    fn content(&self, shell: &Shell) -> ViewContent {
        let state = self.0.state.borrow();
        let root = match &state.active.current {
            Some(ProjectSession { project, .. }) => project.root.clone(),
            _ => PathBuf::new(),
        };
        let (problems, summary) = shown(&state, shell, VIEW_PROBLEMS);
        let selected = (state.active.selected_problem.as_ref())
            .and_then(|key| problems.iter().position(|problem| problem.key() == *key));
        let summary = summary.unwrap_or_else(|| {
            let empty = if problems.is_empty() {
                "No problems."
            } else {
                ""
            };
            empty.to_owned()
        });
        ViewContent::ComponentTable(problem_table(problems, &root, selected, summary))
    }

    /// Selecting a row opens its place; opening it shows Problem Details.
    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (row, details) = match event {
            ViewEvent::RowSelect(row) => (row, false),
            ViewEvent::RowActivate(row) => (row, true),
            _ => return Ok(()),
        };
        let mut state = self.0.state.borrow_mut();
        let (problems, result) = shown(&state, cx.shell, VIEW_PROBLEMS);
        let Some(problem) = problems.into_iter().nth(row) else {
            return Ok(());
        };
        state.active.selected_problem = Some(problem.key());
        // The details keep to a shown result when they take the place of Problems.
        let context = result.map(|_| state.active.result_context());
        drop(state);
        let view = ViewId::literal(VIEW_PROBLEM_DETAILS);
        if details && let Some(context) = context {
            cx.shell.show_view_with_context(view, context);
        } else if details {
            cx.shell.show_view(view);
        } else if let Some(location) = problem.diagnostic.location {
            let point = TextPoint::new(location.line, location.column);
            retrowork_editor::open_source(cx.shell, &location.file, point);
        }
        Ok(())
    }
}

fn problem_table(
    problems: Vec<Problem>,
    root: &Path,
    selected: Option<usize>,
    summary: String,
) -> TableModel {
    let rows = problems
        .into_iter()
        .map(
            |Problem {
                 diagnostic, source, ..
             }| TableRow {
                kind: None,
                tone: diagnostic.severity.tone(),
                cells: vec![
                    diagnostic.severity.label().to_owned(),
                    diagnostic.message,
                    diagnostic
                        .location
                        .as_ref()
                        .map(|location| ProblemsView::location_text(root, location))
                        .unwrap_or_default(),
                    source,
                ],
            },
        )
        .collect();
    let column = |title: &str, width: Option<f32>| TableColumn {
        title: title.into(),
        width,
    };
    TableModel {
        columns: vec![
            column("Severity", Some(80.)),
            column("Message", None),
            column("Location", Some(260.)),
            column("Source", Some(110.)),
        ],
        rows: Rc::new(rows),
        selected,
        filter: None,
        summary,
    }
}

/// Everything the tool reported about the problem selected in Problems.
pub(super) struct ProblemDetailsView(pub(super) Rc<ProjectWorkspace>);

impl ProblemDetailsView {
    /// The selected problem, if the list Problems applies still holds it:
    /// the list Problems shows while it is in front, otherwise the list these
    /// details were opened from.
    fn selected(&self, shell: &Shell) -> Option<Problem> {
        let state = self.0.state.borrow();
        let key = state.active.selected_problem.as_ref()?;
        let view = if shell.is_view_shown(VIEW_PROBLEMS) {
            VIEW_PROBLEMS
        } else {
            VIEW_PROBLEM_DETAILS
        };
        (shown(&state, shell, view).0.into_iter()).find(|problem| problem.key() == *key)
    }
}

impl ViewProvider for ProblemDetailsView {
    fn content(&self, shell: &Shell) -> ViewContent {
        ViewContent::Tree(TreeModel {
            roots: self
                .selected(shell)
                .map(|problem| details(&problem))
                .unwrap_or_default(),
            empty_hint: "Select a problem in Problems to see everything its tool reported.".into(),
            ..TreeModel::default()
        })
    }

    /// A click on a row with a place opens that place.
    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let ViewEvent::TreeSelect(node) | ViewEvent::TreeActivate(node) = event
            && let Some(problem) = self.selected(cx.shell)
            && let Some((file, point)) = place(&problem, &node)
        {
            retrowork_editor::open_source(cx.shell, &file, point);
        }
        Ok(())
    }
}

/// The rows of Problem Details: the message, where it comes from, the code,
/// every remark, then the tool's own text and its explanation of the code,
/// line for line.
fn details(problem: &Problem) -> Vec<TreeNode> {
    let Problem {
        diagnostic,
        source,
        project,
    } = problem;
    let row = |id: &str, label: String, kind: Option<RowKind>| TreeNode {
        kind,
        ..TreeNode::leaf(id, label)
    };
    let message = format!("{}: {}", diagnostic.severity.label(), diagnostic.message);
    let mut rows = vec![row("message", message, Some(RowKind::Message))];
    if let Some((name, root)) = project {
        let label = format!("Project: {name} ({})", root.display());
        rows.push(row("project", label, Some(RowKind::Message)));
    }
    rows.push(row("source", format!("Source: {source}"), None));
    if let Some(location) = &diagnostic.location {
        let place = format!(
            "{}:{}:{}",
            problem.path(&location.file),
            location.line,
            location.column
        );
        rows.push(row(
            "location",
            format!("Location: {place}"),
            Some(RowKind::File),
        ));
    }
    let details = &diagnostic.details;
    if let Some(code) = &details.code {
        rows.push(row("code", format!("Code: {code}"), None));
    }
    if let Some(link) = &details.link {
        rows.push(row(
            "link",
            format!("Explanation: {link}"),
            Some(RowKind::Message),
        ));
    }
    for (index, remark) in details.related.iter().enumerate() {
        let mut label = String::new();
        if let Some((file, point)) = &remark.place {
            label.push_str(&format!("{}:{point}: ", problem.path(file)));
        }
        if !remark.kind.is_empty() {
            label.push_str(&format!("{}: ", remark.kind));
        }
        label.push_str(&remark.message);
        rows.push(row(
            &format!("related.{index}"),
            label,
            Some(RowKind::Message),
        ));
    }
    // The tool's own text, line for line, below a title row.
    let text = |id: &str, title: String, text: &str| {
        let lines = text.lines().enumerate();
        TreeNode {
            children: (lines.map(|(index, line)| {
                let id = format!("{id}.{index}");
                row(&id, line.to_owned(), Some(RowKind::Output))
            }))
            .collect(),
            expanded: true,
            ..row(id, title, None)
        }
    };
    if let Some(rendered) = &details.rendered {
        rows.push(text("rendered", format!("Output of {source}:"), rendered));
    }
    if let Some(explanation) = &details.explanation {
        let title = match &details.code {
            Some(code) => format!("Explanation of {code}:"),
            None => "Explanation:".to_owned(),
        };
        rows.push(text("explanation", title, explanation));
    }
    rows
}

/// The place a row of [`details`] stands for, if it has one.
fn place(problem: &Problem, node: &str) -> Option<(PathBuf, TextPoint)> {
    if node == "location" {
        let location = problem.diagnostic.location.as_ref()?;
        let point = TextPoint::new(location.line, location.column);
        return Some((location.file.clone(), point));
    }
    let index: usize = node.strip_prefix("related.")?.parse().ok()?;
    problem.diagnostic.details.related.get(index)?.place.clone()
}
