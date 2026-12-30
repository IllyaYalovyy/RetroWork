//! Lends the SSH agent of the user to programs elsewhere.

use std::{os::unix::net::UnixStream, path::PathBuf, sync::Arc};

use crossbeam_channel::{select, unbounded};
use retrowork_host::{
    Route,
    place::Place,
    work::{Link, Lost, Never, Told, Work},
};
use serde::{Deserialize, Serialize};

use crate::{
    agent::TakeCalls,
    carry::{self, End},
};

/// Lets the programs there use the agent here for as long as the window wants.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct LendAgent {
    /// The socket of the agent.
    pub(crate) agent: PathBuf,
    /// The socket that stands for it there.
    pub there: PathBuf,
}

impl LendAgent {
    pub fn new(agent: PathBuf) -> Self {
        let there = format!("/tmp/retrowork-agent-{:032x}/agent", fastrand::u128(..)).into();
        Self { agent, there }
    }
}

impl Work for LendAgent {
    const NAME: &'static str = "lend the agent";
    type Request = Never;
    type Event = Never;
    /// Why it is not possible.
    type Answer = Option<String>;

    fn run(self, place: &Place, link: &Link<Never, Never>) -> Self::Answer {
        let route = place.shared::<Route>().next()?;
        let (called, calls) = unbounded();
        let sink = move |told| match told {
            Told::Event(number) => called.send(Ok(number)).is_ok(),
            Told::Ended(ended) => called.send(Err(ended)).is_ok(),
        };
        let _listens = match route.start(TakeCalls(self.there), Arc::new(sink)) {
            Ok(listens) => listens,
            Err(lost) => return Self::lost(lost),
        };
        loop {
            select! {
                recv(link.requests()) -> _ => return None,
                recv(calls) -> call => match call.ok()? {
                    Ok(number) => {
                        // Without an agent, the program there finds its connection closed.
                        let agent = UnixStream::connect(&self.agent)
                            .or_else(|_| UnixStream::pair().map(|(one, _)| one));
                        if let Ok(agent) = agent {
                            carry::connect(agent, route, End::Caller(number), link.over());
                        }
                    }
                    Err(ended) => return ended,
                },
            }
        }
    }

    fn lost(lost: Lost) -> Self::Answer {
        TakeCalls::lost(lost)
    }
}

/// The variable that tells programs where the agent is.
pub(crate) const AGENT: &str = "SSH_AUTH_SOCK";

#[cfg(test)]
mod tests {
    use std::{
        io::{Read as _, Write as _},
        net::Shutdown,
        os::unix::{fs::PermissionsExt as _, net::UnixListener},
        thread,
        time::{Duration, Instant},
    };

    use retrowork_host::work::Works;

    use super::*;
    use crate::works_there;

    #[test]
    fn programs_there_reach_the_agent_until_the_window_lets_go() {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("agent");
        let agent = UnixListener::bind(&socket).unwrap();
        // Answers each program with its own words.
        thread::spawn(move || {
            for mut stream in agent.incoming().flatten() {
                thread::spawn(move || {
                    let mut words = String::new();
                    let _ = stream.read_to_string(&mut words);
                    let _ = stream.write_all(format!("{words}, signed").as_bytes());
                });
            }
        });
        let mut works = Works::default();
        works_there(&mut works);
        let there = Place::this_computer(works);
        let mut works = Works::default();
        works.add::<LendAgent>();
        works.share(Route::Here(there));
        let here = Place::this_computer(works);

        let mut lends = LendAgent::new(socket);
        let private = folder.path().join("private");
        lends.there = private.join("agent");
        let stands = lends.there.clone();
        let agent = lends.agent.clone();
        let lending = here.start(lends, Arc::new(|_| true)).unwrap();
        let until = |what: &str, is_so: &dyn Fn() -> bool| {
            let begun = Instant::now();
            while !is_so() {
                assert!(begun.elapsed() < Duration::from_secs(20), "{what}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        until("it listens", &|| UnixStream::connect(&stands).is_ok());
        let mode = std::fs::metadata(&private).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let ask = |words: &str| {
            let mut stream = UnixStream::connect(&stands).unwrap();
            stream.write_all(words.as_bytes()).unwrap();
            stream.shutdown(Shutdown::Write).unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).unwrap();
            answer
        };
        // One that says nothing yet does not keep the others waiting.
        let silent = UnixStream::connect(&stands).unwrap();
        assert_eq!(ask("one"), "one, signed");
        assert_eq!(ask("two"), "two, signed");
        drop(silent);

        // An agent that is gone looks like one that hangs up.
        std::fs::remove_file(&agent).unwrap();
        assert_eq!(ask("three"), "");

        // Something there can have cleaned the folder for temporary files.
        std::fs::remove_file(&stands).unwrap();
        drop(lending);
        until("it lets go", &|| !private.exists());
    }
}
