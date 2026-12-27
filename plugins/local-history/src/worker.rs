//! The thread that reads and writes the kept texts.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{Receiver, Sender, channel},
    },
    thread::JoinHandle,
    time::{Duration, SystemTime},
};

use retrowork_platform::{ShutdownWorker, changes::line_changes};
use ropey::Rope;

use crate::store::{Store, Version};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// Something the worker does. It takes the jobs in order.
pub(crate) enum Job {
    /// Delete what is older than this many days, and what is too much.
    Clean(u32),
    /// The text `after` took the place of `before` in a file.
    Saved {
        file: PathBuf,
        time: SystemTime,
        before: Rope,
        after: Rope,
    },
    /// A file lost the text `before`.
    Replaced {
        file: PathBuf,
        time: SystemTime,
        before: Arc<str>,
    },
    /// Read the texts of a file.
    Read(PathBuf),
    /// A file or folder has another path now.
    Moved { from: PathBuf, to: PathBuf },
}

/// A version of a file and what was new in it.
#[derive(Debug)]
pub(crate) struct Kept {
    pub(crate) version: Version,
    /// How many lines came and went since the version before; `None` for the oldest.
    pub(crate) changed: Option<(usize, usize)>,
}

/// What the worker found out.
pub(crate) enum Reply {
    /// The versions of a file, the newest first, and the text that it has on disk.
    Versions {
        file: PathBuf,
        kept: Vec<Kept>,
        present: Option<Arc<str>>,
    },
    /// Something did not work, in words for the user.
    Failed(String),
}

pub(crate) struct Worker {
    jobs: Sender<Job>,
    thread: JoinHandle<()>,
}

impl Worker {
    /// Starts the worker, which passes its replies to `deliver`.
    pub(crate) fn start(
        folder: PathBuf,
        deliver: impl Fn(Reply) + Send + 'static,
    ) -> io::Result<Self> {
        let (jobs, queue) = channel();
        let thread = std::thread::Builder::new()
            .name("local-history".into())
            .spawn(move || work(&Store(folder), &queue, deliver))?;
        Ok(Self { jobs, thread })
    }

    pub(crate) fn send(&self, job: Job) {
        // The worker ends only with this end of the channel.
        let _ = self.jobs.send(job);
    }

    /// Lets the worker finish what it was asked for.
    pub(crate) fn finish(self) -> ShutdownWorker {
        drop(self.jobs);
        ShutdownWorker::Cleanup(self.thread)
    }
}

fn work(store: &Store, jobs: &Receiver<Job>, deliver: impl Fn(Reply)) {
    while let Ok(job) = jobs.recv() {
        let done = match job {
            Job::Clean(days) => store.clean(SystemTime::now() - days * DAY),
            Job::Saved {
                file,
                time,
                before,
                after,
            } => (store.keep(&file, time, true, &before.to_string()))
                .and_then(|()| store.keep(&file, time, false, &after.to_string())),
            Job::Replaced { file, time, before } => store.keep(&file, time, true, &before),
            Job::Read(file) => read(store, file).map(&deliver),
            Job::Moved { from, to } => store.moved(&from, &to),
        };
        if let Err(error) = done {
            deliver(Reply::Failed(format!("Local History: {error}")));
        }
    }
}

fn read(store: &Store, file: PathBuf) -> io::Result<Reply> {
    let mut kept: Vec<Kept> = Vec::new();
    for version in store.versions(&file)? {
        if let Some(newer) = kept.last_mut() {
            let changes = line_changes(&version.text, &newer.version.text);
            newer.changed = Some((changes.iter()).fold((0, 0), |(added, removed), change| {
                (added + change.new.len(), removed + change.old.len())
            }));
        }
        kept.push(Kept {
            version,
            changed: None,
        });
    }
    let present = text(&file);
    Ok(Reply::Versions {
        file,
        kept,
        present,
    })
}

fn text(file: &Path) -> Option<Arc<str>> {
    fs::read_to_string(file).ok().map(Arc::from)
}
