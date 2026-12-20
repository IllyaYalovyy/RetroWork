//! Project tree, task output and diagnostics views.

use super::*;

pub(super) struct TreeView {
    pub(super) workspace: Rc<ProjectWorkspace>,
    pub(super) git: Rc<git::Git>,
    pub(super) files: bool,
}

/// The most severe diagnostic on each path, shared by both trees.
#[derive(Clone, Default)]
pub(super) struct TreeDiagnostics(BTreeMap<PathBuf, Severity>);

impl TreeDiagnostics {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn open(shell: &Shell) -> Self {
        let mut diagnostics = Self::default();
        for document in shell.documents() {
            if let Some(source) = document.provider.session()
                && let Some(path) = source.backing_path()
            {
                for diagnostic in source.diagnostics().iter() {
                    diagnostics.add(&path, diagnostic.severity);
                }
            }
        }
        diagnostics
    }

    pub(super) fn add_project(&mut self, session: &Session) {
        for diagnostic in session.problems.iter().chain(
            session
                .background_problems
                .iter()
                .flat_map(|(_, problems)| problems),
        ) {
            if let Some(location) = &diagnostic.location {
                self.add(&location.file, diagnostic.severity);
            }
        }
    }

    pub(super) fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.0.keys()
    }

    fn add(&mut self, file: &Path, severity: Severity) {
        if severity != Severity::Note {
            self.0
                .entry(file.to_owned())
                .and_modify(|old| *old = (*old).min(severity))
                .or_insert(severity);
        }
    }

    pub(super) fn at(&self, path: &Path, directory: bool) -> Option<Severity> {
        if directory {
            self.0
                .range(path.to_owned()..)
                .take_while(|(file, _)| file.starts_with(path))
                .map(|(_, severity)| *severity)
                .min()
        } else {
            self.0.get(path).copied()
        }
    }

    fn files(&self, root: &Path, rows: &mut [TreeNode]) {
        for row in rows {
            if let Some(path) = navigation::file_id_path(&row.id) {
                let path = if path.as_os_str() == "." {
                    root.to_owned()
                } else {
                    root.join(path)
                };
                badge(row, self.at(&path, row.is_folder));
            }
            self.files(root, &mut row.children);
        }
    }
}

pub(super) fn badge(row: &mut TreeNode, severity: Option<Severity>) {
    if let Some(severity) = severity {
        let badge = format!("[{}]", severity.label());
        if let Some(status) = &mut row.status {
            status.push(' ');
            status.push_str(&badge);
        } else {
            row.status = Some(badge);
        }
    }
}

fn qualify(node: &mut TreeNode, session: &Session) {
    node.kind.get_or_insert(RowKind::Unknown);
    node.expanded = node.is_folder
        && if follow::starts_closed(&node.id) {
            session.collapsed.contains(&node.id)
        } else {
            !session.collapsed.contains(&node.id) && node.expanded
        };
    for child in &mut node.children {
        qualify(child, session);
    }
    node.id = format!("p{}/{}", session.id, node.id);
}

impl ViewProvider for TreeView {
    fn opens_documents(&self) -> bool {
        true
    }

    fn content(&self, shell: &Shell) -> ViewContent {
        let state = self.workspace.state.borrow();
        let open_diagnostics = TreeDiagnostics::open(shell);
        let mut sessions: Vec<_> = std::iter::once(&state.active)
            .chain(state.others.values())
            .filter(|session| session.current.is_some())
            .collect();
        sessions.sort_by_key(|session| session.id);
        let mut roots: Vec<_> = sessions
            .into_iter()
            .map(|session| {
                let mut diagnostics = open_diagnostics.clone();
                diagnostics.add_project(session);
                self.root(session, &state, &diagnostics)
            })
            .collect();
        if !self.files {
            roots.extend(
                state
                    .discovery_failures
                    .iter()
                    .filter(|failure| {
                        !std::iter::once(&state.active)
                            .chain(state.others.values())
                            .any(|session| {
                                session
                                    .current
                                    .as_ref()
                                    .is_some_and(|open| open.project.root == failure.directory)
                            })
                    })
                    .map(|failure| TreeNode {
                        status: None,
                        kind: Some(RowKind::Project { active: false }),
                        id: format!("discovery-{}", failure.generation),
                        label: format!("⚠ {} (discovery failed)", failure.name()),
                        is_folder: false,
                        expanded: false,
                        children: vec![],
                    }),
            );
        }
        let view = if self.files { VIEW_FILES } else { VIEW_TREE };
        let (selected, follows) = (state.follow).shown(view, state.active.selected.as_deref());
        ViewContent::Tree(TreeModel {
            roots,
            selected,
            follows,
            empty_hint: state
                .open_error
                .clone()
                .unwrap_or_else(|| "Use File > Import Project or Open Project.".into()),
            ..TreeModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let handled = self.handle_tree(event, cx);
        // Selecting another project's item makes that project active.
        self.workspace.follow_project_settings(cx);
        handled
    }
}

impl TreeView {
    fn root(&self, session: &Session, state: &State, diagnostics: &TreeDiagnostics) -> TreeNode {
        let ProjectSession { project, provider } = session.current.as_ref().expect("open project");
        let active = session.id == state.active.id;
        let mut root = if self.files {
            let mut root = session.navigation.files[0].clone();
            self.git.decorate(
                &project.root,
                &session.navigation.generated,
                &mut root.children,
            );
            diagnostics.files(&project.root, std::slice::from_mut(&mut root));
            root
        } else {
            let package_tree = project.workspace.is_some();
            let mut children = if package_tree {
                Vec::new()
            } else {
                session.navigation.roots.clone()
            };
            if !package_tree {
                self.git
                    .decorate(&project.root, &session.navigation.generated, &mut children);
            }
            diagnostics.files(&project.root, &mut children);
            if !project.units.is_empty() {
                let units = session
                    .dependency_page
                    .as_ref()
                    .and_then(|page| page.rows(project, &session.collapsed))
                    .unwrap_or_else(|| {
                        packages::units(
                            project,
                            &session.collapsed,
                            |unit, target, row| {
                                self.workspace.target_modules(
                                    project,
                                    session,
                                    unit,
                                    target,
                                    row,
                                    diagnostics,
                                );
                            },
                            |unit, row| {
                                badge(
                                    row,
                                    unit.manifest
                                        .parent()
                                        .and_then(|dir| diagnostics.at(dir, true)),
                                )
                            },
                        )
                    });
                children.push(TreeNode {
                    status: None,
                    kind: Some(RowKind::Folder),
                    id: "targets".into(),
                    label: if session.dependency_page.is_some() {
                        "Dependencies"
                    } else if project.workspace.is_some() {
                        "Workspace Packages"
                    } else {
                        "Build Targets"
                    }
                    .into(),
                    is_folder: true,
                    expanded: true,
                    children: units,
                });
            }
            let mut root = TreeNode {
                status: None,
                kind: None,
                id: PROJECT_NODE.into(),
                label: format!(
                    "{} ({})",
                    project.name,
                    provider.as_ref().map_or("Files", |p| p.name())
                ),
                is_folder: true,
                expanded: true,
                children,
            };
            badge(&mut root, diagnostics.at(&project.root, true));
            if session.refresh.error.is_some()
                || session.build_failure.is_some()
                || !self.workspace.issues(&project.root).is_empty()
                || state
                    .discovery_failures
                    .iter()
                    .any(|failure| failure.directory == project.root)
            {
                root.label.insert_str(0, "⚠ ");
            }
            root
        };
        root.kind = Some(RowKind::Project { active });
        qualify(&mut root, session);
        root
    }

    fn handle_tree(
        &self,
        event: ViewEvent,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        match event {
            ViewEvent::InputSubmitted(text) => self.workspace.open(&text, false, cx),
            // Folders toggle on click; they are also what the user selects to
            // build a unit or the whole project.
            ViewEvent::TreeToggle(node) => {
                self.workspace.pick(&node)?;
                let (project, local) = follow::split_node(&node).expect("selected tree item");
                let local = local.to_owned();
                if navigation::is_file_id(&local)
                    && let Err(limit) = self.workspace.read_folder(project, &local, cx)
                {
                    cx.shell.set_status(limit);
                }
                let mut state = self.workspace.state.borrow_mut();
                let dependency = packages::starts_collapsed(&local);
                let source_tree =
                    source_trees::is_source_tree(&local) || local.starts_with(TARGET_PREFIX);
                if !state.active.collapsed.remove(&local) {
                    state.active.collapsed.insert(local);
                }
                if source_tree {
                    cx.shell
                        .trace_mut()
                        .record("project.source-tree-toggled", &node);
                }
                if dependency {
                    cx.shell
                        .trace_mut()
                        .record("project.dependency-toggled", &node);
                }
                state.active.selected = Some(node);
                Ok(())
            }
            ViewEvent::TreeSelect(node) if node.starts_with("discovery-") => Ok(()),
            ViewEvent::TreeActivate(node) if node.starts_with("discovery-") => {
                cx.shell.show_view(ViewId::literal(VIEW_HEALTH));
                Ok(())
            }
            ViewEvent::TreeSelect(node) => {
                if let Some(project) = git::deleted_project(&node) {
                    self.workspace.pick(&format!("{project}/{PROJECT_NODE}"))
                } else {
                    self.workspace.pick(&node)
                }
            }
            ViewEvent::TreeActivate(node) => {
                if let Some(project) = git::deleted_project(&node) {
                    self.workspace.pick(&format!("{project}/{PROJECT_NODE}"))?;
                    return Err(CommandError::failed(
                        "This deleted file has no working copy to open",
                    ));
                }
                self.workspace.pick(&node)?;
                let (_, local) = node.split_once('/').expect("selected tree item");
                if packages::starts_collapsed(local) {
                    let mut state = self.workspace.state.borrow_mut();
                    let session = &mut state.active;
                    let project = &session.current.as_ref().expect("selected project").project;
                    if local.ends_with("/back") {
                        session.dependency_page = None;
                        return Ok(());
                    }
                    if let Some(page) = packages::Page::from_node(project, local) {
                        session.dependency_page = Some(page);
                        return Ok(());
                    }
                }
                // Folders and units open nothing.
                if self.workspace.selected_source_tree_link(false).is_some()
                    || self.workspace.selected_source().is_ok()
                {
                    self.workspace.open_selected(cx)?;
                }
                Ok(())
            }
            ViewEvent::Reveal(_)
            | ViewEvent::Jump(_)
            | ViewEvent::Native(_)
            | ViewEvent::RowSelect(_)
            | ViewEvent::FilterChanged(_)
            | ViewEvent::InputEdited(_)
            | ViewEvent::InputAction { .. } => Ok(()),
        }
    }
}

pub(super) struct OutputView(pub(super) Rc<ProjectWorkspace>);

impl ViewProvider for OutputView {
    fn content(&self, shell: &Shell) -> ViewContent {
        let state = self.0.state.borrow();
        let session = &state.active;
        if session.shows_verification(shell, VIEW_OUTPUT)
            && let Some((header, log)) = session.verification.shown_output()
        {
            return output(&log, header, "Cargo recorded no output for this result.");
        }
        let header = if let Some(running) = &session.task {
            TextLine {
                text: format!("{} {}: running", running.action.title, running.target),
                tone: Tone::Info,
            }
        } else if let Some(last) = &session.last {
            last.header(&session.problems)
        } else {
            TextLine {
                text: "No task has run yet.".to_owned(),
                tone: Tone::Muted,
            }
        };
        output(
            &session.output,
            header,
            "Build, run or test a project to see its output here.",
        )
    }
}

fn output(log: &BoundedLog, mut header: TextLine, empty_hint: &str) -> ViewContent {
    if log.dropped > 0 {
        header
            .text
            .push_str(&format!(" ({} earlier lines not kept)", log.dropped));
    }
    ViewContent::Text(TextModel {
        lines: Rc::clone(&log.lines),
        empty_hint: empty_hint.to_owned(),
        header: Some(header),
        selected: None,
    })
}

pub(super) struct ProblemsView(pub(super) Rc<ProjectWorkspace>);

/// A row of the Problems view and who reported it.
struct Problem {
    diagnostic: Diagnostic,
    source: String,
}

impl ProblemsView {
    fn location_text(root: &Path, location: &Location) -> String {
        let file = location.file.strip_prefix(root).unwrap_or(&location.file);
        format!("{}:{}:{}", file.display(), location.line, location.column)
    }

    /// The diagnostics of the active project's last task, then those of every
    /// open document in tab order. Task rows come first so their indices stay
    /// put while documents open and close.
    fn problems(&self, shell: &Shell) -> (Vec<Problem>, Option<String>) {
        let state = self.0.state.borrow();
        if state.active.shows_verification(shell, VIEW_PROBLEMS)
            && let Some((summary, source, diagnostics)) = state.active.verification.shown_problems()
        {
            let rows = diagnostics
                .iter()
                .cloned()
                .map(|diagnostic| Problem {
                    diagnostic,
                    source: source.to_owned(),
                })
                .collect();
            return (rows, Some(summary));
        }
        let tool = match &state.active.current {
            Some(ProjectSession {
                provider: Some(provider),
                ..
            }) => provider.name(),
            _ => "",
        };
        let mut problems: Vec<Problem> = (state.active.problems.iter())
            .map(|diagnostic| Problem {
                diagnostic: diagnostic.clone(),
                source: tool.to_owned(),
            })
            .collect();
        if let Some((source, diagnostics)) = &state.active.background_problems {
            problems.extend(diagnostics.iter().cloned().map(|diagnostic| Problem {
                diagnostic,
                source: (*source).to_owned(),
            }));
        }
        for session in shell
            .documents()
            .iter()
            .filter_map(|document| document.provider.session())
        {
            let file = session.path();
            problems.extend(
                session
                    .analysis_diagnostics()
                    .iter()
                    .map(|diagnostic| Problem {
                        diagnostic: Diagnostic {
                            severity: diagnostic.severity,
                            message: diagnostic.message.clone(),
                            location: Some(Location {
                                file: file.clone(),
                                line: diagnostic.start.line,
                                column: diagnostic.start.column,
                            }),
                        },
                        source: diagnostic.source.clone(),
                    }),
            );
        }
        (problems, None)
    }
}

impl ViewProvider for ProblemsView {
    fn content(&self, shell: &Shell) -> ViewContent {
        let root = match &self.0.state.borrow().active.current {
            Some(ProjectSession { project, .. }) => project.root.clone(),
            _ => PathBuf::new(),
        };
        let (problems, summary) = self.problems(shell);
        if let Some(summary) = summary {
            ViewContent::ComponentTable(problem_table(problems, &root, None, summary))
        } else {
            ViewContent::Table(problem_table(
                problems,
                &root,
                self.0.state.borrow().active.selected_problem,
                String::new(),
            ))
        }
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let ViewEvent::RowSelect(row) = event {
            let (problems, summary) = self.problems(cx.shell);
            let Some(problem) = problems.into_iter().nth(row) else {
                return Ok(());
            };
            if summary.is_none() {
                self.0.state.borrow_mut().active.selected_problem = Some(row);
            }
            if let Some(location) = problem.diagnostic.location {
                let point = TextPoint::new(location.line, location.column);
                retrowork_editor::open_source(cx.shell, &location.file, point);
            }
        }
        Ok(())
    }
}

fn problem_table(
    problems: impl IntoIterator<Item = Problem>,
    root: &Path,
    selected: Option<usize>,
    summary: String,
) -> TableModel {
    let rows = problems
        .into_iter()
        .map(|Problem { diagnostic, source }| TableRow {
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
        })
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
