//! The works that have not ended.

use std::{
    collections::BTreeMap,
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::Duration,
};

use crate::{lock, work::Cancellation};

/// The works of a place, or behind a connection, that have not ended.
#[derive(Default)]
pub(crate) struct Running {
    state: Mutex<State>,
    /// Notified when a work ends.
    ended: Condvar,
}

#[derive(Default)]
struct State {
    works: BTreeMap<u64, Cancellation>,
    next: u64,
    is_closed: bool,
}

impl Running {
    /// Counts a work as running until the result is dropped.
    pub fn note(self: &Arc<Self>, over: Cancellation) -> RunningWork {
        let mut state = lock(&self.state);
        if state.is_closed {
            over.cancel();
        }
        let id = state.next;
        state.next += 1;
        state.works.insert(id, over);
        RunningWork {
            running: Arc::clone(self),
            id,
        }
    }

    /// Asks all works to end, and those that start later as well. Returns whether
    /// they did so within `limit`.
    pub fn close(&self, limit: Duration) -> bool {
        let mut state = lock(&self.state);
        state.is_closed = true;
        state.works.values().for_each(Cancellation::cancel);
        let (state, _) = (self.ended)
            .wait_timeout_while(state, limit, |state| !state.works.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        state.works.is_empty()
    }
}

/// A work that has not ended.
pub(crate) struct RunningWork {
    running: Arc<Running>,
    id: u64,
}

impl Drop for RunningWork {
    fn drop(&mut self) {
        lock(&self.running.state).works.remove(&self.id);
        self.running.ended.notify_all();
    }
}
