//! Presents coverage supplied by a build tool. Its marks stay with the lines
//! that were measured while the source is edited.

use std::{ops::Range, time::SystemTime};

use retrowork_editor::MENU_GO;
use retrowork_host::files::Files;
use retrowork_platform::{DocumentId, GutterMark, GutterShape, review::MeasuredLines};
use serde::{Deserialize, Serialize};

use super::{git::Git, *};

pub(super) const VIEW: &str = "projects.coverage";
/// Goes to the next lines that no test runs.
pub(crate) const NEXT_UNCOVERED: &str = "projects.next-uncovered-line";
/// Why a review cannot go to an uncovered line.
pub(crate) const NOT_MEASURED: &str = "Run Test Changes with Coverage first";

/// Line counts reported by the coverage tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageCounts {
    /// Number of measured lines.
    pub count: u64,
    /// Number of measured lines executed by the tests.
    pub covered: u64,
}

/// A source file from a successful coverage export.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoverageFile {
    /// Canonical source path.
    pub path: PathBuf,
    /// Measured lines sorted by one-based line number. True means covered.
    pub lines: Vec<(usize, bool)>,
    /// The tool's file summary, which can count overlapping locations.
    pub counts: CoverageCounts,
}

/// The data the coverage tool finished writing.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoverageReport {
    /// Feature options used for the run.
    pub features: String,
    /// Source files reported by the tool.
    pub files: Vec<CoverageFile>,
    /// The tool's totals for the entire export.
    pub totals: CoverageCounts,
}

/// Reads a private report beside the files. Removes it afterwards, also unread.
pub type CoverageRead = Box<dyn FnOnce(&Files) -> Result<CoverageReport, String> + Send>;

/// The measured lines of the files whose measured text is known.
type MeasuredFiles = BTreeMap<PathBuf, Arc<MeasuredLines>>;

/// A report together with the texts that were measured.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Measured {
    report: CoverageReport,
    files: MeasuredFiles,
}

impl Measured {
    /// Reads the texts that belong to `report`. The tools read the sources
    /// after `started`. Nobody knows which text they saw of a file that was
    /// written since then, so its lines are left out.
    pub(super) fn read(files: &Files, report: CoverageReport, started: SystemTime) -> Self {
        let files = (report.files.iter())
            .filter(|file| !file.lines.is_empty())
            .filter_map(|file| {
                let text = files.read_to_string(&file.path).ok()?;
                let written = SystemTime::from(files.metadata(&file.path).ok()?.modified);
                let lines = (file.lines.iter())
                    .filter_map(|(line, covered)| Some((line.checked_sub(1)?, *covered)))
                    .collect();
                let text = text.into();
                (written <= started)
                    .then(|| (file.path.clone(), Arc::new(MeasuredLines { text, lines })))
            })
            .collect();
        Self { report, files }
    }
}

/// What is known of the tests that run the files of a folder.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Coverage {
    /// Whether the project there has a command that runs its tests.
    pub(crate) has_tests: bool,
    /// Whether it can measure which lines they run.
    pub(crate) has_coverage: bool,
    /// The last report of each open project, first that of the active one.
    reports: Vec<Rc<MeasuredFiles>>,
}

impl Coverage {
    /// The measured lines of `file`.
    pub(crate) fn of(&self, file: &Path) -> Option<&Arc<MeasuredLines>> {
        self.reports.iter().find_map(|report| report.get(file))
    }
}

pub(super) struct Measuring {
    scope: String,
    changed: BTreeSet<PathBuf>,
}

impl Measuring {
    pub(super) fn new(scope: String) -> Self {
        Self {
            scope,
            changed: BTreeSet::new(),
        }
    }

    pub(super) fn complete(self, generation: u64, measured: Measured, root: &Path) -> Completed {
        let Measured { report, files } = measured;
        let measured_at = chrono::DateTime::<chrono::Utc>::from(SystemTime::now());
        let CoverageCounts {
            covered: covered_total,
            count: measured_total,
        } = report.totals;
        let rows = report
            .files
            .iter()
            .map(|file| {
                let CoverageCounts {
                    covered,
                    count: measured,
                } = file.counts;
                let mut row = TableRow {
                    kind: None,
                    cells: vec![
                        file.path
                            .strip_prefix(root)
                            .unwrap_or(&file.path)
                            .display()
                            .to_string(),
                        ratio(covered, measured),
                        format!("{covered} / {measured}"),
                        String::new(),
                    ],
                    tone: Tone::Normal,
                };
                let known = file.lines.is_empty() || files.contains_key(&file.path);
                if !known || self.changed.contains(&file.path) {
                    stale_row(&mut row);
                }
                row
            })
            .collect();
        Completed {
            generation,
            summary: format!(
                "{} · Features: {} · {} UTC · Last completed: {} ({covered_total} / {measured_total} lines) · Hover a mark for line coverage · No mark: not measured",
                self.scope,
                report.features,
                measured_at.format("%Y-%m-%d %H:%M:%S"),
                ratio(covered_total, measured_total),
            ),
            paths: report.files.into_iter().map(|file| file.path).collect(),
            files: Rc::new(files),
            rows: Rc::new(rows),
            selected: None,
        }
    }
}

pub(super) struct Completed {
    generation: u64,
    summary: String,
    /// The reported files in order, one for each row.
    paths: Vec<PathBuf>,
    files: Rc<MeasuredFiles>,
    rows: Rc<Vec<TableRow>>,
    selected: Option<usize>,
}

impl Completed {
    /// Notes that the numbers of a file are not about the text it has now.
    fn mark_stale(&mut self, path: &Path) {
        if let Ok(index) = (self.paths).binary_search_by(|reported| reported.as_path().cmp(path))
            && self.rows[index].cells[3].is_empty()
        {
            stale_row(&mut Rc::make_mut(&mut self.rows)[index]);
        }
    }
}

fn stale_row(row: &mut TableRow) {
    row.cells[3] = "Stale".into();
    row.tone = Tone::Warning;
}

#[derive(Default)]
pub(super) struct Editor {
    revisions: BTreeMap<DocumentId, (PathBuf, u64)>,
    shown: Option<(DocumentId, u64, u64)>,
}

impl ProjectWorkspace {
    /// What is known of the tests that run the files below `root`.
    pub(crate) fn coverage_in(&self, root: &Path) -> Coverage {
        let state = self.state.borrow();
        let measured = |session: &Session| Some(Rc::clone(&session.coverage.as_ref()?.files));
        let offers = |action| {
            let session = state.session_near(root);
            session.is_some_and(|session| {
                Self::supported_in(session, &action, &Scope::Project).is_ok()
            })
        };
        Coverage {
            has_tests: offers(ActionId::TEST),
            has_coverage: offers(ActionId::COVERAGE),
            reports: std::iter::once(&state.active)
                .chain(state.others.values())
                .filter_map(measured)
                .collect(),
        }
    }

    /// Reconciles editor revisions before rendering. The report shows a file
    /// as stale after any edit, even if that is undone, saved or closed. The
    /// marks of the active file stay with the lines that did not change.
    pub(super) fn update_coverage(&self, cx: &mut CommandContext<'_>) {
        let mut state = self.state.borrow_mut();
        let mut editor = self.coverage_editor.borrow_mut();
        if !std::iter::once(&state.active)
            .chain(state.others.values())
            .any(|session| session.coverage.is_some() || session.measuring.is_some())
        {
            editor.remove_marks(cx);
            editor.revisions.clear();
            return;
        }
        let mut revisions = BTreeMap::new();
        for tab in cx.shell.documents() {
            let (Some(path), Some(source)) = (tab.backing_file(), tab.provider.session()) else {
                continue;
            };
            let revision = source.revision();
            if editor.revisions.get(&tab.id).map_or_else(
                || source.status().dirty,
                |(old_path, old_revision)| old_revision != &revision || old_path != path,
            ) {
                let State { active, others, .. } = &mut *state;
                for session in std::iter::once(active).chain(others.values_mut()) {
                    if let Some(coverage) = &mut session.coverage {
                        coverage.mark_stale(path);
                    }
                    if let Some(measuring) = &mut session.measuring {
                        measuring.changed.insert(path.to_owned());
                    }
                }
            }
            revisions.insert(tab.id, (path.to_owned(), revision));
        }
        editor.revisions = revisions;
        let visible = cx.shell.active_document().and_then(|tab| {
            let (path, revision) = editor.revisions.get(&tab.id)?;
            let coverage = state.active.coverage.as_ref()?;
            let lines = coverage.files.get(path)?;
            let key = (tab.id, *revision, coverage.generation);
            Some((key, lines, tab.provider.session()?))
        });
        let next = visible.as_ref().map(|(key, ..)| *key);
        if next == editor.shown {
            return;
        }
        let marks = visible.map(|((id, revision, _), lines, session)| {
            let runs = lines.in_text(&session.text().to_string());
            (
                id,
                revision,
                runs.into_iter().flat_map(line_marks).collect(),
            )
        });
        editor.remove_marks(cx);
        if let Some((id, revision, marks)) = marks
            && cx.set_gutter_snapshot(id, revision, marks).is_ok()
        {
            editor.shown = next;
        }
    }

    /// The place in the active file where the next lines start that no test
    /// runs, or the ones before the caret.
    fn uncovered(&self, shell: &Shell, forward: bool) -> Result<(PathBuf, usize), String> {
        let (tab, path, session) = (shell.active_document())
            .and_then(|tab| Some((tab, tab.backing_file()?, tab.provider.session()?)))
            .ok_or("Open a measured source file")?;
        let state = self.state.borrow();
        let report = state.active.coverage.as_ref();
        let report = report.ok_or("Run Test with Coverage first")?;
        let lines = report.files.get(path);
        let lines = lines.ok_or("This file has no current coverage")?;
        let current = shell.cursor(tab.id).unwrap_or_default().line;
        let runs = lines.in_text(&session.text().to_string());
        let starts = (runs.iter().filter(|(_, covered)| !covered)).map(|(run, _)| run.start + 1);
        let line = neighbor(starts, |line| line.cmp(&current), forward);
        let line = line.ok_or("This file has no uncovered lines")?;
        Ok((path.to_owned(), line))
    }
}

/// The place after the user, or the one before, out of `places` in order. From
/// the last one it goes on with the first. `side` tells where a place is.
pub(crate) fn neighbor<T>(
    places: impl DoubleEndedIterator<Item = T> + Clone,
    side: impl Fn(&T) -> std::cmp::Ordering,
    forward: bool,
) -> Option<T> {
    let (mut all, mut others) = (places.clone(), places);
    if forward {
        others
            .find(|place| side(place).is_gt())
            .or_else(|| all.next())
    } else {
        (others.rfind(|place| side(place).is_lt())).or_else(|| all.next_back())
    }
}

/// The marks of a run of lines that the tests ran or did not run.
fn line_marks((run, covered): (Range<usize>, bool)) -> impl Iterator<Item = (GutterMark, Tone)> {
    let (kind, description, tone) = if covered {
        ("covered", "Covered", Tone::Success)
    } else {
        ("uncovered", "Uncovered", Tone::Error)
    };
    run.map(move |line| {
        let mark = GutterMark {
            line: line + 1,
            kind: kind.into(),
            description: description.into(),
            shape: GutterShape::Shade,
        };
        (mark, tone)
    })
}

impl Editor {
    fn remove_marks(&mut self, cx: &mut CommandContext<'_>) {
        if let Some((id, _, _)) = self.shown.take()
            && let Some(session) = cx.shell.document(id).and_then(|tab| tab.provider.session())
        {
            cx.set_gutter_snapshot(id, session.revision(), Vec::new())
                .ok();
        }
    }
}

struct CoverageView(Rc<ProjectWorkspace>);

fn columns() -> Vec<TableColumn> {
    vec![
        TableColumn::new("File", None).keeping_end(),
        TableColumn::new("Line coverage", Some(120.)),
        TableColumn::new("Covered / measured", Some(165.)),
        TableColumn::new("State", Some(95.)),
    ]
}

fn ratio(covered: u64, measured: u64) -> String {
    if measured == 0 {
        "Not measured".into()
    } else {
        format!("{:.1}%", 100. * covered as f64 / measured as f64)
    }
}

impl ViewProvider for CoverageView {
    fn content(&self, _: &Shell) -> ViewContent {
        let state = self.0.state.borrow();
        let session = &state.active;
        let Some(report) = &session.coverage else {
            return ViewContent::Text(TextModel {
                empty_hint: if session.measuring.is_some() {
                    "Measuring coverage… See Build Output for progress."
                } else {
                    "Use Run > Test with Coverage to measure this project."
                }
                .into(),
                ..TextModel::default()
            });
        };
        ViewContent::ComponentTable(TableModel {
            columns: columns(),
            rows: report.rows.clone(),
            selected: report.selected,
            filter: None,
            summary: report.summary.clone(),
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let ViewEvent::RowSelect(row) = event
            && let Some(report) = &mut self.0.state.borrow_mut().active.coverage
            && let Some(path) = report.paths.get(row)
        {
            report.selected = Some(row);
            retrowork_editor::go_to_source_file(cx.shell, path);
        }
        Ok(())
    }
}

/// What the tests can leave out of a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gap {
    /// No test runs it.
    Uncovered,
    /// No test fails without it.
    Unnoticed,
}

impl Gap {
    /// The kind that a command is asked for in its argument `gap`.
    fn wanted(args: Option<&serde_json::Value>) -> Option<Self> {
        match args?.get("gap")?.as_str()? {
            "uncovered" => Some(Self::Uncovered),
            "unnoticed" => Some(Self::Unnoticed),
            _ => None,
        }
    }
}

pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    workspace: &Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    cx.view(
        ViewId::literal(VIEW),
        "Coverage",
        ViewLocation::Bottom,
        37,
        Rc::new(CoverageView(workspace.clone())),
    )?;
    cx.view_on_demand(&ViewId::literal(VIEW))?;
    for (order, id, title, key, forward) in [
        (
            310,
            NEXT_UNCOVERED,
            "Next Uncovered Line",
            "alt-shift-f8",
            true,
        ),
        (
            311,
            "projects.previous-uncovered-line",
            "Previous Uncovered Line",
            "alt-shift-f7",
            false,
        ),
    ] {
        let command = CommandId::literal(id);
        let projects = workspace.clone();
        cx.register_command(
            CommandDefinition::new(command.clone(), title, move |cx| {
                let git = cx.services.get::<Git>();
                let kind = Gap::wanted(cx.args);
                if let Some(went) = git.and_then(|git| git.go_to_gap(cx.shell, forward, kind)) {
                    return went.map_err(CommandError::failed);
                }
                let (path, line) = projects
                    .uncovered(cx.shell, forward)
                    .map_err(CommandError::failed)?;
                retrowork_editor::open_source(cx.shell, &path, TextPoint::new(line, 1));
                Ok(())
            })
            .available_when(move |shell, services, _| {
                let git = services.get::<Git>();
                if let Some(measured) = git.and_then(|git| git.front_review_is_measured(shell)) {
                    return measured.then_some(()).ok_or_else(|| NOT_MEASURED.into());
                }
                services
                    .get::<ProjectWorkspace>()
                    .ok_or("project service unavailable")?
                    .uncovered(shell, forward)
                    .map(drop)
            }),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_GO),
            id.trim_start_matches("projects."),
            title,
            command.clone(),
            None,
            order,
        )?;
        cx.key_binding(key, command, None)?;
    }
    let clear = CommandId::literal("projects.clear-coverage");
    let projects = workspace.clone();
    cx.register_command(
        CommandDefinition::new(clear.clone(), "Clear Coverage", move |cx| {
            let mut state = projects.state.borrow_mut();
            state.active.coverage = None;
            state.active.measuring = None;
            cx.shell
                .trace_mut()
                .record("coverage.cleared", "active project");
            cx.shell.set_status("Coverage cleared");
            Ok(())
        })
        .available_when(|_, services, _| {
            let projects = services
                .get::<ProjectWorkspace>()
                .ok_or("project service unavailable")?;
            let state = projects.state.borrow();
            if state.active.coverage.is_some() || state.active.measuring.is_some() {
                Ok(())
            } else {
                Err("No coverage to clear".into())
            }
        }),
    )?;
    cx.menu_item(
        MenuId::literal(MENU_RUN),
        "clear-coverage",
        "Clear Coverage",
        clear,
        None,
        303,
    )
}
