//! The thread that does everything slow for the comments: it finds out where
//! they belong, reads and writes their files, and looks for their lines.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    thread::JoinHandle,
    time::Duration,
};

use notify::{RecursiveMode, Watcher as _};
use retrowork_platform::{DocumentId, ShutdownWorker};
use ropey::Rope;

use crate::{
    anchor::{Anchor, Source},
    code::{self, Listing, Told},
    follow::Place,
    store::{self, Home},
    thread::{Change, Thread, ThreadId},
};

/// How long thread files must stay unchanged before they are read again.
const SETTLED: Duration = Duration::from_millis(60);

/// A thread whose lines are looked for in a text.
#[derive(Clone, Debug)]
pub(crate) struct Wanted {
    pub(crate) id: ThreadId,
    lines: Anchor,
    /// The lines the thread was started on, if they were others.
    original: Option<Anchor>,
    /// Whether similar lines do not count.
    deleted: bool,
    /// Where the lines are if the text of an open document was only edited.
    followed: Option<Range<usize>>,
}

impl Wanted {
    pub(crate) fn new(id: &ThreadId, thread: &Thread, followed: Option<Range<usize>>) -> Self {
        Self {
            id: id.clone(),
            lines: thread.lines.clone(),
            original: (thread.original.clone()).map(|code| Anchor {
                code,
                ..thread.lines.clone()
            }),
            deleted: thread.deleted,
            followed,
        }
    }

    /// Lines that read as they once did come first. They are where they were
    /// before a switch to another branch and back, for example.
    fn find(&self, source: &Source<'_>) -> Option<Range<usize>> {
        let unchanged = (std::iter::once(&self.lines).chain(&self.original))
            .find_map(|lines| Some((source.find_unchanged(lines)?, lines.code.len())));
        let similar = || {
            (!self.deleted)
                .then(|| source.find(&self.lines))
                .flatten()
                .map(|row| row..row + self.lines.code.len())
        };
        unchanged
            .map(|(row, count)| row..row + count)
            .or_else(|| self.followed.clone())
            .or_else(similar)
    }
}

/// Something the worker does. It takes the jobs in order.
pub(crate) enum Job {
    /// Find the home of the files in a directory and read its threads.
    Open {
        directory: PathBuf,
        /// The roots of the open projects.
        projects: Arc<[PathBuf]>,
    },
    /// Make a change to a thread in the folder with this name.
    Write {
        home: String,
        id: ThreadId,
        change: Change,
        after: Box<Thread>,
    },
    /// Look for threads in a version of a document.
    Find {
        document: DocumentId,
        text: Rope,
        wanted: Vec<Wanted>,
    },
    /// Look for threads in files on disk, by their paths below a root.
    Survey {
        root: PathBuf,
        wanted: BTreeMap<String, Vec<Wanted>>,
    },
    /// Find the code of the project around a file or folder.
    List {
        number: u64,
        at: PathBuf,
        /// The open project around it, and what is not its own code.
        project: Option<PathBuf>,
        skipped: Vec<PathBuf>,
        /// The roots of the open projects.
        projects: Arc<[PathBuf]>,
    },
    /// Read files below a root for a question about them. Some have a text that
    /// is not saved.
    Read {
        number: u64,
        root: PathBuf,
        files: Vec<(String, Option<Rope>)>,
    },
    /// A file or folder has another path now, and its comments go along. A document
    /// can also have been `saved` under another path. Then they stay if the old
    /// file is still there.
    Moved {
        from: PathBuf,
        to: PathBuf,
        /// The roots of the open projects.
        projects: Arc<[PathBuf]>,
        saved: bool,
    },
    /// Files of the folder with this name changed on disk.
    Changed(String),
    /// End after the jobs before this one.
    Stop,
}

/// What the worker found out.
#[derive(Debug)]
pub(crate) enum Reply {
    /// Where the files of a directory belong, and the directory's path from
    /// the root of that home.
    Home {
        directory: PathBuf,
        home: Home,
        inside: PathBuf,
    },
    /// The threads of a home as they are on disk, after `written` changes.
    Threads {
        home: String,
        threads: BTreeMap<ThreadId, Thread>,
        problems: Vec<String>,
        written: u64,
    },
    Found {
        document: DocumentId,
        text: Rope,
        places: Vec<(ThreadId, Place)>,
    },
    /// The first rows of threads in files on disk. The others are not there.
    Surveyed {
        root: PathBuf,
        rows: BTreeMap<ThreadId, Range<usize>>,
    },
    /// The code of a project, after the threads of its home were read.
    Listed { number: u64, listing: Listing },
    /// The files for a question, without those that cannot be read.
    Read { number: u64, files: Vec<Told> },
    /// The threads of this home on the file or folder `from`, and on the files in
    /// it, belong to `to` now.
    Moved {
        home: String,
        from: String,
        to: String,
    },
    /// Something did not work, in words for the user.
    Failed(String),
}

/// Passes replies on. It returns whether somebody took the reply.
pub(crate) type Deliver = Box<dyn Fn(Reply) -> bool + Send>;

pub(crate) struct Worker {
    jobs: Sender<Job>,
    thread: JoinHandle<Result<(), String>>,
}

impl Worker {
    /// Starts the worker. Without a `folder` threads are not kept.
    pub(crate) fn start(folder: Option<PathBuf>, deliver: Deliver) -> std::io::Result<Self> {
        let (jobs, queue) = channel();
        let changes = jobs.clone();
        let thread = std::thread::Builder::new()
            .name("comments".into())
            .spawn(move || {
                let watcher = folder.as_deref().map(|folder| watch(folder, changes));
                let work = Work {
                    folder,
                    deliver,
                    read: BTreeSet::new(),
                    written: 0,
                };
                if let Some(Err(error)) = &watcher {
                    work.reply(Reply::Failed(format!(
                        "Comments that other programs write show up after a restart: {error}"
                    )));
                }
                work.run(&queue)
            })?;
        Ok(Self { jobs, thread })
    }

    pub(crate) fn send(&self, job: Job) {
        // The worker ends only after a stop, and then nothing is of use.
        let _ = self.jobs.send(job);
    }

    /// Lets the worker finish what it was asked for.
    pub(crate) fn finish(self) -> ShutdownWorker {
        self.send(Job::Stop);
        ShutdownWorker::Fallible(self.thread)
    }
}

/// Reports changes of thread files, made by this window or by others.
fn watch(folder: &Path, jobs: Sender<Job>) -> notify::Result<notify::RecommendedWatcher> {
    fs::create_dir_all(folder)?;
    let folder = folder.canonicalize()?;
    let root = folder.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else { return };
        if event.kind.is_access() {
            return;
        }
        let homes: BTreeSet<_> = (event.paths.iter())
            .filter_map(|path| path.strip_prefix(&root).ok()?.iter().next()?.to_str())
            .collect();
        for home in homes {
            let _ = jobs.send(Job::Changed(home.to_owned()));
        }
    })?;
    watcher.watch(&folder, RecursiveMode::Recursive)?;
    Ok(watcher)
}

struct Work {
    folder: Option<PathBuf>,
    deliver: Deliver,
    /// The names of the homes whose threads were read.
    read: BTreeSet<String>,
    written: u64,
}

impl Work {
    fn run(mut self, jobs: &Receiver<Job>) -> Result<(), String> {
        let mut changed = BTreeSet::new();
        let mut unreported = Vec::new();
        loop {
            let job = if changed.is_empty() {
                jobs.recv().unwrap_or(Job::Stop)
            } else {
                match jobs.recv_timeout(SETTLED) {
                    Ok(job) => job,
                    Err(RecvTimeoutError::Disconnected) => Job::Stop,
                    Err(RecvTimeoutError::Timeout) => {
                        for home in std::mem::take(&mut changed) {
                            self.read(home);
                        }
                        continue;
                    }
                }
            };
            match job {
                Job::Open {
                    directory,
                    projects,
                } => self.open(directory, &projects),
                Job::Write {
                    home,
                    id,
                    change,
                    after,
                } => {
                    self.written += 1;
                    let written = (self.folder.as_deref()).map_or(Ok(()), |f| {
                        store::write(&f.join(&home), &id, &change, &after)
                    });
                    if let Err(problem) = written
                        && !(self.deliver)(Reply::Failed(problem.clone()))
                    {
                        unreported.push(problem);
                    }
                }
                Job::Find {
                    document,
                    text,
                    wanted,
                } => {
                    let lines = text.to_string();
                    let source = Source::new(&lines);
                    let places = (wanted.into_iter())
                        .map(|wanted| {
                            let place = match wanted.find(&source) {
                                Some(rows) => Place::At(rows),
                                None => Place::Gone {
                                    lines: wanted.lines,
                                    deleted: false,
                                },
                            };
                            (wanted.id, place)
                        })
                        .collect();
                    self.reply(Reply::Found {
                        document,
                        text,
                        places,
                    });
                }
                Job::Survey { root, wanted } => {
                    let rows = survey(&root, &wanted);
                    self.reply(Reply::Surveyed { root, rows });
                }
                Job::List {
                    number,
                    at,
                    project,
                    skipped,
                    projects,
                } => {
                    let at = at.canonicalize().unwrap_or(at);
                    let folder = if at.is_dir() { Some(&*at) } else { at.parent() };
                    let home = Home::find(folder.unwrap_or(&at), &projects);
                    self.read_once(&home.name);
                    let listing = Listing::new(home, &at, project.as_deref(), &skipped);
                    self.reply(Reply::Listed { number, listing });
                }
                Job::Read {
                    number,
                    root,
                    files,
                } => {
                    let files = code::read(&root, files);
                    self.reply(Reply::Read { number, files });
                }
                Job::Moved {
                    from,
                    to,
                    projects,
                    saved,
                } => {
                    if !(saved && from.exists()) {
                        self.moved(&from, &to, &projects);
                    }
                }
                Job::Changed(home) => {
                    if self.read.contains(&home) {
                        changed.insert(home);
                    }
                }
                Job::Stop if unreported.is_empty() => return Ok(()),
                Job::Stop => return Err(unreported.join("\n")),
            }
        }
    }

    fn reply(&self, reply: Reply) {
        (self.deliver)(reply);
    }

    fn open(&mut self, directory: PathBuf, projects: &[PathBuf]) {
        // Paths in threads are relative, so both must be free of links.
        let real = (directory.canonicalize()).unwrap_or_else(|_| directory.clone());
        let home = Home::find(&real, projects);
        let inside = (real.strip_prefix(&home.root)).map_or(PathBuf::new(), Path::to_owned);
        let name = home.name.clone();
        self.reply(Reply::Home {
            directory,
            home,
            inside,
        });
        self.read_once(&name);
    }

    /// Tells which threads belong to another path, after those of their home were
    /// read. Threads stay behind when a file goes to another home.
    fn moved(&mut self, from: &Path, to: &Path, projects: &[PathBuf]) -> Option<()> {
        let (from, to) = (real(from)?, real(to)?);
        // By now the folder can have moved, too.
        let folder = to.ancestors().skip(1).find(|folder| folder.is_dir())?;
        let home = Home::find(folder, projects);
        let from = code::path_in(&home.root, &from)?;
        let to = code::path_in(&home.root, &to)?;
        let home = home.name;
        self.read_once(&home);
        self.reply(Reply::Moved { home, from, to });
        Some(())
    }

    /// Reads the threads of a home unless that was done.
    fn read_once(&mut self, home: &str) {
        if self.read.insert(home.to_owned()) {
            self.read(home.to_owned());
        }
    }

    fn read(&self, home: String) {
        let folder = self.folder.as_deref().map(|folder| folder.join(&home));
        let (threads, problems) = folder.map_or_else(Default::default, |f| store::read_all(&f));
        self.reply(Reply::Threads {
            home,
            threads,
            problems,
            written: self.written,
        });
    }
}

/// `path` without links in the folders around it, some of which can be gone.
fn real(path: &Path) -> Option<PathBuf> {
    let folder = path.parent()?;
    let folder = folder.ancestors().find_map(|known| {
        let rest = folder.strip_prefix(known).ok()?;
        Some(known.canonicalize().ok()?.join(rest))
    })?;
    Some(folder.join(path.file_name()?))
}

fn survey(root: &Path, wanted: &BTreeMap<String, Vec<Wanted>>) -> BTreeMap<ThreadId, Range<usize>> {
    let mut rows = BTreeMap::new();
    for (path, wanted) in wanted {
        let Some(text) = code::read_source(&root.join(path)) else {
            continue;
        };
        let source = Source::new(&text);
        rows.extend((wanted.iter()).filter_map(|w| Some((w.id.clone(), w.find(&source)?))));
    }
    rows
}
