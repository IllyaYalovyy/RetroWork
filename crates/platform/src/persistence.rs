//! Background writers with coalesced snapshots and explicit flushes.

use crate::{Inbox, PersistedState, StateStore};
use std::{
    io,
    sync::{Arc, Condvar, Mutex, atomic::AtomicBool},
    time::{Duration, Instant},
};

/// A cloneable handle for waiting on persistence without borrowing the UI.
/// It covers the session state and, when configured, crash-recovery snapshots.
#[derive(Clone)]
pub struct Persistence {
    pub(crate) state: Option<Writer<PersistedState>>,
    pub(crate) recovery: Option<Writer<crate::recovery::Snapshot>>,
}

impl Persistence {
    /// Waits for every writer's newest requested snapshot to be saved or attempted and refused.
    /// Never call this on the UI thread during normal interaction.
    pub fn flush(&self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let left = || deadline.saturating_duration_since(Instant::now());
        let state = self
            .state
            .as_ref()
            .map_or(Ok(()), |writer| writer.flush(left()));
        let recovery = (self.recovery.as_ref()).map_or(Ok(()), |writer| writer.flush(left()));
        state.and(recovery)
    }

    /// Rejects new snapshots, flushes pending ones, and stops further writes.
    /// A filesystem call already in progress may outlive the timeout.
    pub fn shutdown(&self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let left = || deadline.saturating_duration_since(Instant::now());
        let state = (self.state.as_ref()).map_or(Ok(()), |writer| writer.shutdown(left()));
        let recovery = (self.recovery.as_ref()).map_or(Ok(()), |writer| writer.shutdown(left()));
        state.and(recovery)
    }
}

/// Work to finish off the UI thread before a normal application exit.
pub struct Shutdown {
    pub(crate) persistence: Option<Persistence>,
    pub(crate) workers: Vec<ShutdownWorker>,
}

/// A module worker that normal shutdown waits for.
pub enum ShutdownWorker {
    /// Cleanup without a separate operation result.
    Cleanup(std::thread::JoinHandle<()>),
    /// Cleanup that can report an operation failure.
    Fallible(std::thread::JoinHandle<Result<(), String>>),
    /// Process package cleanup. The flag stays set while a launch may produce
    /// a process group that shutdown has not yet been able to signal.
    Process {
        /// Worker that stops and reaps the group.
        worker: std::thread::JoinHandle<()>,
        /// Records whether shutdown must keep the application alive for launch.
        launching: Arc<AtomicBool>,
    },
}

impl From<std::thread::JoinHandle<()>> for ShutdownWorker {
    fn from(worker: std::thread::JoinHandle<()>) -> Self {
        Self::Cleanup(worker)
    }
}

impl ShutdownWorker {
    pub(crate) fn process_launch(&self) -> Option<Arc<AtomicBool>> {
        match self {
            Self::Process { launching, .. } => Some(Arc::clone(launching)),
            _ => None,
        }
    }

    fn join(self) -> Result<(), String> {
        match self {
            Self::Cleanup(worker) | Self::Process { worker, .. } => worker.join().map(|()| Ok(())),
            Self::Fallible(worker) => worker.join(),
        }
        .map_err(|_| "a module cleanup worker panicked".to_owned())?
    }
}

impl Shutdown {
    /// Flushes persistence within its timeout, then waits for module cleanup.
    /// Dropping the handle leaves the workers running without waiting for them.
    pub fn shutdown(self, persistence_timeout: Duration) -> Result<(), String> {
        let saved = self
            .persistence
            .map_or(Ok(()), |writer| writer.shutdown(persistence_timeout));
        let mut errors: Vec<_> = saved.err().into_iter().collect();
        for worker in self.workers {
            errors.extend(worker.join().err());
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }
}

/// One background thread that writes the newest submitted snapshot of type `T`.
pub(crate) struct Writer<T> {
    shared: Arc<(Mutex<State<T>>, Condvar)>,
}

impl<T> Clone for Writer<T> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

/// Only the newest requested snapshot is retained alongside save progress.
struct State<T> {
    desired: Option<(u64, T)>,
    saved: u64,
    attempts: u64,
    error: Option<(u64, String)>,
    retry_at: Instant,
    accepting: bool,
    stopping: bool,
}

impl Writer<PersistedState> {
    /// Writes session state to `store` as soon as it changes.
    pub(crate) fn state(store: StateStore, inbox: Inbox) -> io::Result<Self> {
        Self::start(
            "state-writer",
            Duration::ZERO,
            move |state| store.save(state).map(|_| ()),
            wake(inbox),
        )
    }
}

/// Lets the UI notice a finished write, for example to report a new error.
pub(crate) fn wake(inbox: Inbox) -> impl Fn() + Send + 'static {
    move || {
        let _ = inbox.post_blocking(Box::new(|_| {}));
    }
}

impl<T: Clone + PartialEq + Send + 'static> Writer<T> {
    /// Starts the only writer of one file. After a successful write the next one
    /// waits at least `interval`, so rapid changes are coalesced; explicit flushes
    /// skip that wait. Failures are retried with exponential backoff.
    pub(crate) fn start(
        name: &str,
        interval: Duration,
        write: impl Fn(&T) -> io::Result<()> + Send + 'static,
        notify: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        let shared = Arc::new((
            Mutex::new(State::<T> {
                desired: None,
                saved: 0,
                attempts: 0,
                error: None,
                retry_at: Instant::now(),
                accepting: true,
                stopping: false,
            }),
            Condvar::new(),
        ));
        let worker = Arc::clone(&shared);
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let mut failures = 0u32;
                loop {
                    let (revision, snapshot) = {
                        let mut state = worker.0.lock().unwrap();
                        loop {
                            if state.stopping {
                                return;
                            }
                            if let Some((revision, snapshot)) = &state.desired
                                && *revision > state.saved
                                && Instant::now() >= state.retry_at
                            {
                                break (*revision, snapshot.clone());
                            }
                            state = if state
                                .desired
                                .as_ref()
                                .is_some_and(|(revision, _)| *revision > state.saved)
                            {
                                let delay =
                                    state.retry_at.saturating_duration_since(Instant::now());
                                worker.1.wait_timeout(state, delay).unwrap().0
                            } else {
                                worker.1.wait(state).unwrap()
                            };
                        }
                    };
                    let result = write(&snapshot);
                    {
                        let mut state = worker.0.lock().unwrap();
                        state.attempts += 1;
                        match result {
                            Ok(()) => {
                                state.saved = revision;
                                state.error = None;
                                failures = 0;
                                state.retry_at = Instant::now() + interval;
                            }
                            Err(error) => {
                                failures = (failures + 1).min(8);
                                state.error = Some((revision, error.to_string()));
                                state.retry_at = Instant::now()
                                    + Duration::from_millis(100 * (1u64 << (failures - 1)));
                            }
                        }
                        worker.1.notify_all();
                    }
                    notify();
                }
            })?;
        Ok(Self { shared })
    }

    /// Coalesces a changed snapshot; a failed snapshot remains dirty and is retried.
    pub(crate) fn submit(&self, snapshot: T) {
        let mut state = self.shared.0.lock().unwrap();
        if !state.accepting
            || state.stopping
            || state
                .desired
                .as_ref()
                .is_some_and(|(_, old)| old == &snapshot)
        {
            return;
        }
        let revision = state
            .desired
            .as_ref()
            .map_or(1, |(revision, _)| revision + 1);
        state.desired = Some((revision, snapshot));
        self.shared.1.notify_all();
    }

    pub(crate) fn error(&self) -> Option<String> {
        self.shared
            .0
            .lock()
            .unwrap()
            .error
            .as_ref()
            .map(|(_, error)| error.clone())
    }

    /// Waits for an attempt at the requested revision or a newer one that supersedes it.
    pub(crate) fn flush(&self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let mut state = self.shared.0.lock().unwrap();
        let revision = state.desired.as_ref().map_or(0, |(revision, _)| *revision);
        let mut attempts = state.attempts;
        state.retry_at = Instant::now();
        self.shared.1.notify_all();
        loop {
            if state.saved >= revision {
                return Ok(());
            }
            let completed = state.attempts > attempts;
            if completed
                && let Some((failed_revision, error)) = &state.error
                && *failed_revision >= revision
            {
                return Err(error.clone());
            }
            if state.stopping {
                return Err("persistence has stopped".into());
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err("timed out waiting for state persistence".into());
            };
            if completed {
                // The older write may have set a new delay while flush was waiting.
                attempts = state.attempts;
                state.retry_at = Instant::now();
                self.shared.1.notify_all();
            }
            state = self.shared.1.wait_timeout(state, remaining).unwrap().0;
        }
    }

    /// Rejects new snapshots, flushes pending state, and stops further writes.
    pub(crate) fn shutdown(&self, timeout: Duration) -> Result<(), String> {
        self.shared.0.lock().unwrap().accepting = false;
        let result = self.flush(timeout);
        self.stop();
        result
    }

    /// Prevents further writes after the current filesystem call returns.
    pub(crate) fn stop(&self) {
        self.shared.0.lock().unwrap().stopping = true;
        self.shared.1.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    fn snapshot(name: &str) -> PersistedState {
        let mut state = PersistedState::default();
        state.active_views.insert("left".into(), name.into());
        state
    }

    #[test]
    fn blocked_writes_do_not_block_submission_and_only_the_latest_pending_state_is_written() {
        let (started, starts) = mpsc::channel();
        let (release, releases) = mpsc::channel();
        let written = Arc::new(Mutex::new(Vec::new()));
        let values = Arc::clone(&written);
        let writer = Writer::start(
            "test-writer",
            Duration::ZERO,
            move |state: &PersistedState| {
                started.send(()).unwrap();
                releases.recv().unwrap();
                values.lock().unwrap().push(state.clone());
                Ok(())
            },
            || {},
        )
        .unwrap();
        writer.submit(snapshot("first"));
        starts.recv_timeout(Duration::from_secs(2)).unwrap();
        writer.submit(snapshot("middle"));
        writer.submit(snapshot("last"));
        assert!(
            writer
                .flush(Duration::from_millis(10))
                .unwrap_err()
                .contains("timed out")
        );
        release.send(()).unwrap();
        starts.recv_timeout(Duration::from_secs(2)).unwrap();
        release.send(()).unwrap();
        writer.flush(Duration::from_secs(2)).unwrap();
        assert_eq!(
            *written.lock().unwrap(),
            [snapshot("first"), snapshot("last")]
        );
        writer.stop();
    }

    #[test]
    fn rapid_changes_wait_for_the_interval_unless_flushed() {
        let (written, writes) = mpsc::channel();
        let writer = Writer::start(
            "test-writer",
            Duration::from_secs(60),
            move |state: &PersistedState| {
                written.send(state.clone()).unwrap();
                Ok(())
            },
            || {},
        )
        .unwrap();
        writer.submit(snapshot("first"));
        assert_eq!(
            writes.recv_timeout(Duration::from_secs(2)).unwrap(),
            snapshot("first")
        );
        writer.submit(snapshot("second"));
        writer.submit(snapshot("third"));
        assert!(writes.recv_timeout(Duration::from_millis(200)).is_err());
        writer.flush(Duration::from_secs(2)).unwrap();
        assert_eq!(writes.try_recv().unwrap(), snapshot("third"));
        writer.stop();
    }

    #[test]
    fn a_failed_snapshot_can_be_retried_without_changing_it() {
        let fail = Arc::new(AtomicBool::new(true));
        let failing = Arc::clone(&fail);
        let writer = Writer::start(
            "test-writer",
            Duration::ZERO,
            move |_: &PersistedState| {
                if failing.load(Ordering::SeqCst) {
                    Err(io::Error::other("storage unavailable"))
                } else {
                    Ok(())
                }
            },
            || {},
        )
        .unwrap();
        writer.submit(snapshot("same"));
        assert!(writer.flush(Duration::from_secs(2)).is_err());
        fail.store(false, Ordering::SeqCst);
        writer.flush(Duration::from_secs(2)).unwrap();
        assert_eq!(writer.error(), None);
        writer.stop();
    }

    #[test]
    fn flush_saves_the_latest_snapshot_despite_backoff_from_a_superseded_failure() {
        let (started, starts) = mpsc::channel();
        let (release, releases) = mpsc::channel();
        let old = snapshot("old");
        let writer = Writer::start(
            "test-writer",
            Duration::ZERO,
            {
                let old = old.clone();
                move |state: &PersistedState| {
                    if *state == old {
                        started.send(()).unwrap();
                        releases.recv().unwrap();
                        Err(io::Error::other("old write failed"))
                    } else {
                        Ok(())
                    }
                }
            },
            || {},
        )
        .unwrap();
        writer.submit(old);
        let flush_during_write = || {
            // Release the write only after flush has captured its target revision.
            let parked_until = Instant::now() + Duration::from_secs(60);
            writer.shared.0.lock().unwrap().retry_at = parked_until;
            std::thread::scope(|scope| {
                let flushing = scope.spawn(|| writer.flush(Duration::from_secs(2)));
                let (state, _) = writer
                    .shared
                    .1
                    .wait_timeout_while(
                        writer.shared.0.lock().unwrap(),
                        Duration::from_secs(2),
                        |state| state.retry_at == parked_until,
                    )
                    .unwrap();
                assert_ne!(state.retry_at, parked_until);
                drop(state);
                release.send(()).unwrap();
                flushing.join().unwrap()
            })
        };
        for _ in 0..5 {
            starts.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(flush_during_write(), Err("old write failed".into()));
        }
        // The sixth failure would put the writer to sleep for 3.2 seconds.
        starts.recv_timeout(Duration::from_secs(5)).unwrap();
        writer.submit(snapshot("new"));
        assert_eq!(flush_during_write(), Ok(()));
        writer.stop();
    }

    #[test]
    fn shutdown_times_out_without_starting_another_write() {
        let (started, starts) = mpsc::channel();
        let (release, releases) = mpsc::channel();
        let (finished, finishes) = mpsc::channel();
        let writer = Writer::start(
            "test-writer",
            Duration::ZERO,
            move |_: &PersistedState| {
                started.send(()).unwrap();
                releases.recv().unwrap();
                Ok(())
            },
            move || finished.send(()).unwrap(),
        )
        .unwrap();
        writer.submit(snapshot("active"));
        starts.recv_timeout(Duration::from_secs(2)).unwrap();
        writer.submit(snapshot("pending"));
        assert!(
            writer
                .shutdown(Duration::from_millis(10))
                .unwrap_err()
                .contains("timed out")
        );
        writer.submit(snapshot("rejected"));
        release.send(()).unwrap();
        finishes.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            starts.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert!(writer.flush(Duration::from_secs(2)).is_err());
    }
}
