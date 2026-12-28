//! A helper on a thread of this program, for tests.

use std::{
    io::{self, Read as _, Write as _},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use async_io::Async;

use crate::{Connection, place::Place, serve};

impl Connection {
    /// Reaches a place of this program like one on another computer. Everything takes
    /// `delay` longer each way.
    pub fn loopback(place: Place, delay: Duration) -> io::Result<Self> {
        let (window, end) = UnixStream::pair()?;
        let helper = match delay.is_zero() {
            true => end,
            false => later(end, delay)?,
        };
        let (input, output) = (Async::new(helper.try_clone()?)?, Async::new(helper)?);
        thread::Builder::new()
            .name("helper".into())
            .spawn(move || serve(&place, input, output))?;
        Self::new(Async::new(window.try_clone()?)?, Async::new(window)?)
    }
}

/// Another end of a connection, where everything arrives `delay` later than at `end`.
fn later(end: UnixStream, delay: Duration) -> io::Result<UnixStream> {
    let (middle, later) = UnixStream::pair()?;
    pass_on(end.try_clone()?, middle.try_clone()?, delay)?;
    pass_on(middle, end, delay)?;
    Ok(later)
}

/// Passes on what arrives, each byte `delay` after it came.
fn pass_on(mut from: UnixStream, mut to: UnixStream, delay: Duration) -> io::Result<()> {
    let (send, arrived) = mpsc::channel::<(Instant, Vec<u8>)>();
    let named = || thread::Builder::new().name("delay".into());
    named().spawn(move || {
        for (due, bytes) in arrived {
            thread::sleep(due.saturating_duration_since(Instant::now()));
            if to.write_all(&bytes).is_err() {
                return;
            }
        }
        let _ = to.shutdown(Shutdown::Write);
    })?;
    named().spawn(move || {
        let mut buffer = vec![0; 64 * 1024];
        while let Ok(count @ 1..) = from.read(&mut buffer) {
            let bytes = buffer[..count].to_vec();
            if send.send((Instant::now() + delay, bytes)).is_err() {
                return;
            }
        }
    })?;
    Ok(())
}
