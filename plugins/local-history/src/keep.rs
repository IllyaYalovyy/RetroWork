//! Reads and writes the kept texts on the computer of the user.

use std::{
    io::{self, ErrorKind},
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};

use retrowork_editor::MAX_VIEW_BYTES;
use retrowork_host::{
    RawPath,
    place::Place,
    work::{Link, Lost, Question, Told, Work},
};
use retrowork_platform::{EditorText, changes::line_changes};
use serde::{Deserialize, Serialize};

use crate::store::{Store, Version};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// Keeps texts in this folder until nobody sends jobs any more. The jobs that were sent
/// before are still done then.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct KeepVersions(pub(crate) PathBuf);

/// Something to do with the kept texts. Jobs are done in order.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Job {
    /// Delete what is older than this many days, and what is too much.
    Clean(u32),
    /// The text `after` took the place of `before` in a file.
    Saved {
        file: RawPath,
        time: SystemTime,
        before: EditorText,
        after: EditorText,
    },
    /// A file lost the text `before`.
    Replaced {
        file: RawPath,
        time: SystemTime,
        before: Arc<str>,
    },
    /// Read the texts of a file.
    Read(RawPath),
    /// A file or folder has another path now.
    Moved { from: RawPath, to: RawPath },
}

/// A version of a file and what was new in it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Kept {
    pub(crate) version: Version,
    /// How many lines came and went since the version before; `None` for the oldest.
    pub(crate) changed: Option<(usize, usize)>,
}

/// What came of the jobs.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Reply {
    /// The versions of a file, the newest first.
    Versions { file: RawPath, kept: Vec<Kept> },
    /// Something did not work.
    Failed(String),
}

impl Work for KeepVersions {
    const NAME: &'static str = "keep versions of files";
    type Request = Job;
    type Event = Reply;
    /// Why the texts are not kept any more.
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Job, Reply>) -> Self::Answer {
        let store = Store::new(place.files(), self.0);
        for job in link.requests() {
            if let Err(error) = store.work_on(job, link) {
                link.tell(Reply::Failed(error.to_string()));
            }
        }
        Ok(())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }

    fn unheard(told: Told<&Reply, &Self::Answer>) -> Option<String> {
        match told {
            Told::Event(Reply::Failed(reason)) | Told::Ended(Err(reason)) => Some(problem(reason)),
            Told::Event(Reply::Versions { .. }) | Told::Ended(Ok(())) => None,
        }
    }
}

/// Tells the user that something about the texts did not work.
pub(crate) fn problem(reason: &str) -> String {
    format!("Local History: {reason}")
}

impl Store<'_> {
    fn work_on(&self, job: Job, link: &Link<Job, Reply>) -> io::Result<()> {
        match job {
            Job::Clean(days) => self.clean(SystemTime::now() - days * DAY),
            Job::Saved {
                file,
                time,
                before,
                after,
            } => {
                self.keep(&file, time, true, &before.to_string())?;
                self.keep(&file, time, false, &after.to_string())
            }
            Job::Replaced { file, time, before } => self.keep(&file, time, true, &before),
            Job::Read(file) => {
                let kept = compared(self.versions(&file)?);
                link.tell(Reply::Versions { file, kept });
                Ok(())
            }
            Job::Moved { from, to } => self.moved(&from, &to),
        }
    }
}

/// Tells what was new in each of `versions`, which are of one file, the newest first.
fn compared(versions: Vec<Version>) -> Vec<Kept> {
    let mut kept: Vec<Kept> = Vec::new();
    for version in versions {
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
    kept
}

/// Reads the text that a file has now.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReadPresent(pub(crate) RawPath);

impl Question for ReadPresent {
    const NAME: &'static str = "read the present text of a file";
    /// The text, or what follows the name of the file to say why there is none.
    type Answer = Result<Arc<str>, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let text = (place.files()).read_to_string_up_to(&self.0, MAX_VIEW_BYTES);
        text.map(Arc::from).map_err(|error| match error.kind() {
            ErrorKind::NotFound => "is no longer there".into(),
            _ => format!("cannot be read: {error}"),
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(format!("cannot be read: {}", String::from(lost)))
    }
}
