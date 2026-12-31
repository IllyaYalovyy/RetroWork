//! Project tree and task output views.

use retrowork_platform::{FocusTarget, typed_letters};

use super::*;

pub(super) struct TreeView {
    pub(super) workspace: Rc<ProjectWorkspace>,
    pub(super) files: bool,
    /// The project that the question above the rows was about when they were last shown.
    /// Another one can become the active project before the user presses an answer.
    pub(super) asked: Cell<Option<u64>>,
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
    row.severity = row.severity.into_iter().chain(severity).min();
}

fn is_open(row: &TreeNode, session: &Session) -> bool {
    let is_changed = session.collapsed.contains(&row.id);
    row.is_folder
        && if follow::starts_closed(&row.id) {
            is_changed
        } else {
            row.expanded && !is_changed
        }
}

/// The row of a file or folder with those below it that can be shown: the rows of
/// open folders or, while the user looks for one, those that lead to a name with
/// what they typed.
fn shown(row: &TreeNode, session: &Session, typed: Option<&str>) -> TreeNode {
    let below = || (row.children.iter()).map(|child| shown(child, session, typed));
    let children = match typed {
        Some(typed) => below()
            .filter(|child| {
                !child.children.is_empty() || typed_letters(&child.label, typed).is_some()
            })
            .collect(),
        None if is_open(row, session) => below().collect(),
        None => Vec::new(),
    };
    TreeNode {
        kind: row.kind,
        is_folder: row.is_folder,
        expanded: row.expanded,
        children,
        ..TreeNode::leaf(row.id.clone(), row.label.clone())
    }
}

fn qualify(node: &mut TreeNode, session: &Session) {
    node.kind.get_or_insert(RowKind::Unknown);
    node.expanded = is_open(node, session);
    node.previews = !node.is_folder
        && (navigation::is_file_id(&node.id) || node.id.starts_with(file_marks::GONE));
    for child in &mut node.children {
        qualify(child, session);
    }
    node.id = format!("p{}/{}", session.id, node.id);
}

impl ViewProvider for TreeView {
    fn content(&self, shell: &Shell) -> ViewContent {
        let state = self.workspace.state.borrow();
        let open_diagnostics = TreeDiagnostics::open(shell);
        let mut sessions: Vec<_> = std::iter::once(&state.active)
            .chain(state.others.values())
            .filter(|session| session.current.is_some())
            .collect();
        sessions.sort_by_key(|session| session.id);
        let busy = state.search_in(self.files).is_some()
            && sessions.iter().any(|session| {
                let packages = session
                    .project()
                    .is_some_and(|open| open.workspace.is_some());
                (self.files || !packages) && !session.navigation.is_listed()
            });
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
                    .map(|failure| {
                        let id = format!("discovery-{}", failure.generation);
                        TreeNode {
                            detail: Some("discovery failed".into()),
                            severity: Some(Severity::Error),
                            ..TreeNode::leaf(id, failure.name())
                        }
                        .of_kind(RowKind::Project { active: false })
                    }),
            );
        }
        let view = if self.files { VIEW_FILES } else { VIEW_TREE };
        let (selected, follows) = (state.follow).shown(view, state.active.selected.as_deref());
        let (asked, question) = self.workspace.code_question().unzip();
        self.asked.set(asked);
        ViewContent::Tree(TreeModel {
            roots,
            question,
            selected,
            follows,
            busy,
            moves_files: true,
            empty_hint: state.hint(shell),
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

impl State {
    /// What a tree without a project says.
    fn hint(&self, shell: &Shell) -> String {
        let computer = shell.computer();
        match (&self.open_error, &self.pending, &computer.name) {
            (Some(error), ..) => error.clone(),
            (None, Some(opening), _) => {
                format!("Opening {}…", discovery::folder_name(&opening.directory))
            }
            // Only that computer can say which folder is to be opened.
            (None, None, Some(name)) if computer.folder.is_none() => {
                format!("Waiting for {name}…")
            }
            (None, None, _) => "Use File > Open Folder to start.".into(),
        }
    }
}

impl TreeView {
    fn root(&self, session: &Session, state: &State, diagnostics: &TreeDiagnostics) -> TreeNode {
        let ProjectSession { project, provider } = session.current.as_ref().expect("open project");
        let active = session.id == state.active.id;
        let typed = state.search_in(self.files);
        let rows =
            (session.navigation.rows(self.files).iter()).map(|row| shown(row, session, typed));
        let mut root = if self.files {
            let mut root = { rows }.next().expect("the project's folder");
            self.workspace.mark_files(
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
                rows.collect()
            };
            if !package_tree {
                (self.workspace).mark_files(
                    &project.root,
                    &session.navigation.generated,
                    &mut children,
                );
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
                children.push(
                    TreeNode::folder(
                        "targets",
                        if session.dependency_page.is_some() {
                            "Dependencies"
                        } else if project.workspace.is_some() {
                            "Workspace Packages"
                        } else {
                            "Build Targets"
                        },
                        true,
                        units,
                    )
                    .of_kind(RowKind::Folder),
                );
            }
            let kind = provider.as_ref().map_or("Files", |p| p.name());
            let mut root = TreeNode {
                detail: Some(kind.into()),
                title: Some(format!("{} ({kind})", project.name)),
                ..TreeNode::folder(PROJECT_NODE, &*project.name, true, children)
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
                badge(&mut root, Some(Severity::Warning));
                root.detail = Some(format!("{kind} · see Project Health"));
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
        if let ViewEvent::TreeSelect(node)
        | ViewEvent::TreeActivate(node)
        | ViewEvent::TreePreview(node)
        | ViewEvent::TreeToggle(node) = &event
        {
            self.workspace.reach(node);
        }
        match event {
            ViewEvent::InputSubmitted(text) => self.workspace.open(&text, cx),
            ViewEvent::TreeSearch(typed) => {
                let ignored = |project: &Path| self.workspace.ignored(project);
                (self.workspace).search_rows(self.files, typed, ignored, cx);
                Ok(())
            }
            ViewEvent::InputAction { action, .. } => {
                if let Some(asked) = self.asked.take() {
                    self.workspace.answer_code_question(asked, &action, cx);
                }
                Ok(())
            }
            ViewEvent::TreeMove { node, into } => self.workspace.drop_item(&node, &into, cx),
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
                if let Some(project) = file_marks::gone_project(&node) {
                    self.workspace.pick(&format!("{project}/{PROJECT_NODE}"))
                } else {
                    self.workspace.pick(&node)
                }
            }
            ViewEvent::TreePreview(node) if file_marks::gone_project(&node).is_none() => {
                self.workspace.pick(&node)?;
                if let Ok((file, root)) = self.workspace.selected_source() {
                    cx.shell.use_dependency_workspace(&file, &root);
                    retrowork_editor::preview_source_file(cx.shell, &file);
                }
                Ok(())
            }
            ViewEvent::TreeActivate(node) | ViewEvent::TreePreview(node) => {
                if let Some((project, path)) = file_marks::gone_file(&node) {
                    self.workspace.pick(&format!("{project}/{PROJECT_NODE}"))?;
                    let project = self.workspace.project().expect("selected project");
                    return self.workspace.show_gone(&project.root.join(path), cx);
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
            | ViewEvent::RowActivate(_)
            | ViewEvent::FilterChanged(_)
            | ViewEvent::InputEdited(_)
            | ViewEvent::FieldChanged(..)
            | ViewEvent::OpenLink(_)
            | ViewEvent::OpenPlace(..)
            | ViewEvent::LineSeen(_)
            | ViewEvent::TreeCheck(_) => Ok(()),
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
            let hint = "Cargo recorded no output for this result.";
            return ViewContent::Text(output(session, log, header, hint));
        }
        ViewContent::Text(task_output(session))
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let ViewEvent::OpenPlace(path, point) = event {
            open_place(cx.shell, &path, point);
        }
        Ok(())
    }
}

/// Opens a place that a tool named, to work there.
pub(super) fn open_place(shell: &mut Shell, path: &Path, point: TextPoint) {
    retrowork_editor::open_source(shell, path, point);
    shell.request_focus(FocusTarget::DocumentEditor);
}

/// What the current or last task of `session` printed, below how it goes or went.
pub(super) fn task_output(session: &Session) -> TextModel {
    let header = if let Some(running) = &session.task {
        let text = format!("{} {}: running", running.action.title, running.target);
        TextLine::new(text, Tone::Info)
    } else if let Some(last) = &session.last {
        last.clone()
    } else {
        TextLine::new("No task has run yet.", Tone::Muted)
    };
    let hint = "Build, run or test a project to see its output here.";
    output(session, session.output.clone(), header, hint)
}

/// What a tool printed for the project of `session`. Tools name files from the
/// project's folder.
fn output(session: &Session, log: TextLog, mut header: TextLine, empty_hint: &str) -> TextModel {
    if log.dropped() > 0 {
        let note = format!(" ({} earlier lines not kept)", log.dropped());
        header.text.push_str(&note);
    }
    TextModel {
        lines: log,
        empty_hint: empty_hint.to_owned(),
        header: Some(header),
        folder: (session.current.as_ref()).map(|current| current.project.root.clone()),
        ..TextModel::default()
    }
}
