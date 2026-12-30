//! A work that only waits.

use std::time::Duration;

use retrowork_host::{
    place::Place,
    work::{Link, Lost, Never, Work},
};
use serde::{Deserialize, Serialize};

/// Lets some time pass. Asked on the computer of the user, it is a timer.
#[derive(Debug, Serialize, Deserialize)]
pub struct Rest(pub Duration);

impl Work for Rest {
    const NAME: &'static str = "rest";
    type Request = Never;
    type Event = Never;
    type Answer = ();

    fn run(self, _: &Place, link: &Link<Never, Never>) {
        // The channel closes when nobody waits any more.
        let _ = link.requests().recv_timeout(self.0);
    }

    fn lost(_: Lost) {}
}
