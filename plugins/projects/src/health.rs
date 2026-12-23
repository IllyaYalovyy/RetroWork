//! Failure state and recovery actions for open and discoverable projects.

use super::*;

const MAX_DISCOVERY_FAILURES: usize = 10;

/// One failed component and the command that can recover it.
pub struct ProjectIssue {
    /// The failing component, unique among issues for the project.
    pub component: String,
    /// Why the component failed.
    pub reason: String,
    /// The recovery action's label.
    pub action: String,
    /// The command and arguments to run through the platform.
    pub command: CommandId,
    /// Arguments for `command`, as a JSON value.
    pub args: serde_json::Value,
}

pub(super) type IssueProvider = Rc<dyn Fn(&Path) -> Vec<ProjectIssue>>;

/// A folder that could not be opened, and how to retry it.
pub(super) struct DiscoveryFailure {
    pub(super) generation: u64,
    pub(super) directory: PathBuf,
    mode: discovery::OpenMode,
    reason: String,
    details: Vec<String>,
}

impl DiscoveryFailure {
    pub(super) fn name(&self) -> String {
        self.directory.file_name().map_or_else(
            || self.directory.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        )
    }

    fn reason(&self) -> &str {
        let path = self.directory.to_string_lossy();
        self.reason
            .strip_prefix(path.as_ref())
            .map_or(self.reason.as_str(), str::trim_start)
    }
}

impl ProjectWorkspace {
    /// Registers a read-only source of project failures. Its registration
    /// ends when the contributing module stops.
    pub fn register_health(
        &self,
        cx: &mut ActivationContext<'_>,
        issues: impl Fn(&Path) -> Vec<ProjectIssue> + 'static,
    ) -> Result<(), ActivationError> {
        self.health
            .register(cx, &format!("health:{}", cx.module()), Rc::new(issues))
    }

    pub(super) fn record_discovery_failure(
        &self,
        generation: u64,
        retry: Option<u64>,
        directory: PathBuf,
        mode: discovery::OpenMode,
        reason: &str,
    ) {
        let mut state = self.state.borrow_mut();
        let failures = &mut state.discovery_failures;
        failures.retain(|old| Some(old.generation) != retry && old.directory != directory);
        if failures.len() == MAX_DISCOVERY_FAILURES {
            failures.remove(0);
        }
        let mut lines = reason.lines();
        failures.push(DiscoveryFailure {
            generation,
            directory,
            mode,
            reason: lines
                .next()
                .unwrap_or_default()
                .chars()
                .take(1024)
                .collect(),
            details: lines
                .take(12)
                .map(|line| line.chars().take(1024).collect())
                .collect(),
        });
    }

    pub(super) fn issues(&self, root: &Path) -> Vec<ProjectIssue> {
        self.health
            .values()
            .iter()
            .flat_map(|provider| provider(root))
            .collect()
    }
}

enum Recovery {
    Discover {
        generation: u64,
        directory: PathBuf,
        mode: discovery::OpenMode,
    },
    Build(u64),
    Verify {
        session: u64,
        action: ActionId,
        scope: Scope,
    },
    SaveCheck(u64, PathBuf),
    Reload(u64),
    Command(CommandId, serde_json::Value),
}

struct Entry {
    id: String,
    title: String,
    action: String,
    recovery: Recovery,
}

pub(super) struct HealthView(pub(super) Rc<ProjectWorkspace>);

impl HealthView {
    fn entries(&self) -> Vec<Entry> {
        let workspace = &self.0;
        let state = workspace.state.borrow();
        let discoveries = state.discovery_failures.iter().map(|failed| Entry {
            id: format!("discovery-{}", failed.generation),
            title: format!("{} · Discovery: {}", failed.name(), failed.reason()),
            action: "Retry Discovery".into(),
            recovery: Recovery::Discover {
                generation: failed.generation,
                directory: failed.directory.clone(),
                mode: failed.mode,
            },
        });
        let sessions = std::iter::once(&state.active).chain(state.others.values());
        let mut entries: Vec<_> = discoveries.collect();
        for session in sessions {
            let Some(current) = &session.current else {
                continue;
            };
            let project = &current.project;
            if let Some(reason) = project
                .workspace
                .as_ref()
                .and_then(|workspace| workspace.warning.as_ref())
            {
                entries.push(Entry {
                    id: format!("dependencies-{}", session.id),
                    title: format!("{} · Dependencies: {reason}", project.name),
                    action: "Reload Project".into(),
                    recovery: Recovery::Reload(session.id),
                });
            }
            if let Some(reason) = &session.refresh.error {
                entries.push(Entry {
                    id: format!("reload-{}", session.id),
                    title: format!("{} · Reload: {reason}", project.name),
                    action: "Reload Project".into(),
                    recovery: Recovery::Reload(session.id),
                });
            }
            if let Some(reason) = &session.refresh.cargo_inputs_error {
                entries.push(Entry {
                    id: format!("cargo-inputs-{}", session.id),
                    title: format!("{} · {reason}", project.name),
                    action: "Reload Project".into(),
                    recovery: Recovery::Reload(session.id),
                });
            }
            if let Some((_, reason)) = &session.build_failure {
                entries.push(Entry {
                    id: format!("build-{}", session.id),
                    title: format!("{} · Build: {reason}", project.name),
                    action: "Retry Build".into(),
                    recovery: Recovery::Build(session.id),
                });
            }
            if let Some((tool, reason, scope, automatic)) =
                session.verification.integration_failure()
                && (tool != "cargo build" || session.build_failure.is_none())
            {
                let (action, recovery) = if automatic {
                    (
                        "Retry Save Check",
                        Recovery::SaveCheck(session.id, project.root.clone()),
                    )
                } else {
                    let (label, action) = if tool == "cargo build" {
                        ("Retry Build", ActionId::BUILD)
                    } else {
                        (
                            "Retry Check",
                            ActionId::new("cargo.check").expect("valid Cargo action"),
                        )
                    };
                    (
                        label,
                        Recovery::Verify {
                            session: session.id,
                            action,
                            scope: scope.clone(),
                        },
                    )
                };
                entries.push(Entry {
                    id: format!("cargo-verification-{}", session.id),
                    title: format!("{} · {tool}: {reason}", project.name),
                    action: action.into(),
                    recovery,
                });
            }
            for issue in workspace.issues(&project.root) {
                entries.push(Entry {
                    id: format!("project-{}-{}", session.id, issue.component),
                    title: format!("{} · {}: {}", project.name, issue.component, issue.reason),
                    action: issue.action,
                    recovery: Recovery::Command(issue.command, issue.args),
                });
            }
        }
        entries
    }
}

impl ViewProvider for HealthView {
    fn content(&self, _shell: &Shell) -> ViewContent {
        let mut roots: Vec<_> = self
            .entries()
            .into_iter()
            .flat_map(|entry| {
                [
                    TreeNode {
                        status: None,
                        kind: None,
                        id: entry.id.clone(),
                        label: entry.title,
                        is_folder: false,
                        expanded: false,
                        children: vec![],
                    },
                    TreeNode {
                        status: None,
                        kind: None,
                        id: format!("{}/action", entry.id),
                        label: format!("↻ {}", entry.action),
                        is_folder: false,
                        expanded: false,
                        children: vec![],
                    },
                ]
            })
            .collect();
        let state = self.0.state.borrow();
        for failure in &state.discovery_failures {
            roots.extend(
                failure
                    .details
                    .iter()
                    .enumerate()
                    .map(|(index, detail)| TreeNode {
                        status: None,
                        kind: None,
                        id: format!("discovery-detail-{}-{index}", failure.generation),
                        label: format!("{} · {detail}", failure.name()),
                        is_folder: false,
                        expanded: false,
                        children: vec![],
                    }),
            );
        }
        for session in std::iter::once(&state.active).chain(state.others.values()) {
            let Some(ProjectSession {
                project,
                provider: Some(provider),
            }) = &session.current
            else {
                continue;
            };
            roots.extend(
                provider
                    .project_details(&session.configured.facts)
                    .into_iter()
                    .enumerate()
                    .map(|(index, detail)| TreeNode {
                        status: None,
                        kind: None,
                        id: format!("details-{}-{index}", session.id),
                        label: format!("{} · {detail}", project.name),
                        is_folder: false,
                        expanded: false,
                        children: vec![],
                    }),
            );
        }
        ViewContent::Tree(TreeModel {
            roots,
            empty_hint: "No project failures.".into(),
            ..TreeModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let ViewEvent::TreeActivate(id) = event else {
            return Ok(());
        };
        let Some(id) = id.strip_suffix("/action") else {
            return Ok(());
        };
        let entry = self
            .entries()
            .into_iter()
            .find(|entry| entry.id == id)
            .ok_or_else(|| CommandError::failed("this issue has already cleared"))?;
        match entry.recovery {
            Recovery::Discover {
                generation,
                directory,
                mode,
            } => self.0.open_directory(directory, mode, Some(generation), cx),
            Recovery::Reload(project) => self.0.reload_project(Some(project), cx),
            Recovery::Build(project) => {
                let launch = {
                    let mut state = self.0.state.borrow_mut();
                    state.activate(project)?;
                    state
                        .active
                        .build_failure
                        .as_ref()
                        .map(|(launch, _)| launch.clone())
                        .ok_or_else(|| CommandError::failed("this issue has already cleared"))?
                };
                self.0.follow_project_settings(cx);
                self.0.build(launch, cx)
            }
            Recovery::Verify {
                session,
                action,
                scope,
            } => {
                self.0.state.borrow_mut().activate(session)?;
                self.0.follow_project_settings(cx);
                self.0.start_on_scope(&action, scope, Vec::new(), cx)
            }
            Recovery::SaveCheck(session, root) => {
                self.0.state.borrow_mut().activate(session)?;
                self.0.follow_project_settings(cx);
                cx.shell.run_command(
                    CommandId::literal("rust.retry-save-check"),
                    Some(serde_json::json!({ "root": root })),
                );
                Ok(())
            }
            Recovery::Command(command, args) => {
                cx.shell.run_command(command, Some(args));
                Ok(())
            }
        }
    }
}
