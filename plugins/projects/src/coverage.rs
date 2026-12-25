//! Presents coverage supplied by a build tool and invalidates marks when source changes.

use retrowork_platform::{DocumentId, GutterMark, GutterShape};

use super::*;

pub(super) const VIEW: &str = "projects.coverage";

/// Line counts reported by the coverage tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct CoverageCounts {
    /// Number of measured lines.
    pub count: u64,
    /// Number of measured lines executed by the tests.
    pub covered: u64,
}

/// A source file from a successful coverage export.
pub struct CoverageFile {
    /// Canonical source path.
    pub path: PathBuf,
    /// Measured lines sorted by one-based line number. True means covered.
    pub lines: Vec<(usize, bool)>,
    /// The tool's file summary, which can count overlapping locations.
    pub counts: CoverageCounts,
}

/// The data the coverage tool finished writing.
pub struct CoverageReport {
    /// Feature options used for the run.
    pub features: String,
    /// Source files reported by the tool.
    pub files: Vec<CoverageFile>,
    /// The tool's totals for the entire export.
    pub totals: CoverageCounts,
}

/// Reads a private report on the worker and owns its cleanup on every exit path.
pub type CoverageRead = Box<dyn FnOnce() -> Result<CoverageReport, String> + Send>;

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

    pub(super) fn complete(
        mut self,
        generation: u64,
        report: CoverageReport,
        root: &Path,
    ) -> Completed {
        let measured_at = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now());
        let CoverageCounts {
            covered: covered_total,
            count: measured_total,
        } = report.totals;
        self.changed.retain(|path| {
            report
                .files
                .binary_search_by(|file| file.path.cmp(path))
                .is_ok()
        });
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
                if self.changed.contains(&file.path) {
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
            files: report.files,
            stale: self.changed,
            rows: Rc::new(rows),
            selected: None,
        }
    }
}

pub(super) struct Completed {
    generation: u64,
    summary: String,
    files: Vec<CoverageFile>,
    stale: BTreeSet<PathBuf>,
    rows: Rc<Vec<TableRow>>,
    selected: Option<usize>,
}

impl Completed {
    fn index(&self, path: &Path) -> Option<usize> {
        self.files
            .binary_search_by(|file| file.path.as_path().cmp(path))
            .ok()
    }

    fn file(&self, path: &Path) -> Option<&CoverageFile> {
        if self.stale.contains(path) {
            return None;
        }
        Some(&self.files[self.index(path)?])
    }

    fn mark_stale(&mut self, path: &Path) {
        if let Some(index) = self.index(path)
            && self.stale.insert(path.to_owned())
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
    /// Reconciles editor revisions before rendering. A stale file stays stale
    /// even if its edit is undone, saved or closed.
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
            let file = coverage.file(path)?;
            Some(((tab.id, *revision, coverage.generation), &file.lines))
        });
        let next = visible.map(|(key, _)| key);
        if next == editor.shown {
            return;
        }
        editor.remove_marks(cx);
        if let Some(((id, revision, _), lines)) = visible {
            let marks = lines
                .iter()
                .map(|&(line, covered)| {
                    let (kind, description, tone) = if covered {
                        ("covered", "Covered", Tone::Success)
                    } else {
                        ("uncovered", "Uncovered", Tone::Error)
                    };
                    (
                        GutterMark {
                            line,
                            kind: kind.into(),
                            description: description.into(),
                            shape: GutterShape::Shade,
                        },
                        tone,
                    )
                })
                .collect();
            if cx.set_gutter_snapshot(id, revision, marks).is_ok() {
                editor.shown = next;
            }
        }
    }

    fn uncovered(&self, shell: &Shell, forward: bool) -> Result<(PathBuf, usize), String> {
        let tab = shell
            .active_document()
            .ok_or("Open a measured source file")?;
        let path = tab.backing_file().ok_or("Open a measured source file")?;
        let state = self.state.borrow();
        let report = state
            .active
            .coverage
            .as_ref()
            .ok_or("Run Test with Coverage first")?;
        let file = report
            .file(path)
            .ok_or("This file has no current coverage")?;
        let current = shell.cursor(tab.id).unwrap_or_default().line;
        let mut uncovered = file
            .lines
            .iter()
            .filter(|(_, covered)| !covered)
            .map(|&(line, _)| line);
        let line = if forward {
            uncovered
                .clone()
                .find(|&line| line > current)
                .or_else(|| uncovered.next())
        } else {
            uncovered
                .clone()
                .rfind(|&line| line < current)
                .or_else(|| uncovered.next_back())
        };
        Ok((
            path.to_owned(),
            line.ok_or("This file has no uncovered lines")?,
        ))
    }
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
    [
        ("File", None),
        ("Line coverage", Some(120.)),
        ("Covered / measured", Some(165.)),
        ("State", Some(95.)),
    ]
    .into_iter()
    .map(|(title, width)| TableColumn {
        title: title.into(),
        width,
    })
    .collect()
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
            && let Some(file) = report.files.get(row)
        {
            report.selected = Some(row);
            retrowork_editor::go_to_source_file(cx.shell, &file.path);
        }
        Ok(())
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
    for (order, item, title, key, forward) in [
        (
            25,
            "next-uncovered-line",
            "Next Uncovered Line",
            "alt-shift-f8",
            true,
        ),
        (
            26,
            "previous-uncovered-line",
            "Previous Uncovered Line",
            "alt-shift-f7",
            false,
        ),
    ] {
        let command = CommandId::new(&format!("projects.{item}"))
            .map_err(|error| ActivationError::new(error.to_string()))?;
        let projects = workspace.clone();
        cx.register_command(
            CommandDefinition::new(command.clone(), title, move |cx| {
                let (path, line) = projects
                    .uncovered(cx.shell, forward)
                    .map_err(CommandError::failed)?;
                retrowork_editor::open_source(cx.shell, &path, TextPoint::new(line, 1));
                Ok(())
            })
            .available_when(move |shell, services, _| {
                services
                    .get::<ProjectWorkspace>()
                    .ok_or("project service unavailable")?
                    .uncovered(shell, forward)
                    .map(drop)
            }),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_RUN),
            item,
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
        27,
    )
}
