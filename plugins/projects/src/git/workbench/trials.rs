//! Finds the changes in a review that no test notices: each one is taken back
//! by itself, and the tests run without it.

use std::thread::{self, JoinHandle};

use retrowork_host::work::Cancellation;
use retrowork_platform::review::ReviewFile;

use super::{
    review::{Review, shown_text},
    *,
};
use crate::git::without::{Changed, Job};

/// Runs the tests without each change, one after the other.
pub(super) const TRY: &str = "git.try-changes";
/// Ends that. What is known by then stays.
pub(super) const STOP: &str = "git.stop-trying-changes";

const TITLE: &str = "Find Changes That No Test Notices";
const NO_REVIEW: &str = "Open the review of your changes first";

/// What a thread does with the review that its tests are for.
type News = Box<dyn FnOnce(&Review, &mut Shell) + Send>;

/// The runs of the tests that were started.
#[derive(Default)]
pub(super) struct Trials {
    count: Cell<u64>,
    threads: RefCell<Vec<JoinHandle<()>>>,
}

/// The runs of the tests for one review. Dropping this ends them.
pub(super) struct Trying {
    pub(super) number: u64,
    /// How many changes were tried, and how many will be, which is zero until
    /// that is known.
    pub(super) progress: (usize, usize),
    stop: Cancellation,
}

impl Drop for Trying {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Git {
    pub(super) fn contribute_trials(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        let id = CommandId::literal(TRY);
        let (git, available) = (self.clone(), self.clone());
        let command = CommandDefinition::new(id.clone(), TITLE, move |cx| {
            git.try_changes(cx.shell).map_err(CommandError::failed)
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
    fn try_changes(&self, shell: &mut Shell) -> Result<(), String> {
        let review = self.front_review(shell).ok_or(NO_REVIEW)?;
        let setup = self.workspace.test_setup(&review.root)?;
        let changed = |file: &Arc<ReviewFile>| {
            let (base, saved) = (file.base.as_ref()?, file.working.as_ref()?);
            Some(Changed {
                file: file.file.clone(),
                base: Arc::clone(base),
                text: shown_text(shell, &file.file).unwrap_or_else(|| Arc::clone(saved)),
                whitespace: file.whitespace,
                language: self.workspace.language(&file.file)?,
            })
        };
        let files = review.model().files.iter().filter_map(changed).collect();
        // What was built before has to be in the folder, too.
        let project = &setup.project.root;
        let is_below = review.root.starts_with(project);
        let root = if is_below { project } else { &review.root }.clone();
        let unsaved = (shell.documents().iter())
            .filter_map(|document| document.provider.session())
            .filter(|session| session.status().dirty && session.path().starts_with(&root))
            .map(|session| (session.path(), session.text().to_string()))
            .collect();
        let job = Job {
            root,
            space: self.workspace.trial_space(),
            setup,
            files,
            unsaved,
        };
        let trying = Trying {
            number: self.trials.count.get() + 1,
            progress: (0, 0),
            stop: Cancellation::default(),
        };
        self.trials.count.set(trying.number);
        self.start_trials(job, &trying, review.root.clone())?;
        review.show_trying(Some(trying));
        shell.set_status("The tests run without each change. The files stay as they are.");
        Ok(())
    }

    /// Runs the tests on a thread. What they tell goes to the review of the
    /// worktree at `root`.
    fn start_trials(&self, job: Job, trying: &Trying, root: PathBuf) -> Result<(), String> {
        let (inbox, number, stop) = (self.inbox.clone(), trying.number, trying.stop.clone());
        let work = move || {
            let tell = |news: News| {
                let root = root.clone();
                // Without a window there is nobody to tell.
                let _ = inbox.post_blocking(Box::new(move |cx| {
                    let git = cx.services.get::<Git>();
                    if let Some(review) = git.and_then(|git| git.review_of(&root)) {
                        news(&review, cx.shell);
                    }
                }));
            };
            let result = job.run(&stop, |news| {
                tell(Box::new(move |review, _| {
                    review.hear_of_trials(number, news)
                }));
            });
            tell(Box::new(move |review, shell| {
                match (review.tried_all(number), result) {
                    (Some(counts), Ok(left_out)) => shell.set_status(summary(counts, left_out)),
                    // It stays in view for a user who did something else.
                    (Some(_), Err(problem)) => shell.report_failure(problem),
                    (None, _) => {}
                }
            }));
        };
        let thread = thread::Builder::new()
            .name("try-changes".into())
            .spawn(work);
        let thread = thread.map_err(|error| format!("Cannot start a thread: {error}"))?;
        let mut threads = self.trials.threads.borrow_mut();
        threads.retain(|thread| !thread.is_finished());
        threads.push(thread);
        Ok(())
    }

    /// Stops all runs. The threads end once their folders are deleted.
    pub(super) fn end_trials(&self) -> Vec<JoinHandle<()>> {
        for review in self.reviews.list() {
            review.show_trying(None);
        }
        self.trials.threads.take()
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
