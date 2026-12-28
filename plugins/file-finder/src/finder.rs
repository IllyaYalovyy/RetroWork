//! Finds files of the open projects by their names.
//!
//! The list of the files and the matcher are beside the files, in the work [`FindFiles`].
//! The window tells it what to look for and gets the best matches, so nothing there waits
//! for the files or for Nucleo. Requests that arrive while something is read are joined:
//! only the newest projects and the newest text count.

use crate::catalog::{Candidate, Catalog, Limits, Roots, concerns_a_project};
use crossbeam_channel::{Receiver, after, bounded, never, select};
use notify::{Event, EventKind};
use nucleo::{
    Matcher, Nucleo,
    pattern::{CaseMatching, Normalization},
};
use retrowork_host::{
    RawPath,
    files::Files,
    place::Place,
    work::{Link, Lost, Work},
};
use retrowork_projects::OpenProject;
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    cmp::Reverse,
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// Most matches told per query.
pub(crate) const RESULT_LIMIT: usize = 200;
/// Longest query used, in characters.
const MAX_QUERY: usize = 1024;
/// How long a change waits for others before it is applied, so that a burst
/// of them is applied once.
const DEBOUNCE: Duration = Duration::from_millis(100);
/// How often a running match is looked at when nothing tells about it.
const MATCH_POLL: Duration = Duration::from_millis(16);
/// Most changed paths remembered; more mean a full rescan.
const MAX_CHANGED_PATHS: usize = 10_000;

/// A file that matches a query.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Found {
    pub file: Candidate,
    /// Which characters of its path match, in order. Higher positions belong to
    /// the name of its project, which follows the path after a space.
    pub letters: Vec<usize>,
}

/// What was found.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Results {
    /// How many requests this takes into account, counted from the first one.
    pub answers: u64,
    pub files: Vec<Found>,
    pub total: u32,
    pub matched: u32,
    /// Whether these are the files used last, because nothing is searched for.
    pub recent: bool,
    pub truncated: bool,
    pub errors: Vec<String>,
}

/// Finds files of projects by their names, as often as the window asks, until it ends
/// this. New results come also when the files have changed.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct FindFiles {
    pub limits: Limits,
}

/// What [`FindFiles`] is asked for.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum Ask {
    /// Lists the files of exactly these projects, with generated ones if that is set.
    Projects(Vec<OpenProject>, bool),
    /// Reads every project again, recovering from changes that were never reported.
    Refresh,
    /// Finds this text. Smart case applies.
    Text(String),
    /// Forgets the text. The answer has those of these files that still exist, or all
    /// files if there are none. In later answers they come before the files that match
    /// as well as they do.
    StartOver(Vec<RawPath>),
}

/// The window's end of [`FindFiles`]. The work ends when this is dropped.
pub(crate) struct Finder {
    /// Hands a request to the work, unless that has ended.
    send: Box<dyn Fn(Ask) -> bool>,
    asked: Cell<u64>,
    projects: RefCell<(Vec<OpenProject>, bool)>,
    text: RefCell<String>,
}

impl Finder {
    pub fn new(send: impl Fn(Ask) -> bool + 'static) -> Self {
        Self {
            send: Box::new(send),
            asked: Cell::new(0),
            projects: RefCell::default(),
            text: RefCell::default(),
        }
    }

    fn ask(&self, ask: Ask) {
        if (self.send)(ask) {
            self.asked.set(self.asked.get() + 1);
        }
    }

    /// Whether these are the results of all that was asked for.
    pub fn is_answered_by(&self, results: &Results) -> bool {
        results.answers == self.asked.get()
    }

    /// Sets the open projects. Does nothing when nothing changed, so it can
    /// be called on every render.
    pub fn set_projects(&self, projects: Vec<OpenProject>, include_generated: bool) {
        let wanted = (projects, include_generated);
        if *self.projects.borrow() != wanted {
            self.projects.replace(wanted.clone());
            self.ask(Ask::Projects(wanted.0, wanted.1));
        }
    }

    /// Reads every project again.
    pub fn refresh(&self) {
        self.ask(Ask::Refresh);
    }

    /// Finds a text, of which only so much counts as somebody would type.
    pub fn query(&self, text: &str) {
        let text: String = text.chars().take(MAX_QUERY).collect();
        if *self.text.borrow() != text {
            self.text.replace(text.clone());
            self.ask(Ask::Text(text));
        }
    }

    /// Forgets the text. The files of `recent`, the last one first, come first from now on.
    pub fn start_over(&self, recent: Vec<RawPath>) {
        self.text.take();
        self.ask(Ask::StartOver(recent));
    }
}

impl Work for FindFiles {
    const NAME: &'static str = "find files by name";
    type Request = Ask;
    type Event = Results;
    /// Why nothing is found any more.
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Ask, Results>) -> Self::Answer {
        let (wake, woken) = bounded(1);
        let changes = Arc::new(Mutex::new(Changes::default()));
        let roots = Roots::default();
        let paths = nucleo::Config::DEFAULT.match_paths();
        let matcher = {
            let wake = wake.clone();
            let wake = move || {
                let _ = wake.try_send(());
            };
            Nucleo::new(paths.clone(), Arc::new(wake), Some(1), 1)
        };
        let files = place.files();
        let watcher = {
            let (roots, changes) = (Arc::clone(&roots), Arc::clone(&changes));
            files.watcher(Box::new(move |event| {
                record(&roots, &changes, event);
                let _ = wake.try_send(());
            }))
        };
        let problem = watcher.as_ref().err().map(ToString::to_string);
        let mut catalog = Catalog::new(
            Files::clone(files),
            self.limits,
            matcher,
            watcher.ok(),
            roots,
        );
        if let Some(problem) = problem {
            catalog.note(format!("Changes are not tracked: {problem}"));
        }
        let mut search = Search {
            link,
            asked: RefCell::default(),
            catalog,
            changes,
            marker: Matcher::new(paths),
            applied: 0,
            refreshes: 0,
            text: String::new(),
            is_matching: false,
            revision: 0,
            told: None,
        };
        while search.wait(&woken) {
            if search.read() {
                search.answer();
            }
        }
        Ok(())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// All that the window has asked for, as it counts now.
#[derive(Default)]
struct Asked {
    /// How many requests there were.
    count: u64,
    projects: Vec<OpenProject>,
    include_generated: bool,
    /// Another number when the projects are others or are to be read again. Then a
    /// read that goes on is of no use.
    generation: u64,
    refreshes: u64,
    text: String,
    recent: Vec<RawPath>,
    /// Whether the user has just begun to search.
    is_begun: bool,
}

impl Asked {
    fn take(&mut self, ask: Ask) {
        self.count += 1;
        match ask {
            Ask::Projects(projects, include_generated) => {
                self.projects = projects;
                self.include_generated = include_generated;
                self.generation += 1;
            }
            Ask::Refresh => {
                self.refreshes += 1;
                self.generation += 1;
            }
            Ask::Text(text) => self.text = text,
            Ask::StartOver(recent) => {
                self.text.clear();
                self.recent = recent;
                self.is_begun = true;
            }
        }
    }
}

struct Search<'a> {
    link: &'a Link<Ask, Results>,
    asked: RefCell<Asked>,
    catalog: Catalog,
    /// What the files tell about themselves.
    changes: Arc<Mutex<Changes>>,
    /// Finds the letters that match.
    marker: Matcher,
    /// Which generation of requests the catalog is for.
    applied: u64,
    refreshes: u64,
    /// The text that the matcher looks for.
    text: String,
    is_matching: bool,
    /// Another number whenever the list may be another one.
    revision: u64,
    /// The requests and the list that the last results were for.
    told: Option<(u64, u64)>,
}

impl Search<'_> {
    /// Waits until there may be something to do. Returns false once the window has ended
    /// this.
    fn wait(&mut self, woken: &Receiver<()>) -> bool {
        let pause = if self.asked.get_mut().generation != self.applied {
            Some(Duration::ZERO)
        } else if self.is_matching {
            Some(MATCH_POLL)
        } else {
            lock(&self.changes).due_in()
        };
        select! {
            recv(self.link.requests()) -> ask => match ask {
                Ok(ask) => self.asked.get_mut().take(ask),
                Err(_) => return false,
            },
            recv(woken) -> _ => {}
            recv(pause.map_or_else(never, after)) -> _ => {}
        }
        !self.link.is_over()
    }

    /// Has the list say what is asked for and what the files are now. Returns false when
    /// a newer request makes that useless, and then it is still to be done.
    fn read(&mut self) -> bool {
        let (link, asked) = (self.link, &self.asked);
        let take_all = || {
            let mut asked = asked.borrow_mut();
            link.requests().try_iter().for_each(|ask| asked.take(ask));
        };
        take_all();
        let generation = asked.borrow().generation;
        let is_useless = || {
            take_all();
            link.is_over() || asked.borrow().generation != generation
        };
        if self.applied != generation {
            let (projects, include_generated) = {
                let asked = asked.borrow();
                (asked.projects.clone(), asked.include_generated)
            };
            if !(self.catalog).set_projects(&projects, include_generated, &is_useless) {
                return false;
            }
            self.applied = generation;
        }
        let refreshes = asked.borrow().refreshes;
        let mut changes = lock(&self.changes).take_due();
        let is_read_again = refreshes != self.refreshes || changes.lost || changes.rescan;
        if is_read_again {
            if !self.catalog.rescan(&is_useless) {
                changes.rescan = true;
                lock(&self.changes).restore(changes);
                return false;
            }
            if changes.lost {
                self.catalog.note_lost();
            }
            self.refreshes = refreshes;
        } else if !changes.paths.is_empty() {
            self.catalog.apply_changes(&changes.paths, &is_useless);
            if is_useless() {
                lock(&self.changes).restore(changes);
                return false;
            }
        }
        if self.catalog.flush() || is_read_again {
            self.revision += 1;
        }
        true
    }

    /// Tells what matches as soon as that is known, unless the window knows it. So what
    /// changes nothing, such as events of other files, does not make it draw again.
    fn answer(&mut self) {
        let asked = self.asked.get_mut();
        if self.text != asked.text {
            self.catalog.matcher().pattern.reparse(
                0,
                &asked.text,
                CaseMatching::Smart,
                Normalization::Smart,
                false,
            );
            self.text.clone_from(&asked.text);
        }
        self.is_matching = self.catalog.matcher().tick(0).running;
        let now = (asked.count, self.revision);
        if self.is_matching || self.told == Some(now) {
            return;
        }
        self.link.tell(Results {
            answers: asked.count,
            ..results(&mut self.catalog, &asked.recent, &mut self.marker)
        });
        self.told = Some(now);
        if std::mem::take(&mut asked.is_begun) && !self.catalog.is_followed() {
            // The files can have changed since the user searched last.
            lock(&self.changes).read_again();
        }
    }
}

/// What the files have told and the list does not have yet.
#[derive(Default)]
struct Changes {
    paths: BTreeSet<PathBuf>,
    /// Some changes may be missing, so everything must be read again.
    lost: bool,
    /// Everything must be read again, though no change was lost.
    rescan: bool,
    /// When the oldest unapplied change arrived.
    since: Option<Instant>,
}

impl Changes {
    fn touch(&mut self) {
        self.since.get_or_insert_with(Instant::now);
    }

    fn lose(&mut self) {
        self.lost = true;
        self.touch();
    }

    fn read_again(&mut self) {
        self.rescan = true;
        self.touch();
    }

    /// Remembers a changed path, or that too many changed to remember.
    fn add(&mut self, path: PathBuf) {
        if self.paths.contains(&path) {
            return;
        }
        if self.paths.len() >= MAX_CHANGED_PATHS {
            self.lose();
        } else {
            self.paths.insert(path);
            self.touch();
        }
    }

    /// How long until the changes may be applied; `None` when there are none.
    fn due_in(&self) -> Option<Duration> {
        self.since
            .map(|since| (since + DEBOUNCE).saturating_duration_since(Instant::now()))
    }

    /// Takes the changes once they have waited long enough.
    fn take_due(&mut self) -> Self {
        if self.due_in() == Some(Duration::ZERO) {
            std::mem::take(self)
        } else {
            Self::default()
        }
    }

    /// Gives back changes that could not be applied.
    fn restore(&mut self, unapplied: Self) {
        for path in unapplied.paths {
            self.add(path);
        }
        self.lost |= unapplied.lost;
        self.rescan |= unapplied.rescan;
        self.touch();
    }
}

/// Remembers the paths a watcher reported that concern an open project, and
/// that some were missed when it reports an error or too many paths. Opening
/// or reading a file is not a change. Events for other files, such as those of
/// a busy parent directory, cost nothing and never cause a rescan.
fn record(roots: &Roots, changes: &Mutex<Changes>, event: notify::Result<Event>) {
    let roots = lock(roots);
    let mut changes = lock(changes);
    match event {
        Err(_) => changes.lose(),
        Ok(event) if matches!(event.kind, EventKind::Access(_)) => {}
        Ok(event) => {
            if event.need_rescan() {
                changes.lose();
            }
            for path in event.paths {
                if concerns_a_project(&roots, &path) {
                    changes.add(path);
                }
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the matcher found. `marker` finds the letters that match. Of equally
/// good matches the files used last come first, then those with short paths.
fn results(catalog: &mut Catalog, recent: &[RawPath], marker: &mut Matcher) -> Results {
    let recent: Vec<_> = (recent.iter())
        .filter_map(|path| catalog.file(path))
        .collect();
    let mut results = Results {
        truncated: catalog.truncated(),
        errors: catalog.errors(),
        ..Results::default()
    };
    let snapshot = catalog.matcher().snapshot();
    results.total = snapshot.item_count();
    let pattern = snapshot.pattern().column_pattern(0);
    if pattern.atoms.is_empty() && !recent.is_empty() {
        results.recent = true;
        results.matched = recent.len() as u32;
        let found = recent.into_iter().map(|file| Found {
            file,
            letters: Vec::new(),
        });
        results.files = found.collect();
        return results;
    }
    results.matched = snapshot.matched_item_count();
    let mut found: Vec<_> = snapshot
        .matched_items(..results.matched.min(RESULT_LIMIT as u32))
        .map(|item| {
            let mut letters = Vec::new();
            let score = pattern.indices(item.matcher_columns[0].slice(..), marker, &mut letters);
            letters.sort_unstable();
            letters.dedup();
            let used = recent.iter().position(|file| file == item.data);
            let found = Found {
                file: item.data.clone(),
                letters: letters.into_iter().map(|letter| letter as usize).collect(),
            };
            ((Reverse(score), used.unwrap_or(usize::MAX)), found)
        })
        .collect();
    found.sort_by_cached_key(|(rank, Found { file, .. })| {
        let length = file.relative.as_os_str().len();
        (*rank, length, file.relative.clone(), file.project.clone())
    });
    results.files = found.into_iter().map(|(_, found)| found).collect();
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, AccessMode, CreateKind, ModifyKind, RemoveKind};
    use retrowork_host::{
        files::{Access, Guarded, Memory},
        work::{Told, Works},
    };
    use std::{
        fs,
        path::Path,
        sync::{
            atomic::{AtomicUsize, Ordering::Relaxed},
            mpsc,
        },
    };

    const SOON: Duration = Duration::from_secs(20);

    fn project(root: impl Into<PathBuf>, name: &str) -> OpenProject {
        OpenProject {
            dependencies: Vec::new(),
            name: name.into(),
            root: root.into(),
            generated: vec!["generated".into()],
        }
    }

    fn write(files: &Files, path: &str) {
        let path = Path::new(path);
        files.create_dir_all(path.parent().unwrap()).unwrap();
        files.write(path, b"source").unwrap();
    }

    /// Files in memory at these paths.
    fn files(paths: &[&str]) -> Files {
        let files: Files = Arc::new(Memory::new());
        paths.iter().for_each(|path| write(&files, path));
        files
    }

    /// The work as a window has it.
    struct Started {
        finder: Finder,
        place: Place,
        told: mpsc::Receiver<Told<Results, Result<(), String>>>,
    }

    impl Started {
        fn new(files: &Files, limits: Limits) -> Self {
            let mut works = Works::default();
            works.add::<FindFiles>();
            let place = Place::without_programs(Arc::clone(files), works);
            let (tell, told) = mpsc::channel();
            let tell = move |news| tell.send(news).is_ok();
            let handle = place.start(FindFiles { limits }, Arc::new(tell)).unwrap();
            Self {
                finder: Finder::new(move |ask| handle.send(ask)),
                place,
                told,
            }
        }

        /// The next results that are told.
        fn next(&self) -> Results {
            match self.told.recv_timeout(SOON).unwrap() {
                Told::Event(results) => results,
                Told::Ended(ended) => panic!("ended with {ended:?}"),
            }
        }

        /// The next results that answer everything and pass the test.
        fn until(&self, is_it: impl Fn(&Results) -> bool) -> Results {
            loop {
                let results = self.next();
                if self.finder.is_answered_by(&results) && is_it(&results) {
                    return results;
                }
            }
        }

        /// Lets the files change and gives the results that follow.
        fn after(&self, change: impl FnOnce()) -> Results {
            change();
            self.next()
        }

        /// Fails if something is told, for longer than it takes to notice a change.
        fn is_quiet(&self) {
            let told = self.told.recv_timeout(5 * DEBOUNCE);
            assert!(told.is_err(), "{told:?}");
        }
    }

    fn paths(results: &Results) -> Vec<String> {
        let path = |found: &Found| found.file.relative.display().to_string();
        results.files.iter().map(path).collect()
    }

    #[test]
    fn only_what_is_new_is_told() {
        let files = files(&["/p/file.rs"]);
        let search = Started::new(&files, Limits::default());
        search
            .finder
            .set_projects(vec![project("/p", "alpha")], false);
        assert_eq!(search.until(|_| true).total, 1);
        // A file that comes and goes leaves the list as it is.
        write(&files, "/p/ghost.rs");
        files.remove_file(Path::new("/p/ghost.rs")).unwrap();
        search.is_quiet();
        let later = search.after(|| write(&files, "/p/later.rs"));
        assert_eq!((later.answers, later.total), (1, 2));
        search.finder.refresh();
        assert_eq!(search.next().answers, 2);
        search.is_quiet();
    }

    #[test]
    fn reaching_a_bound_during_an_update_is_told_without_a_new_query() {
        let files = files(&["/p/a.rs", "/p/b.rs"]);
        let limits = Limits {
            entries: 100,
            path_bytes: "a.rs".len() + "b.rs".len(),
        };
        let search = Started::new(&files, limits);
        search
            .finder
            .set_projects(vec![project("/p", "alpha")], false);
        let complete = search.until(|_| true);
        assert!(!complete.truncated);
        let limited = search.after(|| write(&files, "/p/c.rs"));
        assert!(limited.truncated);
        assert_eq!((limited.total, limited.files), (2, complete.files));
    }

    #[test]
    fn rules_above_a_project_count_and_its_neighbours_do_not() {
        let files = files(&["/work/crate/private.rs", "/work/crate/public.rs"]);
        let rules = Path::new("/work/.gitignore");
        files.write(rules, b"private.rs\n").unwrap();
        let search = Started::new(&files, Limits::default());
        let projects = vec![project("/work/crate", "crate")];
        search.finder.set_projects(projects, false);
        assert_eq!(search.until(|_| true).total, 1);
        write(&files, "/work/notes.txt");
        search.is_quiet();
        let shown = search.after(|| files.write(rules, b"").unwrap());
        assert_eq!((shown.total, shown.errors.len()), (2, 0));
    }

    fn modified(path: impl Into<PathBuf>) -> Event {
        Event::new(EventKind::Modify(ModifyKind::Any)).add_path(path.into())
    }

    #[test]
    fn events_that_concern_no_project_are_dropped_before_they_are_counted() {
        let roots: Roots = Arc::new(Mutex::new(vec!["/work/crate".into()]));
        let changes = Mutex::new(Changes::default());
        // More than are remembered.
        for n in 0..MAX_CHANGED_PATHS + 10 {
            record(&roots, &changes, Ok(modified(format!("/work/other{n}"))));
        }
        assert!(lock(&changes).due_in().is_none());
        record(&roots, &changes, Ok(modified("/work/.gitignore")));
        assert_eq!(lock(&changes).paths.len(), 1);
        for n in 0..MAX_CHANGED_PATHS {
            assert!(!lock(&changes).lost);
            record(&roots, &changes, Ok(modified(format!("/work/crate/{n}"))));
        }
        assert!(lock(&changes).lost);
    }

    #[test]
    fn opening_and_reading_files_is_not_a_change() {
        let roots: Roots = Arc::new(Mutex::new(vec!["/p".into()]));
        let changes = Mutex::new(Changes::default());
        let event = |kind| Ok(Event::new(kind).add_path("/p/src/a.rs".into()));
        for kind in [
            EventKind::Access(AccessKind::Open(AccessMode::Any)),
            EventKind::Access(AccessKind::Close(AccessMode::Read)),
            EventKind::Access(AccessKind::Any),
        ] {
            record(&roots, &changes, event(kind));
        }
        assert!(lock(&changes).due_in().is_none());
        for kind in [
            EventKind::Create(CreateKind::File),
            EventKind::Modify(ModifyKind::Any),
            EventKind::Remove(RemoveKind::File),
        ] {
            record(&roots, &changes, event(kind));
        }
        assert_eq!(lock(&changes).paths.len(), 1, "one path");
        // A report that events were dropped is a loss; a repeated path is not.
        let overflow = Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        assert!(!lock(&changes).lost);
        record(&roots, &changes, Ok(overflow));
        assert!(lock(&changes).lost);
        let changes = Mutex::new(Changes::default());
        record(&roots, &changes, Err(notify::Error::generic("overflow")));
        assert!(lock(&changes).lost);
    }

    #[test]
    fn a_repeated_path_does_not_overflow_the_queue() {
        let mut changes = Changes::default();
        for n in 0..MAX_CHANGED_PATHS {
            changes.add(PathBuf::from(format!("/p/{n}")));
        }
        changes.add(PathBuf::from("/p/0"));
        assert!(!changes.lost);
        changes.add(PathBuf::from("/p/new"));
        assert!(changes.lost);
    }

    #[test]
    fn a_quiet_project_does_no_work_however_its_files_are_read() {
        let folder = tempfile::tempdir().unwrap();
        let parent = folder.path().canonicalize().unwrap();
        fs::create_dir_all(parent.join("crate/src")).unwrap();
        for (name, text) in [
            ("crate/src/a.rs", "source"),
            ("crate/private.rs", "source"),
            (".gitignore", "private.rs\n"),
            ("crate/.gitignore", "none.rs\n"),
        ] {
            fs::write(parent.join(name), text).unwrap();
        }
        let guard = Guarded::disk();
        let search = Started::new(&(Arc::new(guard.clone()) as Files), Limits::default());
        let projects = vec![project(parent.join("crate"), "crate")];
        search.finder.set_projects(projects, false);
        assert_eq!(search.until(|_| true).total, 2);
        let uses = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&uses);
        guard.set_guard(move |_, _| {
            count.fetch_add(1, Relaxed);
            Ok(())
        });
        // Everything that it reads, read again from outside.
        for _ in 0..3 {
            for name in ["crate/src/a.rs", ".gitignore", "crate/.gitignore"] {
                fs::read_to_string(parent.join(name)).unwrap();
            }
            assert_eq!(fs::read_dir(parent.join("crate/src")).unwrap().count(), 1);
        }
        search.is_quiet();
        assert_eq!(uses.load(Relaxed), 0);
        // Real changes are still followed, also those of a rule above the project.
        let shown = search.after(|| fs::write(parent.join(".gitignore"), "").unwrap());
        assert_eq!(shown.total, 3);
    }

    #[test]
    fn an_update_that_a_newer_request_ends_is_done_later() {
        let mut changes = Changes::default();
        changes.add(PathBuf::from("/p/a"));
        changes.read_again();
        let mut queue = Changes::default();
        queue.restore(changes);
        assert!(queue.rescan && !queue.lost && queue.paths.len() == 1);
        assert!(queue.due_in().is_some());

        let guard = Guarded::new(files(&["/p/a.rs", "/q/b.rs"]), |_, _| Ok(()));
        let files: Files = Arc::new(guard.clone());
        let search = Started::new(&files, Limits::default());
        search
            .finder
            .set_projects(vec![project("/p", "alpha")], false);
        assert_eq!(search.until(|_| true).total, 1);
        let held = guard.pause(|access, path| access == Access::Read && path == "/p/late.rs");
        write(&files, "/p/late.rs");
        held.wait(SOON);
        let both = vec![project("/p", "alpha"), project("/q", "beta")];
        search.finder.set_projects(both, false);
        drop(held);
        let results = search.until(|results| results.total == 3);
        assert!(results.errors.is_empty(), "{:?}", results.errors);
    }

    #[test]
    fn lost_notifications_read_everything_again() {
        let guard = Guarded::new(files(&["/p/old.rs"]), |_, _| Ok(()));
        let files: Files = Arc::new(guard.clone());
        let search = Started::new(&files, Limits::default());
        search
            .finder
            .set_projects(vec![project("/p", "alpha")], false);
        search.until(|results| results.total == 1);
        let held = guard.pause(|access, path| access == Access::Read && path == "/p/first.rs");
        write(&files, "/p/first.rs");
        held.wait(SOON);
        // More than are remembered while it is busy.
        for n in 0..=MAX_CHANGED_PATHS {
            files
                .write(&Path::new("/p").join(n.to_string()), b"")
                .unwrap();
        }
        drop(held);
        let all = MAX_CHANGED_PATHS as u32 + 3;
        let results = search.until(|results| results.total == all);
        assert!(
            results
                .errors
                .iter()
                .any(|error| error.contains("were lost"))
        );
        // Reading everything again when asked to clears the notice.
        search.finder.refresh();
        assert!(search.until(|_| true).errors.is_empty());
    }

    #[test]
    fn without_notifications_each_search_reads_the_files_again() {
        let guard = Guarded::new(files(&["/p/old.rs"]), |access, _| match access {
            Access::Watch => Err(std::io::Error::other("too many watches")),
            _ => Ok(()),
        });
        let files: Files = Arc::new(guard);
        let search = Started::new(&files, Limits::default());
        search
            .finder
            .set_projects(vec![project("/p", "alpha")], false);
        let results = search.until(|_| true);
        assert!(results.errors[0].contains("too many watches"));
        write(&files, "/p/new.rs");
        search.is_quiet();
        // The list that is known is there at once.
        search.finder.start_over(Vec::new());
        assert_eq!(search.next().total, 1);
        assert_eq!(search.next().total, 2);
    }

    #[test]
    fn the_same_request_is_not_sent_again() {
        let asked = std::rc::Rc::new(Cell::new(0));
        let count = std::rc::Rc::clone(&asked);
        let finder = Finder::new(move |_| {
            count.set(count.get() + 1);
            true
        });
        let nothing = Results::default();
        finder.set_projects(Vec::new(), false);
        finder.query("");
        assert!(finder.is_answered_by(&nothing));
        let projects = vec![project("/p", "alpha")];
        finder.set_projects(projects.clone(), false);
        finder.set_projects(projects.clone(), false);
        finder.query("a");
        finder.query("a");
        assert_eq!(asked.get(), 2);
        assert!(!finder.is_answered_by(&nothing));
        finder.set_projects(projects, true);
        finder.start_over(Vec::new());
        finder.start_over(Vec::new());
        finder.query("");
        assert_eq!(asked.get(), 5);
    }

    #[test]
    fn long_queries_are_cut_and_rapid_queries_end_with_the_last() {
        let names: Vec<_> = (0..500).map(|n| format!("/p/file{n}.rs")).collect();
        let files = files(&names.iter().map(String::as_str).collect::<Vec<_>>());
        let search = Started::new(&files, Limits::default());
        search
            .finder
            .set_projects(vec![project("/p", "alpha")], false);
        for query in ["file1", "file33", "nonsense", "file499"] {
            search.finder.query(query);
        }
        let results = search.until(|_| true);
        assert_eq!((results.answers, results.total), (5, 500));
        assert_eq!(paths(&results), ["file499.rs"]);
        // Nothing can match a text that long. A cut one is not longer than this.
        search.finder.query(&"x".repeat(5000));
        assert_eq!(search.until(|_| true).matched, 0);
        let asked = search.finder.text.borrow().chars().count();
        assert_eq!(asked, MAX_QUERY);
    }

    #[test]
    fn files_used_before_come_first() {
        let names = [
            "/p/a/lib.rs",
            "/p/b/lib.rs",
            "/p/c/lib.rs",
            "/p/library/x.rs",
        ];
        let search = Started::new(&files(&names), Limits::default());
        search
            .finder
            .set_projects(vec![project("/p", "alpha")], false);
        let recent = ["/p/c/lib.rs", "/p/gone.rs"].map(|path| Path::new(path).into());
        search.finder.start_over(recent.into());
        let used = search.until(|_| true);
        assert!(used.recent);
        assert_eq!(paths(&used), ["c/lib.rs"]);
        search.finder.query("lib.rs");
        let found = search.until(|_| true);
        assert!(!found.recent);
        assert_eq!(paths(&found)[..3], ["c/lib.rs", "a/lib.rs", "b/lib.rs"]);
        assert_eq!(found.files[0].letters, [2, 3, 4, 5, 6, 7]);
        search.finder.start_over(Vec::new());
        let all = search.until(|_| true);
        assert_eq!((all.recent, all.files.len()), (false, 4));
    }

    #[test]
    fn closing_projects_withdraws_their_files() {
        let search = Started::new(&files(&["/p/file.rs"]), Limits::default());
        search.finder.query("file");
        for _ in 0..30 {
            search
                .finder
                .set_projects(vec![project("/p", "alpha")], false);
            assert_eq!(search.until(|_| true).matched, 1);
            search.finder.set_projects(Vec::new(), false);
            assert_eq!(search.until(|_| true).total, 0);
        }
    }

    #[test]
    fn bounds_and_missing_projects_are_visible() {
        let names: Vec<_> = (0..20).map(|n| format!("/p/file{n}.rs")).collect();
        let files = files(&names.iter().map(String::as_str).collect::<Vec<_>>());
        for (entries, path_bytes) in [(4, 10_000), (100, 1)] {
            let limits = Limits {
                entries,
                path_bytes,
            };
            let search = Started::new(&files, limits);
            search
                .finder
                .set_projects(vec![project("/p", "alpha")], false);
            assert!(search.until(|_| true).truncated);
        }
        let search = Started::new(&files, Limits::default());
        search
            .finder
            .set_projects(vec![project("/gone", "gone")], false);
        let results = search.until(|_| true);
        assert!(results.errors[0].contains("Project unavailable"));
    }

    #[test]
    fn the_work_ends_when_the_window_lets_go_of_it() {
        let names: Vec<_> = (0..500).map(|n| format!("/p/{}/{n}.rs", n % 5)).collect();
        let files = files(&names.iter().map(String::as_str).collect::<Vec<_>>());
        let search = Started::new(&files, Limits::default());
        search
            .finder
            .set_projects(vec![project("/p", "alpha")], false);
        let Started { finder, place, .. } = search;
        drop(finder);
        assert!(place.close(SOON));
    }

    #[test]
    fn this_workspace_is_found_without_build_output() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let files: Files = Arc::new(retrowork_host::files::Disk);
        let search = Started::new(&files, Limits::default());
        let projects = vec![project(root.canonicalize().unwrap(), "RetroWork")];
        search.finder.set_projects(projects, false);
        search.finder.query("cr/pl/src/lib");
        let results = search.until(|_| true);
        let found = paths(&results);
        assert!(
            found
                .iter()
                .any(|path| path == "crates/platform/src/lib.rs")
        );
        assert!(!results.truncated);
        assert!(results.errors.is_empty(), "{:?}", results.errors);
    }
}
