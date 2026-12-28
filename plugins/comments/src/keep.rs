//! Keeps the threads in files on the computer of the user, and notices what other
//! programs change there.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use crossbeam_channel::{Sender, after, bounded, never, select};
use notify::RecursiveMode;
use retrowork_host::{
    files::{Files, Watcher},
    place::Place,
    work::{Link, Lost, Told, Work},
};
use serde::{Deserialize, Serialize};

use crate::{
    store,
    thread::{Change, Thread, ThreadId},
};

/// How long the files must stay unchanged before they are read again.
const SETTLED: Duration = Duration::from_millis(60);
/// How often they are read again while the system does not tell of changes.
const UNWATCHED: Duration = Duration::from_secs(5);

/// Keeps threads in this folder until nobody sends requests any more. The requests that
/// were sent before are still done then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct KeepThreads(pub(crate) PathBuf);

/// What is to be done with the threads on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Keep {
    /// Reads those of the home with this name, now and whenever they change.
    Read(String),
    /// Changes some in the home with this name.
    Write(String, Vec<Written>),
}

/// A change of a thread, and what it is like after that.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Written {
    pub(crate) id: ThreadId,
    pub(crate) change: Change,
    pub(crate) after: Thread,
}

/// What became of the requests.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Kept {
    /// The threads of a home as they are on disk after so many `written` changes, and
    /// what is wrong with files that cannot be used.
    Threads {
        home: String,
        threads: BTreeMap<ThreadId, Thread>,
        problems: Vec<String>,
        written: u64,
    },
    /// A change could not be written, in words for the user.
    Failed(String),
}

impl Work for KeepThreads {
    const NAME: &'static str = "keep comments";
    type Request = Keep;
    type Event = Kept;
    /// Why the threads are not kept any more.
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Keep, Kept>) -> Self::Answer {
        let (changed, changes) = bounded(1);
        let mut watcher = watch(place.files(), &self.0, &changed).ok();
        let mut has_changed = false;
        let mut keeper = Keeper {
            files: place.files(),
            link,
            folder: self.0,
            told: BTreeMap::new(),
            written: 0,
        };
        loop {
            let pause = match watcher {
                _ if has_changed => after(SETTLED),
                Some(_) => never(),
                None => after(UNWATCHED),
            };
            select! {
                recv(link.requests()) -> request => match request {
                    Ok(Keep::Read(home)) => keeper.read(home),
                    Ok(Keep::Write(home, changes)) => keeper.write(&home, changes),
                    Err(_) => return Ok(()),
                },
                recv(changes) -> _ => has_changed = true,
                recv(pause) -> _ => {
                    // The user can have closed something else that watched files.
                    watcher = watcher.or_else(|| watch(place.files(), &keeper.folder, &changed).ok());
                    has_changed = false;
                    keeper.read_again();
                }
            }
        }
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }

    fn unheard(told: Told<&Kept, &Self::Answer>) -> Option<String> {
        match told {
            Told::Event(Kept::Failed(problem)) => Some(problem.clone()),
            Told::Ended(Err(reason)) => Some(format!("The last comments can be lost: {reason}")),
            _ => None,
        }
    }
}

/// Reports changes in `folder`, which is made if it is missing. Any number of them
/// between two looks count as one.
fn watch(files: &Files, folder: &Path, changed: &Sender<()>) -> notify::Result<Box<dyn Watcher>> {
    files.create_dir_all(folder)?;
    let changed = changed.clone();
    let mut watcher = files.watcher(Box::new(move |_| {
        let _ = changed.try_send(());
    }))?;
    watcher.watch(&files.canonicalize(folder)?, RecursiveMode::Recursive)?;
    Ok(watcher)
}

struct Keeper<'a> {
    files: &'a Files,
    link: &'a Link<Keep, Kept>,
    folder: PathBuf,
    /// What was told last about each home that is read.
    told: BTreeMap<String, Kept>,
    /// How many changes there were.
    written: u64,
}

impl Keeper<'_> {
    /// Tells the threads of a home, unless they are as they were told last.
    fn read(&mut self, home: String) {
        let (threads, problems) = store::read_all(self.files, &self.folder.join(&home));
        let now = Kept::Threads {
            home: home.clone(),
            threads,
            problems,
            written: self.written,
        };
        if self.told.get(&home) != Some(&now) {
            self.link.tell(now.clone());
            self.told.insert(home, now);
        }
    }

    fn read_again(&mut self) {
        let homes: Vec<_> = self.told.keys().cloned().collect();
        homes.into_iter().for_each(|home| self.read(home));
    }

    fn write(&mut self, home: &str, changes: Vec<Written>) {
        let folder = self.folder.join(home);
        for Written { id, change, after } in changes {
            self.written += 1;
            if let Err(problem) = store::write(self.files, &folder, &id, &change, &after) {
                self.link.tell(Kept::Failed(problem));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::{Arc, mpsc},
    };

    use retrowork_host::{
        files::{Access, Guarded, Memory},
        work::{Handle, Works},
    };

    use super::*;
    use crate::{
        anchor::Source,
        thread::{Author, Entry},
    };

    const HOME: &str = "app";
    const SOON: Duration = Duration::from_secs(20);

    /// The work as a window has it.
    struct Started {
        files: Files,
        place: Place,
        handle: Option<Handle<Keep>>,
        told: mpsc::Receiver<Told<Kept, Result<(), String>>>,
    }

    impl Started {
        fn new(files: Files) -> Self {
            let mut works = Works::default();
            works.add::<KeepThreads>();
            let place = Place::without_programs(Arc::clone(&files), works);
            let (tell, told) = mpsc::channel();
            let sink = Arc::new(move |news| tell.send(news).is_ok());
            let handle = place.start(KeepThreads("/comments".into()), sink).unwrap();
            Self {
                files,
                place,
                handle: Some(handle),
                told,
            }
        }

        fn send(&self, keep: Keep) {
            assert!(self.handle.as_ref().unwrap().send(keep));
        }

        /// The texts of all entries that are told next, and after how many changes.
        fn next(&self) -> (Vec<String>, u64) {
            match self.told.recv_timeout(SOON).unwrap() {
                Told::Event(Kept::Threads {
                    threads, written, ..
                }) => {
                    let entries = threads.into_values().flat_map(|thread| thread.entries);
                    (entries.map(|entry| entry.text).collect(), written)
                }
                other => panic!("{other:?}"),
            }
        }

        /// Fails if something is told, for longer than it takes to notice a change.
        fn is_quiet(&self) {
            let told = self.told.recv_timeout(5 * SETTLED);
            assert!(told.is_err(), "{told:?}");
        }
    }

    /// A new thread in which `text` is said.
    fn say(text: &str) -> Written {
        let mut after = Thread::new("a.rs".into(), Source::new("one\n").anchor(0..1));
        let change = Change::Say(Entry {
            author: Author::User,
            written: "2026-01-02T03:04:05Z".parse().unwrap(),
            edited: None,
            text: text.into(),
        });
        change.apply(&mut after);
        Written {
            id: ThreadId::named(text),
            change,
            after,
        }
    }

    fn write(texts: &[&str]) -> Keep {
        Keep::Write(HOME.into(), texts.iter().map(|text| say(text)).collect())
    }

    #[test]
    fn changes_are_told_whoever_makes_them() {
        let work = Started::new(Arc::new(Memory::new()));
        work.send(Keep::Read(HOME.into()));
        assert_eq!(work.next(), (vec![], 0));
        work.send(write(&["one", "two"]));
        assert_eq!(work.next(), (vec!["one".into(), "two".into()], 2));
        // What is no thread says nothing new.
        let folder = Path::new("/comments/app");
        work.files
            .write(&folder.join("notes.txt"), b"three")
            .unwrap();
        work.is_quiet();
        let text = serde_json::to_string(&say("three").after).unwrap();
        (work
            .files
            .write(&folder.join("three.json"), text.as_bytes()))
        .unwrap();
        let texts = ["one", "three", "two"].map(str::to_owned).to_vec();
        assert_eq!(work.next(), (texts, 2));
    }

    #[test]
    fn changes_are_noticed_without_a_watch() {
        let guard = Guarded::new(Arc::new(Memory::new()), |access, _| match access {
            Access::Watch => Err(io::Error::other("too many watches")),
            _ => Ok(()),
        });
        let work = Started::new(Arc::new(guard));
        work.send(Keep::Read(HOME.into()));
        assert_eq!(work.next(), (vec![], 0));
        let text = serde_json::to_string(&say("one").after).unwrap();
        let folder = Path::new("/comments/app");
        work.files.create_dir_all(folder).unwrap();
        (work.files.write(&folder.join("one.json"), text.as_bytes())).unwrap();
        assert_eq!(work.next(), (vec!["one".into()], 0));
    }

    #[test]
    fn what_was_said_last_is_kept_or_its_loss_is_told() {
        let guard = Guarded::new(Arc::new(Memory::new()), |_, _| Ok(()));
        let mut work = Started::new(Arc::new(guard.clone()));
        work.send(Keep::Read(HOME.into()));
        work.next();
        // The window closes while the first of two is written.
        let held = guard
            .pause(|access, path| access == Access::Change && path.starts_with("/comments/app"));
        work.send(write(&["kept", "lost"]));
        held.wait(SOON);
        work.handle = None;
        guard.set_guard(|access, path| {
            let is_lost = access == Access::Change && path.to_string_lossy().contains("lost");
            match is_lost {
                true => Err(io::Error::other("the disk is full")),
                false => Ok(()),
            }
        });
        drop(held);
        assert!(work.place.close(SOON));
        let folder = Path::new("/comments/app");
        assert!(work.files.exists(&folder.join("kept.json")));
        assert!(!work.files.exists(&folder.join("lost.json")));
        let told: Vec<_> = work.told.try_iter().collect();
        let [Told::Event(Kept::Failed(problem)), Told::Ended(Ok(()))] = &told[..] else {
            panic!("{told:?}")
        };
        assert!(problem.contains("the disk is full"), "{problem}");
    }
}
