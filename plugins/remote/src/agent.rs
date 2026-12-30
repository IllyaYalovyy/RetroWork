//! Lends the SSH agent of the user to the programs in a container of theirs.
//!
//! The keys stay with the agent. Git and `ssh` there find a socket that stands for it, and
//! each connection with that socket is carried here.

use std::{os::unix::net::UnixListener, path::PathBuf};

use retrowork_host::{
    place::Place,
    work::{Link, Lost, Never, Work, Works},
};
use serde::{Deserialize, Serialize};

use crate::carry::{self, Callers, CarryBytes};

/// Takes connections at a new socket there, in a new folder, for as long as the window
/// wants, and tells the number of each [caller](Callers).
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct TakeCalls(pub(crate) PathBuf);

impl Work for TakeCalls {
    const NAME: &'static str = "take calls at a socket";
    type Request = Never;
    type Event = u64;
    type Answer = Option<String>;

    fn run(self, place: &Place, link: &Link<Never, u64>) -> Self::Answer {
        let callers = place.shared::<Callers>().next()?;
        let folder = self.0.parent()?;
        // Nobody else there may use the keys.
        if let Err(error) = place.files().create_dir_with(folder, 0o700) {
            return Some(error.to_string());
        }
        let ended = UnixListener::bind(&self.0).and_then(|listener| {
            carry::each_caller(link.requests(), &listener, listener.incoming(), |stream| {
                link.tell(callers.add(stream));
            })
        });
        let _ = place.files().remove_dir_all(folder);
        ended.err().map(|error| error.to_string())
    }

    fn lost(lost: Lost) -> Self::Answer {
        match lost {
            // The user learns that from the connection itself.
            Lost::Disconnected(_) => None,
            lost => Some(lost.into()),
        }
    }
}

/// Adds what has to be done where the programs are.
pub(crate) fn works_there(works: &mut Works) {
    works.add::<CarryBytes>().add::<TakeCalls>();
    works.share(Callers::default());
}
