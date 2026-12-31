//! The tabs of a project, which close with it and come back when it opens again.

use super::*;
use retrowork_platform::{Answer, DocumentId, Question, SavedTabs};

impl State {
    /// Whether a document about `subject` belongs to the project at `root`: a file or a
    /// folder in it, or the folder around it, such as its repository, unless another open
    /// project is in there too.
    fn owns(&self, root: &Path, subject: &Path) -> bool {
        match self.session_with(subject).and_then(Session::project) {
            Some(project) => project.root == root,
            None => {
                let mut inside = (std::iter::once(&self.active).chain(self.others.values()))
                    .filter_map(|session| Some(&session.project()?.root))
                    .filter(|root| root.starts_with(subject));
                inside.next().is_some_and(|it| it == root) && inside.next().is_none()
            }
        }
    }
}

impl ProjectWorkspace {
    /// The open documents that belong to the project at `root`.
    fn documents_of(&self, root: &Path, shell: &Shell) -> Vec<DocumentId> {
        let state = self.state.borrow();
        (shell.documents().iter())
            .filter(|document| (document.subject()).is_some_and(|it| state.owns(root, &it)))
            .map(|document| document.id)
            .collect()
    }

    /// Closes the active project with its tabs. The user is asked first if some of its
    /// files have changes that are not saved.
    pub(super) fn close_project(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (id, project) = {
            let active = &self.state.borrow().active;
            let open = (active.current.as_ref())
                .ok_or_else(|| CommandError::failed("no project is open"))?;
            (active.id, Arc::clone(&open.project))
        };
        let documents = self.documents_of(&project.root, cx.shell);
        let question = |unsaved: &[&retrowork_platform::Document]| {
            let files: Vec<_> = (unsaved.iter())
                .map(|document| {
                    let file = document.subject().unwrap_or_default();
                    let shown = file.strip_prefix(&project.root).unwrap_or(&file);
                    shown.display().to_string()
                })
                .collect();
            Question {
                kind: "close-project",
                title: format!("Save changes before closing {}?", project.name),
                detail: format!(
                    "Without saving, your changes are lost in:\n{}",
                    files.join("\n")
                ),
                agree: "Don't Save",
                enter: Answer::Save,
            }
        };
        cx.close_documents(documents, question, move |tabs, cx| {
            if let Some(workspace) = cx.services.get::<Self>() {
                workspace.closed(id, &tabs, cx);
            }
            Ok(())
        })
    }

    /// Takes a project out of the window whose tabs are closed, and keeps these for its
    /// next opening.
    fn closed(&self, id: u64, tabs: &SavedTabs, cx: &mut CommandContext<'_>) {
        let mut state = self.state.borrow_mut();
        let closed = if state.active.id == id {
            let next = state.others.pop_first().map(|(_, session)| session);
            Some(std::mem::replace(
                &mut state.active,
                next.unwrap_or_default(),
            ))
        } else {
            state.others.remove(&id)
        };
        drop(state);
        let Some(mut session) = closed else { return };
        if let Some(project) = session.project() {
            self.shared.forget(&project.root.join(config::CONFIG_PATH));
        }
        (session.refresh).report_unfinished_creations("the workspace was closed", cx);
        let tabs = (!tabs.documents.is_empty()).then(|| serde_json::to_string(tabs));
        if let Some(Ok(tabs)) = tabs {
            let configured = &mut session.configured;
            configured.local.tabs = Some(tabs);
            let path = configured.local_path.as_deref();
            self.keep_local(path, &configured.local, cx.shell);
        }
        cx.shell.set_status("Project closed");
        self.configurations_changed(cx);
    }

    /// Brings back the tabs that `configured` kept for a project that opens now, if they
    /// are wanted here and by the user. From now on the window keeps them.
    pub(super) fn reopen_tabs(
        &self,
        configured: &mut configured::Configured,
        is_wanted: bool,
        shell: &mut Shell,
    ) {
        let Some(tabs) = configured.local.tabs.take() else {
            return;
        };
        self.keep_local(configured.local_path.as_deref(), &configured.local, shell);
        if is_wanted
            && self.reopen_files.get()
            && let Ok(tabs) = serde_json::from_str(&tabs)
        {
            shell.reopen_tabs(tabs);
        }
    }
}
