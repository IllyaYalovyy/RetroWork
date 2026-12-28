//! Follows what Git says about the open projects, the file in front and the worktrees
//! under review.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use crossbeam_channel::RecvTimeoutError;
use retrowork_host::{
    RawPath,
    files::Identity,
    once::OnceEach,
    place::Place,
    work::{Cancellation, Link, Lost, Work},
};
use serde::{Deserialize, Serialize};

use super::{
    fresh::Fresh,
    merge::{self, Merge},
    repository::{self, Baseline, Status},
    review::{Reader, Snapshot, Wanted},
    upstream::Upstream,
};

/// How often everything is read. Git does not tell its changes, and other programs work
/// in the same repositories.
const POLL: Duration = Duration::from_secs(2);
/// How long requests are collected. One step of the user can bring several.
const DEBOUNCE: Duration = Duration::from_millis(120);

/// What Git has of the open projects.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Repositories {
    /// The worktree of each project that was read.
    pub(super) projects: BTreeMap<PathBuf, Result<Option<PathBuf>, String>>,
    pub(super) worktrees: BTreeMap<PathBuf, Result<Status, String>>,
    /// What Git left to the user in each worktree.
    pub(super) merges: BTreeMap<PathBuf, Result<Option<Arc<Merge>>, String>>,
    /// How the branch of each worktree differs from the remote one, or why it cannot
    /// be pushed.
    pub(super) upstreams: BTreeMap<PathBuf, Result<Arc<Upstream>, String>>,
}

impl Repositories {
    /// Reads the worktrees of `projects`, with the remote side of their branches as well
    /// if there is what was read `before`.
    pub(super) fn read<'p>(
        place: &Place,
        projects: impl IntoIterator<Item = &'p PathBuf>,
        before: Option<&Self>,
        over: &Cancellation,
    ) -> Self {
        let mut result = Self::default();
        for project in projects {
            let found = repository::discover(place.files(), project);
            let root = found.map(|repo| {
                let repo = repo?;
                let root = repo.workdir().expect("discovered worktree").to_owned();
                if !result.worktrees.contains_key(&root) {
                    result.read_worktree(place, &repo, &root, before, over);
                }
                Some(root)
            });
            let root = root.map_err(|error| format!("{error:?}"));
            result.projects.insert(project.clone(), root);
        }
        result
    }

    fn read_worktree(
        &mut self,
        place: &Place,
        repo: &gix::Repository,
        root: &Path,
        before: Option<&Self>,
        over: &Cancellation,
    ) {
        let status = repository::status(place.files(), repo, over);
        let status = status.map_err(|error| format!("{error:?}"));
        let merge = merge::read(place, repo, status.as_ref().ok());
        (self.merges).insert(root.to_owned(), merge.map(|merge| merge.map(Arc::new)));
        self.worktrees.insert(root.to_owned(), status);
        // Nothing else depends on the remote side, so an error is no matter.
        let upstream = before.and_then(|before| {
            let known = before
                .upstreams
                .get(root)
                .and_then(|known| known.as_deref().ok());
            Upstream::read(repo, known).ok()
        });
        if let Some(upstream) = upstream {
            let upstream = upstream.map(Arc::new).map_err(str::to_owned);
            self.upstreams.insert(root.to_owned(), upstream);
        }
    }

    /// Returns no identities when the scan could not rule out more aliases.
    pub(super) fn linked_files(&self, root: &Path) -> Option<Arc<[Identity]>> {
        let status = self.worktrees.get(root)?.as_ref().ok()?;
        (!status.limited).then(|| status.linked_files.clone())
    }

    pub(super) fn merge(&self, root: &Path) -> Option<&Arc<Merge>> {
        self.merges.get(root)?.as_ref().ok()?.as_ref()
    }

    pub(super) fn upstream(&self, root: &Path) -> Option<&Arc<Upstream>> {
        self.upstreams.get(root)?.as_ref().ok()
    }

    /// The commit that is checked out in the worktree at `root`.
    pub(super) fn checked_out(&self, root: &Path) -> Option<gix::ObjectId> {
        self.worktrees.get(root)?.as_ref().ok()?.commit
    }

    pub(super) fn status_for_project(&self, project: &Path) -> Option<Result<&Status, &str>> {
        match self.projects.get(project)? {
            Ok(Some(root)) => self
                .worktrees
                .get(root)
                .map(|status| status.as_ref().map_err(String::as_str)),
            Ok(None) => None,
            Err(error) => Some(Err(error)),
        }
    }

    pub(super) fn worktree_for_project(&self, project: &Path) -> Option<(&Path, &Status)> {
        let root = self.projects.get(project)?.as_ref().ok()?.as_ref()?;
        let status = self.worktrees.get(root)?.as_ref().ok()?;
        Some((root, status))
    }
}

/// What the window shows of Git.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Interest {
    /// The roots of the open projects.
    pub(super) projects: Vec<PathBuf>,
    /// The file in front, whose lines get marks.
    pub(super) source: Option<RawPath>,
    /// The worktrees under review.
    pub(super) reviews: BTreeMap<PathBuf, Wanted>,
}

/// Asks for all that is new.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Look {
    /// Counts the requests.
    pub(super) number: u64,
    /// What to follow from now on.
    pub(super) interest: Interest,
    /// Whether the window has changed files or an index. Then everything is read now,
    /// and [`What::Looked`] tells the end of that.
    pub(super) again: bool,
}

/// Something that Git says now.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct News {
    /// The number of the last request that came before it was read.
    pub(super) seen: u64,
    pub(super) what: What,
}

/// Each is told when it is new or another one than before.
#[derive(Debug, Serialize, Deserialize)]
pub(super) enum What {
    /// What the lines of the file in front are compared with, or why that cannot be read.
    Source(RawPath, Result<Option<Baseline>, String>),
    /// The worktrees of the open projects.
    Repositories(Arc<Repositories>),
    /// What there is to review in a worktree, after what was told of it last.
    Review(PathBuf, Result<Box<OnceEach<Fresh>>, String>),
    /// Everything was read because the window has changed something, and what is new
    /// was told.
    Looked,
}

/// Watches Git until the window lets go of it.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) struct WatchGit;

impl Work for WatchGit {
    const NAME: &'static str = "watch Git";
    type Request = Look;
    type Event = News;
    /// Why Git is not watched any more.
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Look, News>) -> Self::Answer {
        let mut watch = Watch {
            place,
            link,
            interest: Interest::default(),
            seen: 0,
            again: false,
            next_poll: Instant::now(),
            source: None,
            repositories: Arc::default(),
            knows_projects: true,
            reviews: BTreeMap::new(),
        };
        let requests = link.requests();
        while !link.is_over() {
            let look = if watch.interest == Interest::default() {
                requests.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                requests.recv_deadline(watch.next_poll)
            };
            match look {
                Ok(look) => {
                    let end = Instant::now() + DEBOUNCE;
                    watch.take(look);
                    while let Ok(look) = requests.recv_deadline(end) {
                        watch.take(look);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            watch.read();
        }
        Ok(())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

struct Watch<'a> {
    place: &'a Place,
    link: &'a Link<Look, News>,
    interest: Interest,
    /// The number of the last request.
    seen: u64,
    /// Whether one of the last requests wants everything to be read now.
    again: bool,
    next_poll: Instant,
    /// What was told last of the file in front.
    source: Option<Result<Option<Baseline>, String>>,
    /// What was told last of the projects.
    repositories: Arc<Repositories>,
    /// Whether that was about those that are open now.
    knows_projects: bool,
    reviews: BTreeMap<PathBuf, Followed>,
}

/// A worktree under review.
#[derive(Default)]
struct Followed {
    reader: Reader,
    /// What was told last, and what the window wanted then.
    told: Option<(Wanted, Result<Snapshot, String>)>,
}

impl Watch<'_> {
    /// Turns to what the window shows now. It forgets what it shows no more, so a file or
    /// a review that comes back is told anew.
    fn take(&mut self, look: Look) {
        self.seen = look.number;
        self.again |= look.again;
        if self.interest.source != look.interest.source {
            self.source = None;
        }
        self.knows_projects &= self.interest.projects == look.interest.projects;
        (self.reviews).retain(|root, _| look.interest.reviews.contains_key(root));
        self.interest = look.interest;
    }

    fn tell(&self, what: What) {
        let seen = self.seen;
        self.link.tell(News { seen, what });
    }

    /// Reads what can have changed, and tells what has.
    fn read(&mut self) {
        let again = std::mem::take(&mut self.again);
        let is_due = again || Instant::now() >= self.next_poll;
        if is_due || self.source.is_none() {
            self.read_source();
        }
        if is_due || !self.knows_projects {
            self.read_repositories();
        }
        self.read_reviews(is_due);
        if again && !self.link.is_over() {
            self.tell(What::Looked);
        }
    }

    fn read_source(&mut self) {
        let Some(path) = &self.interest.source else {
            return;
        };
        let read = repository::baseline(self.place.files(), path);
        let read = read.map_err(|error| format!("{error:?}"));
        if self.source.as_ref() != Some(&read) {
            self.tell(What::Source(path.clone(), read.clone()));
            self.source = Some(read);
        }
    }

    fn read_repositories(&mut self) {
        let before = Some(&*self.repositories);
        let over = self.link.over();
        let read = Repositories::read(self.place, &self.interest.projects, before, over);
        self.next_poll = Instant::now() + POLL;
        if self.link.is_over() {
            return;
        }
        let is_known = std::mem::replace(&mut self.knows_projects, true);
        if !is_known || *self.repositories != read {
            self.repositories = Arc::new(read);
            self.tell(What::Repositories(Arc::clone(&self.repositories)));
        }
    }

    fn read_reviews(&mut self, is_due: bool) {
        let wanted_before = |root| {
            let (wanted, _) = self.reviews.get(root)?.told.as_ref()?;
            Some(wanted)
        };
        let reviews: Vec<_> = (self.interest.reviews.iter())
            .filter(|(root, wanted)| is_due || wanted_before(*root) != Some(*wanted))
            .collect();
        // A review also works in a worktree without an open project.
        let known = &self.repositories;
        let others = (reviews.iter().map(|(root, _)| *root))
            .filter(|root| !known.worktrees.contains_key(*root));
        let others = Repositories::read(self.place, others, None, self.link.over());
        for (root, wanted) in reviews {
            if self.link.is_over() {
                return;
            }
            let has_project = known.worktrees.contains_key(root);
            let read = if has_project { &**known } else { &others };
            let followed = self.reviews.entry(root.clone()).or_default();
            let files = self.place.files();
            let read = match read.worktrees.get(root) {
                Some(Ok(status)) => {
                    let merge = read.merge(root);
                    (followed.reader).read(files, root, status, merge, wanted)
                }
                Some(Err(error)) => Err(error.clone()),
                None => Err("There is no Git worktree here".into()),
            };
            let next = (wanted.clone(), read);
            if followed.told.as_ref() != Some(&next) {
                let last = (followed.told.as_ref()).and_then(|(_, told)| told.as_ref().ok());
                let fresh = (next.1.clone()).map(|next| Box::new(OnceEach(Fresh::new(next, last))));
                let what = What::Review(root.clone(), fresh);
                let seen = self.seen;
                self.link.tell(News { seen, what });
                followed.told = Some(next);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crossbeam_channel::Receiver;
    use retrowork_host::work::{Handle, Told};

    use super::*;
    use crate::git::{
        repository::{
            Kind,
            tests::{begin, git, init, place},
        },
        review::Snapshot,
    };

    /// A window that follows Git.
    struct Window {
        requests: Handle<Look>,
        told: Receiver<Told<News, Result<(), String>>>,
        number: u64,
        interest: Interest,
    }

    impl Window {
        fn new() -> Self {
            let (requests, told) = begin(&place(), WatchGit);
            Self {
                requests,
                told,
                number: 0,
                interest: Interest::default(),
            }
        }

        fn look(&mut self, again: bool) {
            self.number += 1;
            assert!(self.requests.send(Look {
                number: self.number,
                interest: self.interest.clone(),
                again,
            }));
        }

        fn next(&self) -> What {
            match self.told.recv_timeout(Duration::from_secs(20)) {
                Ok(Told::Event(News { seen, what })) => {
                    assert!(seen <= self.number);
                    if matches!(what, What::Looked) {
                        assert_eq!(seen, self.number);
                    }
                    what
                }
                other => panic!("Git is not followed any more: {other:?}"),
            }
        }

        /// Has everything read again, and returns what is new.
        fn look_again(&mut self) -> Vec<What> {
            self.look(true);
            let news = std::iter::from_fn(|| Some(self.next()));
            news.take_while(|what| !matches!(what, What::Looked))
                .collect()
        }
    }

    /// A worktree with two files whose last commit has other texts.
    fn worktree(folder: &tempfile::TempDir) -> PathBuf {
        let root = folder.path().canonicalize().unwrap();
        init(&root);
        for name in ["a.txt", "b.txt"] {
            fs::write(root.join(name), "one\n").unwrap();
        }
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "Base"]);
        for name in ["a.txt", "b.txt"] {
            fs::write(root.join(name), "two\n").unwrap();
        }
        root
    }

    #[test]
    fn what_is_new_is_told_once_and_the_window_learns_when_all_was_read() {
        let folder = tempfile::tempdir().unwrap();
        let root = worktree(&folder);
        let mut window = Window::new();
        window.interest.projects = vec![root.clone()];
        window.interest.source = Some(root.join("a.txt").into());
        // The text that `a.txt` is compared with, and its state in the worktree.
        let state_of = |news: &[What]| {
            let [mut text, mut state] = [None, None];
            for what in news {
                match what {
                    What::Source(path, Ok(Some(baseline))) => {
                        assert_eq!(**path, *root.join("a.txt"));
                        text = Some(baseline.text.to_string());
                    }
                    What::Repositories(read) => {
                        let status = read.worktrees[&root].as_ref().unwrap();
                        let file = &status.files[Path::new("a.txt")];
                        state = Some(format!("{:?} {:?}", file.staged, file.unstaged));
                    }
                    other => panic!("nobody asked for {other:?}"),
                }
            }
            (text.unwrap(), state.unwrap())
        };
        let state = |text: &str, staged: Option<Kind>, unstaged: Option<Kind>| {
            (text.to_owned(), format!("{staged:?} {unstaged:?}"))
        };
        let news = window.look_again();
        assert_eq!(news.len(), 2);
        assert_eq!(state_of(&news), state("one\n", None, Some(Kind::Modified)));
        assert!(window.look_again().is_empty());

        git(&root, &["add", "a.txt"]);
        let news = window.look_again();
        assert_eq!(state_of(&news), state("two\n", Some(Kind::Modified), None));

        // Another file in front is told at once, and the worktree is as it was.
        window.interest.source = Some(root.join("b.txt").into());
        window.look(false);
        assert!(
            matches!(window.next(), What::Source(path, Ok(Some(_))) if path.ends_with("b.txt"))
        );
        // The same projects are new again after others.
        window.interest.projects.clear();
        window.look(false);
        assert!(matches!(window.next(), What::Repositories(read) if read.projects.is_empty()));
        window.interest.projects.push(root.clone());
        window.look(false);
        assert!(
            matches!(window.next(), What::Repositories(read) if read.projects.contains_key(&root))
        );
    }

    #[test]
    fn a_review_is_told_in_full_once_and_then_what_changed_in_it() {
        let folder = tempfile::tempdir().unwrap();
        let root = worktree(&folder);
        let nowhere = root.join("nowhere");
        let mut window = Window::new();
        window.interest.reviews = [&root, &nowhere]
            .map(|root| (root.clone(), Wanted::default()))
            .into();
        let review = |news: Vec<What>| {
            let mut reviews = news.into_iter().filter_map(|what| match what {
                What::Review(of, read) if of == root => Some(read.unwrap().0),
                _ => None,
            });
            let review = reviews.next().expect("the review is told");
            assert!(reviews.next().is_none(), "it is told once");
            review
        };
        let texts = |snapshot: &Snapshot| -> Vec<_> {
            let texts = snapshot.commit.iter().map(|file| file.working.clone());
            texts.map(|text| text.unwrap().to_string()).collect()
        };

        let news = window.look_again();
        assert!(news.iter().any(|what| {
            matches!(what, What::Review(of, Err(reason))
                if *of == nowhere && reason == "There is no Git worktree here")
        }));
        let first = review(news).complete(None).expect("all of it is there");
        assert_eq!(texts(&first), ["two\n", "two\n"]);

        fs::write(root.join("b.txt"), "three\n").unwrap();
        let fresh = review(window.look_again());
        assert_eq!(fresh.clone().complete(None), None, "only one file is new");
        let second = fresh.complete(Some(&first)).unwrap();
        assert_eq!(texts(&second), ["two\n", "three\n"]);
        assert!(Arc::ptr_eq(&first.commit[0], &second.commit[0]));

        // A review that was closed and opened again knows nothing.
        let wanted = std::mem::take(&mut window.interest.reviews);
        window.look(false);
        window.interest.reviews = wanted;
        assert!(review(window.look_again()).complete(None).is_some());
    }
}
