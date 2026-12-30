//! The projects of the last session, reopened at start, and the list of
//! recently opened projects behind File > Recent Projects.
//!
//! Both are saved with the platform's session state, which is local to this
//! machine; nothing here writes into a project. Reopening never
//! creates configuration, so a folder that lost it is skipped rather than
//! configured again. Projects reopen one after another through the ordinary
//! discovery worker, so the first frame never waits for them.

use super::*;
use discovery::OpenMode;
use retrowork_platform::counted;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

use crate::Language;

/// Most projects File > Recent Projects lists.
pub const MAX_RECENT_PROJECTS: usize = 10;

/// An open project as saved: its directory and the tree item selected in it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SavedProject {
    root: PathBuf,
    /// The selected tree item without its session prefix, such as
    /// `target:app:bin:app`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selected: Option<String>,
}

/// What the Projects module keeps across restarts.
#[derive(Default, Serialize, Deserialize)]
struct SavedSession {
    /// Open projects, in the order they were opened.
    #[serde(default)]
    open: Vec<SavedProject>,
    /// The project that was active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active: Option<PathBuf>,
    /// Recently opened projects, newest first.
    #[serde(default)]
    recent: Vec<PathBuf>,
    /// The folders of all whose projects the code may run.
    #[serde(default)]
    code_folders: Vec<PathBuf>,
    /// What Rerun Last starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_launch: Option<actions::LastLaunch>,
}

/// Projects of the last session that are still being reopened.
#[derive(Default)]
pub(super) struct Restoring {
    queue: VecDeque<SavedProject>,
    /// The project whose discovery is running. While it is set, the pending
    /// discovery is part of the restore.
    current: Option<SavedProject>,
    active: Option<PathBuf>,
    reopened: usize,
    skipped: usize,
}

impl SessionState for ProjectWorkspace {
    /// The open projects with their selections, including those still to be
    /// reopened, the active project, the recent projects and the last action.
    fn save(&self) -> serde_json::Value {
        let state = self.state.borrow();
        let mut sessions: Vec<_> = std::iter::once(&state.active)
            .chain(state.others.values())
            .filter_map(|session| Some((session.id, session.current.as_ref()?, session)))
            .collect();
        sessions.sort_by_key(|(id, ..)| *id);
        let mut open: Vec<_> = sessions
            .into_iter()
            .map(|(_, current, session)| SavedProject {
                root: current.project.root.clone(),
                selected: (session.selected.as_deref())
                    .and_then(|node| node.split_once('/'))
                    .map(|(_, local)| {
                        // Dependency row indexes belong to the current graph.
                        if packages::starts_collapsed(local)
                            && let Some(unit) = packages::unit_for_node(local)
                        {
                            unit_node(unit)
                        } else {
                            local.to_owned()
                        }
                    }),
            })
            .collect();
        let mut active =
            (state.active.current.as_ref()).map(|current| current.project.root.clone());
        if let Some(restoring) = &state.restoring {
            open.extend(restoring.current.iter().chain(&restoring.queue).cloned());
            active = restoring.active.clone().or(active);
        }
        serde_json::to_value(SavedSession {
            open,
            active,
            recent: state.recent.clone(),
            code_folders: state.code_folders.clone(),
            last_launch: state.last_launch.clone(),
        })
        .unwrap_or_default()
    }

    /// Keeps the recent projects and the last action and, when `reopen` is set, starts reopening
    /// the open projects. A value that cannot be read is treated as empty.
    fn restore(&self, saved: &serde_json::Value, reopen: bool, cx: &mut CommandContext<'_>) {
        let saved = SavedSession::deserialize(saved).unwrap_or_default();
        let mut recent: Vec<PathBuf> = Vec::new();
        for root in saved.recent {
            if !recent.contains(&root) && recent.len() < MAX_RECENT_PROJECTS {
                recent.push(root);
            }
        }
        let mut state = self.state.borrow_mut();
        state.recent = recent;
        state.code_folders = saved.code_folders;
        state.last_launch = saved.last_launch;
        if reopen && !saved.open.is_empty() {
            state.restoring = Some(Restoring {
                queue: saved.open.into(),
                active: saved.active,
                ..Restoring::default()
            });
            drop(state);
            self.restore_next(cx);
        }
    }
}

impl ProjectWorkspace {
    /// Recently opened project directories, newest first.
    pub fn recent_projects(&self) -> Vec<PathBuf> {
        self.state.borrow().recent.clone()
    }

    /// Puts `root` first in the recent projects, keeping at most
    /// [`MAX_RECENT_PROJECTS`].
    pub(super) fn remember(&self, root: &Path) {
        let recent = &mut self.state.borrow_mut().recent;
        recent.retain(|known| known != root);
        recent.insert(0, root.to_owned());
        recent.truncate(MAX_RECENT_PROJECTS);
    }

    /// The selection saved for the project being reopened, if a restore is
    /// waiting for this discovery.
    pub(super) fn restoring_selection(&self) -> Option<Option<String>> {
        let state = self.state.borrow();
        let current = state.restoring.as_ref()?.current.as_ref()?;
        Some(current.selected.clone())
    }

    /// Counts a project of the last session that was reopened as `id`, and
    /// selects its saved tree item `local`, or says that the item is gone.
    pub(super) fn restored(&self, id: u64, local: Option<String>, cx: &mut CommandContext<'_>) {
        if let Some(restoring) = self.state.borrow_mut().restoring.as_mut() {
            restoring.reopened += 1;
        }
        let Some(local) = local else { return };
        let project = self.project().expect("restored project");
        let local = navigation::restored_id(&project, &local);
        if self.select(&format!("p{id}/{local}")).is_err() {
            cx.shell.output().append(
                format!("The item `{local}` selected in the last session no longer exists"),
                Tone::Warning,
            );
        }
    }

    /// Reports a project of the last session that could not be reopened.
    pub(super) fn skip_restored(&self, root: &Path, reason: &str, cx: &mut CommandContext<'_>) {
        if let Some(restoring) = self.state.borrow_mut().restoring.as_mut() {
            restoring.skipped += 1;
        }
        cx.shell
            .trace_mut()
            .record("project.skipped", root.display().to_string());
        cx.shell.output().append(
            format!(
                "Could not reopen project {} from the last session: {reason}",
                root.display()
            ),
            Tone::Warning,
        );
    }

    /// Stops reopening after the user cancelled the discovery of one of the
    /// projects; the rest stay closed.
    pub(super) fn stop_restoring(&self, cx: &mut CommandContext<'_>) {
        let restoring = self.state.borrow_mut().restoring.take();
        if let Some(restoring) = restoring {
            let left = restoring.queue.len() + usize::from(restoring.current.is_some());
            cx.shell.output().append(
                format!(
                    "Stopped reopening the last session; {} stay closed",
                    counted(left, "project")
                ),
                Tone::Warning,
            );
            self.configurations_changed(cx);
        }
    }

    /// Whether projects of the last session are still being reopened.
    pub fn is_restoring(&self) -> bool {
        self.state.borrow().restoring.is_some()
    }

    /// Starts discovering the next project of the last session. When none is
    /// left, makes the saved active project active again and reports what
    /// was reopened.
    pub(super) fn restore_next(&self, cx: &mut CommandContext<'_>) {
        loop {
            let next = {
                let mut state = self.state.borrow_mut();
                let Some(restoring) = state.restoring.as_mut() else {
                    return;
                };
                restoring.current = restoring.queue.pop_front();
                restoring.current.clone()
            };
            let Some(next) = next else {
                return self.finish_restoring(cx);
            };
            match self.open_directory(next.root.clone(), OpenMode::Reopen, None, cx) {
                Ok(()) => return,
                Err(error) => self.skip_restored(&next.root, &error.to_string(), cx),
            }
        }
    }

    fn finish_restoring(&self, cx: &mut CommandContext<'_>) {
        let mut state = self.state.borrow_mut();
        let Some(restoring) = state.restoring.take() else {
            return;
        };
        let active = std::iter::once(&state.active)
            .chain(state.others.values())
            .find(|session| {
                session
                    .current
                    .as_ref()
                    .map(|current| &current.project.root)
                    == restoring.active.as_ref()
            })
            .map(|session| session.id);
        if let Some(id) = active {
            state.activate(id).expect("the session was found");
        }
        drop(state);
        let mut message = format!("Restored {}", counted(restoring.reopened, "project"));
        if restoring.skipped > 0 {
            message.push_str(&format!(
                "; {} could not be reopened (see Output)",
                restoring.skipped
            ));
        }
        cx.shell.trace_mut().record("project.restored", &message);
        cx.shell.set_status(message);
        self.configurations_changed(cx);
    }

    /// Opens the recent project `directory`. A folder that is gone or needs shared
    /// metadata leaves the list, and the user is told.
    pub(super) fn open_recent(
        &self,
        directory: &str,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        files::show_tree(cx.shell);
        self.open_directory(directory.into(), OpenMode::Recent, None, cx)
    }

    /// Takes a folder off the recent projects and tells the user why.
    pub(super) fn forget_recent(&self, root: &Path, problem: &str, cx: &mut CommandContext<'_>) {
        let recent = &mut self.state.borrow_mut().recent;
        recent.retain(|known| known != root);
        let root = root.display().to_string();
        let message = format!("{root} {problem}; it was removed from Recent Projects");
        cx.shell.trace_mut().record("project.recent_removed", root);
        cx.shell.output().append(&message, Tone::Warning);
        cx.shell.set_status(message);
    }

    /// File > Recent Projects: one entry for each recent project.
    pub(super) fn contribute_recent(
        cx: &mut ActivationContext<'_>,
        workspace: &Rc<ProjectWorkspace>,
    ) -> Result<(), ActivationError> {
        let opened = Rc::clone(workspace);
        cx.register_command(
            CommandDefinition::new(
                CommandId::literal(COMMAND_OPEN_RECENT),
                "Recent Projects",
                move |cx| {
                    let directory = cx.string_arg("directory")?.to_owned();
                    opened.open_recent(&directory, cx)
                },
            )
            .available_when(|_, services, _| {
                let workspace = services
                    .get::<ProjectWorkspace>()
                    .ok_or("project service unavailable")?;
                if workspace.is_discovering() {
                    Err("a project is opening".into())
                } else if workspace.state.borrow().recent.is_empty() {
                    Err("no project was opened yet".into())
                } else {
                    Ok(())
                }
            })
            .choices(|_, services| {
                let Some(workspace) = services.get::<ProjectWorkspace>() else {
                    return Vec::new();
                };
                let state = workspace.state.borrow();
                let is_open = |root: &Path| {
                    std::iter::once(&state.active)
                        .chain(state.others.values())
                        .filter_map(|session| session.current.as_ref())
                        .any(|current| *current.project.root == *root)
                };
                (state.recent.iter().enumerate())
                    .map(|(index, root)| Choice {
                        id: index.to_string(),
                        label: root.display().to_string(),
                        args: serde_json::json!({ "directory": root }),
                        selected: is_open(root),
                        unavailable: None,
                    })
                    .collect()
            }),
        )?;
        for (menu, order) in [(MENU_FILE, 11), (MENU_START, 300)] {
            cx.menu_item(
                MenuId::literal(menu),
                "recent-projects",
                "Recent Projects",
                CommandId::literal(COMMAND_OPEN_RECENT),
                None,
                order,
            )?;
        }
        Ok(())
    }
}

impl ProjectWorkspace {
    /// The language of the source `file`, if a module knows it.
    pub(crate) fn language(&self, file: &Path) -> Option<Language> {
        self.languages.get(file.extension()?.to_str()?).copied()
    }
}
