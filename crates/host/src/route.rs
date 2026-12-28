//! How a window reaches the place of its files.

use std::time::Duration;

use crate::{
    connection::Connection,
    place::Place,
    work::{Handle, Lost, Sink, Work},
};

/// How a window reaches the place of its files.
#[derive(Clone)]
pub enum Route {
    /// The place is part of this program.
    Here(Place),
    /// A helper program at the other end of a connection has it.
    Helper(Connection),
}

impl Route {
    /// Starts a work, which ends when the handle is dropped. The sink
    /// hears of everything else, also of messages that cannot be sent.
    ///
    /// Fails only when this program can start no more threads.
    pub fn start<W: Work>(&self, work: W, sink: Sink<W>) -> Result<Handle<W::Request>, Lost> {
        match self {
            Self::Here(place) => place.start(work, sink),
            Self::Helper(connection) => connection.start(work, sink),
        }
    }

    /// Asks all works to end, and those that start later as well. Returns whether
    /// they did so within `limit`.
    pub fn close(&self, limit: Duration) -> bool {
        match self {
            Self::Here(place) => place.close(limit),
            Self::Helper(connection) => connection.close(limit),
        }
    }

    /// Ends the connection with a helper, once all works have ended.
    pub fn end(&self) {
        if let Self::Helper(connection) = self {
            connection.end();
        }
    }

    /// Kills all programs of a place in this program, before it ends. Returns false
    /// while one is just being started, as it can only be killed after that. A
    /// helper does the same by itself when it loses its connection.
    pub fn kill_programs(&self) -> bool {
        match self {
            Self::Here(place) => place.kill_programs(),
            Self::Helper(_) => true,
        }
    }
}
