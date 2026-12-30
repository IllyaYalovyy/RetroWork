//! Runs the tests of what the user changed, and leaves out those that cannot
//! run any of it.

use std::{path::PathBuf, rc::Rc};

use retrowork_platform::{CommandDefinition, Document, Shell};

use super::*;

/// Runs the tests that can run the changed code.
pub(super) const TEST: &str = "git.test-changes";
/// Runs them and measures which lines they run.
pub(super) const MEASURE: &str = "git.measure-changes";

impl Git {
    pub(super) fn contribute_tests(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        let commands = [
            (TEST, "Test Changes", ActionId::TEST),
            (MEASURE, "Test Changes with Coverage", ActionId::COVERAGE),
        ];
        for (order, (name, title, action)) in (300..).zip(commands) {
            let id = CommandId::literal(name);
            let (git, available, wanted) = (self.clone(), self.clone(), action.clone());
            let command = CommandDefinition::new(id.clone(), title, move |cx| {
                let root = (git.changed_root(cx.shell))
                    .ok_or_else(|| CommandError::failed(git.no_worktree()))?;
                let files = git.changed_files(cx.shell, &root);
                if files.is_empty() {
                    return Err(CommandError::failed("There are no changes to test"));
                }
                git.workspace.start_for_changes(&action, &root, &files, cx)
            });
            cx.register_command(command.available_when(move |shell, _, _| {
                let root = available.changed_root(shell);
                let root = root.ok_or_else(|| available.no_worktree().to_owned())?;
                available.workspace.available_for_changes(&wanted, &root)
            }))?;
            cx.command_keywords(&id, &["affected", "review", "packages"])?;
            let item = name.trim_start_matches("git.");
            cx.menu_item(MenuId::literal(MENU_RUN), item, title, id, None, order)?;
        }
        cx.key_binding("alt-shift-f6", CommandId::literal(TEST), None)
    }

    /// The worktree whose changes are meant: that of the review in front, or
    /// else that of the active project.
    fn changed_root(&self, shell: &Shell) -> Option<PathBuf> {
        if let Some(review) = self.front_review(shell) {
            return Some(review.root.clone());
        }
        let project = self.workspace.project()?;
        let repos = self.repositories.borrow();
        let (root, _) = repos.worktree_for_project(&project.root)?;
        Some(root.to_owned())
    }

    /// The changed files of the worktree at `root`: those that differ from the
    /// older commit that its open review compares them with, or else those that
    /// are not committed. Files with unsaved edits are changed, too.
    fn changed_files(&self, shell: &Shell, root: &Path) -> Vec<PathBuf> {
        let since = self.review_of(root).and_then(|review| review.files_since());
        let mut files = since.unwrap_or_else(|| {
            let repos = self.repositories.borrow();
            let status = repos
                .worktrees
                .get(root)
                .and_then(|read| read.as_ref().ok());
            (status.iter().flat_map(|status| &status.files))
                .filter(|(_, status)| status.change().is_some())
                .flat_map(|(path, status)| std::iter::once(path).chain(&status.renamed_from))
                .map(|path| root.join(path))
                .collect()
        });
        let unsaved = shell.documents().iter().filter(|document| {
            let session = document.provider.session();
            session.is_some_and(|session| session.status().dirty)
        });
        files.extend(
            (unsaved.filter_map(Document::backing_file))
                .filter(|file| file.starts_with(root))
                .map(Path::to_owned),
        );
        files
    }
}
