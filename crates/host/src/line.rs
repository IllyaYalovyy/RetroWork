//! A stream of bytes that outlives the connections that carry it.
//!
//! A network goes away and comes back, while programs at the other end go on. So each end
//! keeps what it has sent until the other one has it. A new connection begins with how
//! much each end has received, and goes on from there. Those who read and write the stream
//! notice a pause and nothing else.

use std::{
    collections::VecDeque,
    fmt,
    io::{self, Read, Write},
    pin::Pin,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Waker},
    thread,
};

use futures_lite::{AsyncRead, AsyncWrite};

use crate::lock;

/// Most bytes that are kept for the other end. Who writes more waits.
const MAX_KEPT: usize = 8 * 1024 * 1024;

/// How many bytes may wait to be read before no more are taken from the connection.
const MAX_ARRIVED: usize = 1024 * 1024;

/// After how many bytes the other end is told that they are here, when nothing else goes
/// there. It keeps them until then.
const MAX_UNTOLD: u64 = 256 * 1024;

/// Most bytes of a part, which is what a connection carries at once.
const MAX_PART: usize = 64 * 1024;

/// Bytes at the begin of a part: how many bytes its sender has received so far, and how
/// many follow.
const HEAD: usize = 12;

/// Stands for the number of bytes in the part that ends the stream.
const LAST: u32 = u32::MAX;

/// One end of the stream. Clones are the same end.
#[derive(Clone, Default)]
pub struct Line(Arc<Inner>);

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    /// Notified when a connection may go on or has to end.
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// What was written and the other end may not have yet.
    kept: VecDeque<u8>,
    /// How many bytes were written before those.
    confirmed: u64,
    /// How many of the kept ones the present connection has taken.
    given: usize,
    /// Nothing is written any more.
    is_finished: bool,
    /// The present connection has taken the part that says so.
    is_finish_given: bool,
    /// What has arrived and was not read yet.
    arrived: VecDeque<u8>,
    /// How many bytes have arrived at all, and how many of them the other end knows of.
    received: u64,
    told: u64,
    /// The other end writes nothing any more.
    is_over: bool,
    /// Why the stream cannot go on.
    broken: Option<String>,
    /// Grows with each connection that begins or ends. Only the newest one may go on.
    connection: u64,
    reader: Option<Waker>,
    writer: Option<Waker>,
}

/// Why a connection does not carry the stream any more.
#[derive(Debug)]
pub enum Break {
    /// The connection ended. Another one can go on from here.
    Ended(io::Error),
    /// Another connection has taken its place, or the stream was broken off.
    Replaced,
    /// At the other end is another stream, so this one cannot go on.
    Foreign,
}

impl fmt::Display for Break {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ended(error) => error.fmt(f),
            Self::Replaced => f.write_str("another connection is used"),
            Self::Foreign => f.write_str("the other end was started anew"),
        }
    }
}

impl std::error::Error for Break {}

impl From<io::Error> for Break {
    fn from(error: io::Error) -> Self {
        Self::Ended(error)
    }
}

impl Line {
    /// Carries the stream over a connection until the stream is over, and takes the place
    /// of a connection that still does.
    ///
    /// The caller has to end `input` when the connection is of no use any more, as this
    /// waits for more until then.
    pub fn carry(&self, mut input: impl Read, mut output: impl Write + Send) -> Result<(), Break> {
        let (connection, ours) = {
            let mut state = lock(&self.0.state);
            state.connection += 1;
            let written = state.confirmed + state.kept.len() as u64;
            (state.connection, [state.received, written])
        };
        self.0.changed.notify_all();
        output.write_all(&ours.map(u64::to_be_bytes).concat())?;
        output.flush()?;
        let mut theirs = [[0; 8]; 2];
        input.read_exact(theirs.as_flattened_mut())?;
        self.resume(connection, ours, theirs.map(u64::from_be_bytes))?;

        thread::scope(|scope| {
            let give = thread::Builder::new()
                .name("line".into())
                .spawn_scoped(scope, || self.give(connection, &mut output));
            let taken = give.map(|_| self.take(connection, &mut input));
            // Lets the other thread end.
            let mut state = lock(&self.0.state);
            if state.connection == connection {
                state.connection += 1;
            }
            drop(state);
            self.0.changed.notify_all();
            taken?
        })
    }

    /// Goes on from where the other end is. Each end tells how many bytes it has received
    /// and how many it has written.
    fn resume(&self, connection: u64, ours: [u64; 2], theirs: [u64; 2]) -> Result<(), Break> {
        let mut state = self.present(connection)?;
        if ours[0] > theirs[1] {
            return Err(Break::Foreign);
        }
        state.confirm(theirs[0])?;
        state.given = 0;
        state.is_finish_given = false;
        state.told = ours[0];
        Ok(())
    }

    /// The state, if this is still the newest connection.
    fn present(&self, connection: u64) -> Result<MutexGuard<'_, State>, Break> {
        let state = lock(&self.0.state);
        match state.connection == connection && state.broken.is_none() {
            true => Ok(state),
            false => Err(Break::Replaced),
        }
    }

    /// Sends parts for as long as this is the newest connection.
    fn give(&self, connection: u64, output: &mut impl Write) -> Result<(), Break> {
        loop {
            let mut state = self.present(connection)?;
            let Some(part) = state.next_part() else {
                drop(self.wait(state));
                continue;
            };
            drop(state);
            output.write_all(&part)?;
            output.flush()?;
        }
    }

    /// Receives parts until the stream is over.
    fn take(&self, connection: u64, input: &mut impl Read) -> Result<(), Break> {
        let mut bytes = vec![0; MAX_PART];
        loop {
            let mut head = [0; HEAD];
            if let Err(error) = input.read_exact(&mut head) {
                // The other end may see first that nothing more will come.
                return match lock(&self.0.state).is_done() {
                    true => Ok(()),
                    false => Err(error.into()),
                };
            }
            let (theirs, length) = head.split_at(8);
            let theirs = u64::from_be_bytes(theirs.try_into().expect("eight bytes"));
            let length = u32::from_be_bytes(length.try_into().expect("four bytes"));
            let count = if length == LAST { 0 } else { length as usize };
            let bytes = bytes.get_mut(..count).ok_or(Break::Foreign)?;
            input.read_exact(bytes)?;

            let mut state = self.present(connection)?;
            while state.arrived.len() > MAX_ARRIVED {
                drop(self.wait(state));
                state = self.present(connection)?;
            }
            state.confirm(theirs)?;
            state.arrived.extend(&*bytes);
            state.received += count as u64;
            state.is_over |= length == LAST;
            let is_done = state.is_done();
            let is_untold = state.received - state.told >= MAX_UNTOLD;
            let wakers = [state.reader.take(), state.writer.take()];
            drop(state);
            wakers.into_iter().flatten().for_each(Waker::wake);
            if is_untold {
                self.0.changed.notify_all();
            }
            if is_done {
                return Ok(());
            }
        }
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        (self.0.changed.wait(state)).unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes nothing more, which the other end learns after all that was written.
    pub fn finish(&self) {
        lock(&self.0.state).is_finished = true;
        self.0.changed.notify_all();
    }

    /// Ends the stream for good. Those who read and write it learn the reason.
    pub fn break_off(&self, reason: impl Into<String>) {
        let mut state = lock(&self.0.state);
        state.broken.get_or_insert(reason.into());
        let wakers = [state.reader.take(), state.writer.take()];
        drop(state);
        wakers.into_iter().flatten().for_each(Waker::wake);
        self.0.changed.notify_all();
    }

    /// Whether nothing is written here any more, so that a connection that ends is not
    /// missed.
    pub fn is_finished(&self) -> bool {
        let state = lock(&self.0.state);
        state.is_finished || state.broken.is_some()
    }
}

impl State {
    /// Forgets what the other end has received by now.
    fn confirm(&mut self, theirs: u64) -> Result<(), Break> {
        let had = theirs.checked_sub(self.confirmed);
        let had = had.and_then(|had| usize::try_from(had).ok());
        let had = had.filter(|had| *had <= self.given).ok_or(Break::Foreign)?;
        self.kept.drain(..had);
        self.given -= had;
        self.confirmed = theirs;
        Ok(())
    }

    /// What the present connection sends next, if there is something.
    fn next_part(&mut self) -> Option<Vec<u8>> {
        let count = (self.kept.len() - self.given).min(MAX_PART);
        let is_last = count == 0 && self.is_finished && !self.is_finish_given;
        if count == 0 && !is_last && self.received - self.told < MAX_UNTOLD {
            return None;
        }
        let length = if is_last { LAST } else { count as u32 };
        let mut part = Vec::with_capacity(HEAD + count);
        part.extend(self.received.to_be_bytes());
        part.extend(length.to_be_bytes());
        part.extend(self.kept.range(self.given..self.given + count));
        self.given += count;
        self.told = self.received;
        self.is_finish_given |= is_last;
        Some(part)
    }

    /// Whether both ends have said all.
    fn is_done(&self) -> bool {
        self.is_over && self.is_finish_given
    }

    fn broken(&self) -> Option<io::Error> {
        self.broken.clone().map(io::Error::other)
    }
}

impl AsyncRead for Line {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let mut state = lock(&self.0.state);
        if !state.arrived.is_empty() {
            let was_full = state.arrived.len() > MAX_ARRIVED;
            let read = state.arrived.read(buffer);
            drop(state);
            if was_full {
                self.0.changed.notify_all();
            }
            return Poll::Ready(read);
        }
        if let Some(error) = state.broken() {
            return Poll::Ready(Err(error));
        }
        if state.is_over {
            return Poll::Ready(Ok(0));
        }
        state.reader = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl AsyncWrite for Line {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut state = lock(&self.0.state);
        if let Some(error) = state.broken() {
            return Poll::Ready(Err(error));
        }
        if state.is_finished {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        let count = bytes.len().min(MAX_KEPT - state.kept.len());
        if count == 0 && !bytes.is_empty() {
            state.writer = Some(cx.waker().clone());
            return Poll::Pending;
        }
        state.kept.extend(&bytes[..count]);
        drop(state);
        self.0.changed.notify_all();
        Poll::Ready(Ok(count))
    }

    /// What was written is sent as soon as there is a connection.
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.finish();
        Poll::Ready(Ok(()))
    }
}
