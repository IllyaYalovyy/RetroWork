//! Calls code of the window at a time that it chose.

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use crate::{
    CommandContext,
    host::{Host, Running},
    rest::Rest,
};

/// Rings once for all that is due up to a time.
///
/// It can ring too early, when what it was set for came to nothing. The code that it calls
/// looks what is due, and sets it again for the rest.
pub struct Alarm {
    host: Host,
    rang: Rc<dyn Fn(&mut CommandContext<'_>)>,
    set: Rc<RefCell<Option<(Instant, Running)>>>,
}

impl Alarm {
    /// An alarm that calls `rang`. `host` is that of the user, whose clock counts.
    pub fn new(host: Host, rang: impl Fn(&mut CommandContext<'_>) + 'static) -> Self {
        Self {
            host,
            rang: Rc::new(rang),
            set: Rc::default(),
        }
    }

    /// Rings after `pause`, unless it does so before that anyway.
    pub fn set(&self, pause: Duration) {
        let when = Instant::now() + pause;
        if (self.set.borrow().as_ref()).is_some_and(|(set, _)| *set <= when) {
            return;
        }
        let (rang, set) = (Rc::clone(&self.rang), Rc::downgrade(&self.set));
        let resting = self.host.ask(Rest(pause), move |(), cx| {
            if let Some(set) = set.upgrade() {
                set.take();
            }
            rang(cx);
        });
        self.set.replace(Some((when, resting)));
    }
}
