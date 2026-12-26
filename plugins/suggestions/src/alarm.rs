//! Runs the observers of documents again after a while.

use std::{
    cell::Cell,
    thread,
    time::{Duration, Instant},
};

use retrowork_platform::Inbox;

/// Lets the observers run at a time at which something is due.
pub(crate) struct Alarm {
    inbox: Inbox,
    when: Cell<Option<Instant>>,
}

impl Alarm {
    pub(crate) fn new(inbox: Inbox) -> Self {
        let when = Cell::default();
        Self { inbox, when }
    }

    /// Lets the observers run after `pause`, unless they will before.
    pub(crate) fn set(&self, pause: Duration) {
        let now = Instant::now();
        let when = now + pause;
        if (self.when.get()).is_some_and(|set| now < set && set <= when) {
            return;
        }
        self.when.set(Some(when));
        let inbox = self.inbox.clone();
        // Without a thread, they run at the next event.
        let _ = thread::Builder::new()
            .name("suggestions-alarm".into())
            .spawn(move || {
                thread::sleep(pause);
                let _ = inbox.post_blocking(Box::new(|_| {}));
            });
    }
}
