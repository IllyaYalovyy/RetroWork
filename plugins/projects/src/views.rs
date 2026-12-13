//! Project tree, task output and diagnostics views.

use super::*;

pub(super) struct TreeView(pub(super) Rc<ProjectWorkspace>, pub(super) Rc<git::Git>);

impl ViewProvider for TreeView {
    fn opens_documents(&self) -> bool {
        true
    }

    fn content(&self, _shell: &Shell) -> ViewContent {
        let state = self.0.state.borrow();
        fn qualify(node: &mut TreeNode, session: &Session) {
            node.kind.get_or_insert(RowKind::Unknown);
            node.expanded = if navigation::is_file_id(&node.id)
                || packages::starts_collapsed(&node.id)
                || source_trees::is_source_tree(&node.id)
            {
                session.collapsed.contains(&node.id)
            } else {
                !session.collapsed.contains(&node.id) && node.expanded
            };
            for child in &mut node.children {
                qualify(child, session);
            }
            node.id = format!("p{}/{}", session.id, node.id);
        }
        let mut sessions: Vec<_> = std::iter::once(&state.active)
            .chain(state.others.values())
            .filter(|session| session.current.is_some())
            .collect();
        sessions.sort_by_key(|session| session.id);
        let mut roots: Vec<_> = sessions
            .into_iter()
            .map(|session| {
                let ProjectSession { project, provider } = session.current.as_ref().unwrap();
                let units = session
                    .dependency_page
                    .as_ref()
                    .and_then(|page| page.rows(project, &session.collapsed))
                    .unwrap_or_else(|| packages::units(project, &session.collapsed));
                let mut children = session.navigation.roots.clone();
                self.1
                    .decorate(&project.root, &session.navigation.generated, &mut children);
                if !project.units.is_empty() {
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
                children.extend(self.0.source_tree_group(project, session));
                let mut root = TreeNode {
                    status: None,
                    kind: Some(RowKind::Project {
                        active: session.id == state.active.id,
                    }),
                    id: PROJECT_NODE.into(),
                    label: format!(
                        "{} ({})",
                        project.name,
                        provider
                            .as_ref()
                            .map_or("Files", |provider| provider.name())
                    ),
                    is_folder: true,
                    expanded: true,
                    children,
                };
                if session.refresh.error.is_some()
                    || session.build_failure.is_some()
                    || !self.0.issues(&project.root).is_empty()
                    || state
                        .discovery_failures
                        .iter()
                        .any(|failure| failure.directory == project.root)
                {
                    root.label.insert_str(0, "⚠ ");
                }
                qualify(&mut root, session);
                root
            })
            .collect();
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
        ViewContent::Tree(TreeModel {
            roots,
            selected: state.active.selected.clone(),
            input: None,
            empty_hint: state
                .open_error
                .clone()
                .unwrap_or_else(|| "Use File > Import Project or Open Project.".into()),
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let handled = self.handle_tree(event, cx);
        // Selecting another project's item makes that project active.
        self.0.follow_project_settings(cx);
        handled
    }
}

impl TreeView {
    fn handle_tree(
        &self,
        event: ViewEvent,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        match event {
            ViewEvent::InputSubmitted(text) => self.0.open(&text, false, cx),
            // Folders toggle on click; they are also what the user selects to
            // build a unit or the whole project.
            ViewEvent::TreeToggle(node) => {
                self.0.select(&node)?;
                let local = node.split_once('/').unwrap().1.to_owned();
                self.0.expand(&local, cx);
                let mut state = self.0.state.borrow_mut();
                let dependency = packages::starts_collapsed(&local);
                let source_tree = source_trees::is_source_tree(&local);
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
                    self.0.select(&format!("{project}/{PROJECT_NODE}"))
                } else {
                    self.0.select(&node)
                }
            }
            ViewEvent::TreeActivate(node) => {
                if let Some(project) = git::deleted_project(&node) {
                    self.0.select(&format!("{project}/{PROJECT_NODE}"))?;
                    return Err(CommandError::failed(
                        "This deleted file has no working copy to open",
                    ));
                }
                self.0.select(&node)?;
                let (_, local) = node.split_once('/').expect("selected tree item");
                if packages::starts_collapsed(local) {
                    let mut state = self.0.state.borrow_mut();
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
                if self.0.selected_source_tree_link().is_some() || self.0.selected_source().is_ok()
                {
                    self.0.open_selected(cx)?;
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
