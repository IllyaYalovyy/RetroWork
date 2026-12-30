//! Finds the changes in a review that no test notices: each one is taken back
//! by itself, and the tests run without it.

use std::{path::PathBuf, rc::Rc, sync::Arc};

use retrowork_host::work::Told;
use retrowork_platform::{
    host::Running,
    review::{ReviewFile, TriedChanges},
};

use super::{
    review::{Review, shown_text},
    *,
};
use crate::git::without::{Changed, TryChanges};

/// Runs the tests without each change, one after the other.
pub(super) const TRY: &str = "git.try-changes";
/// Ends that. What is known by then stays.
pub(super) const STOP: &str = "git.stop-trying-changes";

const TITLE: &str = "Find Changes That No Test Notices";
const NO_REVIEW: &str = "Open the review of your changes first";

/// The runs of the tests for one review. Dropping this ends them.
pub(super) struct Trying {
    /// How many changes were tried, and how many will be, which is zero until
    /// that is known.
    pub(super) progress: (usize, usize),
    /// The texts of the changed files.
    pub(super) texts: BTreeMap<PathBuf, Arc<TriedChanges>>,
    _running: Running,
}

impl Git {
    pub(super) fn contribute_trials(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        let id = CommandId::literal(TRY);
        let (git, available) = (self.clone(), self.clone());
        let command = CommandDefinition::new(id.clone(), TITLE, move |cx| {
            git.try_changes(cx).map_err(CommandError::failed)
        });
        cx.register_command(command.available_when(move |shell, _, _| {
            let review = available.front_review(shell).ok_or(NO_REVIEW)?;
            if review.is_trying() {
                return Err("The tests run already".into());
            }
            (available.workspace).available_for_changes(&ActionId::TEST, &review.root)
        }))?;
        cx.command_keywords(&id, &["mutation", "untested", "review", "coverage"])?;
        cx.menu_item(
            MenuId::literal(MENU_RUN),
            "try-changes",
            TITLE,
            id,
            None,
            302,
        )?;
        let (git, available) = (self.clone(), self.clone());
        let title = "Stop Looking for Changes That No Test Notices";
        let command = CommandDefinition::new(CommandId::literal(STOP), title, move |cx| {
            if let Some(review) = git.front_review(cx.shell) {
                review.show_trying(None);
                cx.shell.set_status("You stopped the tests");
            }
            Ok(())
        });
        cx.register_command(
            command
                .available_when(move |shell, _, _| {
                    let review = available.front_review(shell);
                    let is_trying = review.is_some_and(|review| review.is_trying());
                    (is_trying.then_some(())).ok_or_else(|| "No tests run for a review".into())
                })
                .hide_when_unavailable(),
        )
    }

    /// Has the tests run without each change of the review in front, with the
    /// texts that the editors have.
    fn try_changes(&self, cx: &mut CommandContext<'_>) -> Result<(), String> {
        let shell = &mut *cx.shell;
        let review = self.front_review(shell).ok_or(NO_REVIEW)?;
        let setup = self.workspace.test_setup(&review.root)?;
        let changed = |file: &Arc<ReviewFile>| {
            let (base, saved) = (file.base.as_ref()?, file.working.as_ref()?);
            self.workspace.language(&file.file)?;
            Some(Changed {
                file: file.file.clone(),
                base: Arc::clone(base),
                text: shown_text(shell, &file.file).unwrap_or_else(|| Arc::clone(saved)),
                whitespace: file.whitespace,
            })
        };
        let files: Vec<_> = (review.model().files.iter()).filter_map(changed).collect();
        // What was built before has to be in the folder, too.
        let project = &setup.project.root;
        let is_below = review.root.starts_with(project);
        let root = if is_below { project } else { &review.root }.clone();
        let unsaved = (shell.documents().iter())
            .filter_map(|document| document.provider.session())
            .filter(|session| session.status().dirty && session.path().starts_with(&root))
            .map(|session| (session.path(), session.text().to_string()))
            .collect();
        let texts = files.iter().map(|file| {
            let tried = TriedChanges {
                base: Arc::clone(&file.base),
                text: Arc::clone(&file.text),
                changes: Vec::new(),
            };
            (file.file.clone(), Arc::new(tried))
        });
        let texts = texts.collect();
        let work = TryChanges {
            root,
            setup,
            files,
            unsaved,
        };
        let shown = Rc::downgrade(&review);
        let running = cx.services.host().start(work, move |told, cx| {
            let Some(review) = shown.upgrade() else {
                return;
            };
            match told {
                Told::Event(news) => review.hear_of_trials(news),
                Told::Ended(result) => end_trials(&review, result, cx.shell),
            }
        });
        review.show_trying(Some(Trying {
            progress: (0, 0),
            texts,
            _running: running,
        }));
        (cx.shell).set_status("The tests run without each change. The files stay as they are.");
        Ok(())
    }
}

/// Says what the runs for `review` showed.
fn end_trials(review: &Review, result: Result<usize, String>, shell: &mut Shell) {
    let counts = review.tried_all();
    match result {
        Ok(left_out) => shell.set_status(summary(counts, left_out)),
        // It stays in view for a user who did something else.
        Err(problem) => shell.report_failure(problem),
    }
}

/// What the runs told: how many changes no test noticed, how many were tried,
/// and how many files were left out.
fn summary((unnoticed, count): (usize, usize), left_out: usize) -> String {
    let noticed = match (unnoticed, count) {
        (0, 1) => "The tests notice the change".into(),
        (0, _) => format!("The tests notice each of the {count} changes"),
        _ => format!("No test notices {unnoticed} of {count} changes"),
    };
    match left_out {
        0 => noticed,
        1 => format!("{noticed}. One more file is in no package of the project."),
        _ => format!("{noticed}. {left_out} more files are in no package of the project."),
    }
}
