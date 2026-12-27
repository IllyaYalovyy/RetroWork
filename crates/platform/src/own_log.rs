//! Lines for the log that the application keeps about itself. They go nowhere
//! while it keeps none, as in tests.

use std::{
    fmt,
    time::{Duration, Instant},
};

/// From here on the user feels that the window does not answer.
const FELT: Duration = Duration::from_millis(150);

/// Some work of the thread that draws the window. The log names it if it takes so
/// long that the user has to wait.
pub struct Watched<T: fmt::Display> {
    work: T,
    started: Instant,
}

impl<T: fmt::Display> Watched<T> {
    /// The work starts now and lasts until this is dropped.
    pub fn start(work: T) -> Self {
        Self {
            work,
            started: Instant::now(),
        }
    }
}

impl<T: fmt::Display> Drop for Watched<T> {
    fn drop(&mut self) {
        let taken = self.started.elapsed();
        if taken >= FELT {
            tracing::warn!(target: "slow", "{} took {} ms", self.work, taken.as_millis());
        }
    }
}

/// Writes what went wrong into the log and on the terminal that the application was
/// started from. It is for what no window can show.
pub fn complain(message: impl fmt::Display) {
    tracing::error!("{message}");
    eprintln!("retrowork: {message}");
}
