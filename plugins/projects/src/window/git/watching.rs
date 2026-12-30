//! Follows Git: says what the window shows of it, and takes the news.

use std::path::PathBuf;

use retrowork_host::work::Told;

use super::*;
use crate::git::{
    fresh::Fresh,
    review::Snapshot,
    watch::{Interest, Look, News, WatchGit, What},
};

/// What the window and the work that watches Git have told each other.
#[derive(Default)]
pub(super) struct Watching {
    running: Option<Running<Look>>,
    /// The number of the last request, and what it asked to follow.
    number: u64,
    interest: Interest,
    /// Whether the window has changed something since.
    again: bool,
    /// The first request with the projects that are open now. What was read before is
    /// about others.
    projects_since: u64,
    /// The worktrees under review.
    reviews: BTreeMap<PathBuf, Followed>,
    /// Counts what was told about them.
    told: u64,
}

/// A worktree under review.
#[derive(Default)]
struct Followed {
    /// The first request for it. What was read before is about an earlier review.
    since: u64,
    last: Option<Read>,
}

/// What there is to review in a worktree.
pub(super) struct Read {
    /// Tells it from what was read before.
    pub(super) number: u64,
    /// The last request that came before it was read.
    pub(super) seen: u64,
    pub(super) result: Result<Snapshot, String>,
}

impl Watching {
    /// What was read last of the worktree at `root`.
    pub(super) fn read(&self, root: &Path) -> Option<&Read> {
        self.reviews.get(root)?.last.as_ref()
    }

    /// The request for all that is new about `interest`.
    fn next(&mut self, interest: Interest) -> Look {
        self.number += 1;
        if self.interest.projects != interest.projects {
            self.projects_since = self.number;
        }
        (self.reviews).retain(|root, _| interest.reviews.contains_key(root));
        for root in interest.reviews.keys() {
            if !self.reviews.contains_key(root) {
                let followed = Followed {
                    since: self.number,
                    last: None,
                };
                self.reviews.insert(root.clone(), followed);
            }
        }
        self.interest = interest.clone();
        Look {
            number: self.number,
            interest,
            again: std::mem::take(&mut self.again),
        }
    }

    /// Takes what is new in the worktree at `root` since it was read last.
    fn take_review(&mut self, seen: u64, root: &Path, fresh: Result<Fresh, String>) {
        let Some(followed) = self.reviews.get_mut(root) else {
            return;
        };
        if seen < followed.since {
            return;
        }
        let last = followed.last.take().and_then(|last| last.result.ok());
        let result = fresh.and_then(|fresh| {
            (fresh.complete(last.as_ref()))
                .ok_or_else(|| "Some changes got lost. Close the review and open it again.".into())
        });
        self.told += 1;
        followed.last = Some(Read {
            number: self.told,
            seen,
            result,
        });
    }

    /// Takes note that everything is still as it was told last.
    fn look_ended(&mut self, seen: u64) {
        for followed in self.reviews.values_mut() {
            if let Some(last) = &mut followed.last {
                self.told += 1;
                (last.number, last.seen) = (self.told, seen);
            }
        }
    }
}

impl Git {
    /// Has everything read again after this turn, because the window has changed a file
    /// or an index. Returns the number of the request for that.
    pub(super) fn look_again(&self) -> u64 {
        let mut watching = self.watching.borrow_mut();
        watching.again = true;
        watching.number + 1
    }

    /// The same after a write to an index. What was read before that is not taken for its
    /// result.
    pub(super) fn count_write(&self) -> u64 {
        let number = self.look_again();
        self.written.set(number);
        number
    }

    /// Asks for all that is new about what the window shows now, if that is something
    /// else than before.
    pub(super) fn follow_git(&self, cx: &mut CommandContext<'_>) {
        let source = cx.shell.active_document().and_then(|document| {
            document.provider.session()?;
            document.backing_file().map(RawPath::from)
        });
        let projects = self.workspace.open_projects().into_iter();
        let interest = Interest {
            projects: projects.map(|project| project.root).collect(),
            source,
            reviews: self.wanted_reviews(cx),
        };
        let mut watching = self.watching.borrow_mut();
        if watching.interest == interest && !watching.again {
            return;
        }
        if !(watching.running.as_ref()).is_some_and(Running::is_running) {
            watching.reviews.clear();
            watching.running = Some(self.watch());
        }
        let look = watching.next(interest);
        if let Some(running) = &watching.running {
            running.send(look);
        }
    }

    fn watch(&self) -> Running<Look> {
        self.host.start(WatchGit, |told, cx| {
            let Some(git) = cx.services.get::<Git>() else {
                return;
            };
            match told {
                Told::Event(news) => git.take_news(news, cx),
                // The next request starts another one.
                Told::Ended(answer) => {
                    if let Err(reason) = answer {
                        let message = format!("Changes in Git are not noticed any more: {reason}");
                        cx.shell.report_failure(message);
                    }
                }
            }
        })
    }

    fn take_news(&self, News { seen, what }: News, cx: &mut CommandContext<'_>) {
        match what {
            What::Source(path, read) => self.take_baseline(&path, read, cx),
            What::Repositories(repositories) => {
                if seen < self.watching.borrow().projects_since {
                    return;
                }
                self.retain_commit_drafts(&repositories);
                self.repositories.replace(repositories);
                self.wishes.borrow_mut().settled(seen);
            }
            What::Review(root, fresh) => {
                let fresh = fresh.map(|fresh| fresh.0);
                (self.watching.borrow_mut()).take_review(seen, &root, fresh);
            }
            What::Looked => {
                self.wishes.borrow_mut().settled(seen);
                self.watching.borrow_mut().look_ended(seen);
            }
        }
    }
}
