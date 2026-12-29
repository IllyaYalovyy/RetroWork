//! A window and a helper program at the two ends of a byte stream.
//!
//! Each work has a stream of its own on the connection, whose flow is controlled
//! separately. So a work whose output nobody takes does not hold up the others,
//! and a long message lets short ones through.

use std::{
    collections::VecDeque,
    future::{pending, poll_fn},
    io,
    pin::{Pin, pin},
    sync::{Arc, Condvar, Mutex, PoisonError},
    task::{Context, Poll},
    thread,
    time::Duration,
};

use async_executor::LocalExecutor;
use futures_lite::{
    AsyncRead, AsyncWrite, AsyncWriteExt as _, Stream as _,
    future::{block_on, or},
    io::{BufReader, split},
};

use crate::{
    lock,
    place::Place,
    running::Running,
    wire::{self, Arrived, Kind},
    work::{Cancellation, Handle, Lost, MAX_WAITING_REQUESTS, Sink, Told, Work, spawn},
};

/// Works that can run at the same time.
const MAX_STREAMS: usize = 4096;

/// How long to wait for the reason after a stream has ended without an answer.
const REASON_LIMIT: Duration = Duration::from_secs(1);

/// Makes the message of a request. That can take long, so the window leaves it to the
/// thread of the work.
type Request = Box<dyn FnOnce() -> Result<Vec<u8>, Lost> + Send>;

/// A helper program at the other end of a connection. The connection ends with
/// its last clone and its last work.
#[derive(Clone)]
pub struct Connection {
    /// Asks for new streams.
    streams: async_channel::Sender<async_channel::Sender<yamux::Stream>>,
    broken: Arc<Broken>,
    running: Arc<Running>,
}

/// Why a connection ended.
#[derive(Default)]
struct Broken {
    reason: Mutex<Option<String>>,
    /// Notified when there is a reason.
    known: Condvar,
}

impl Connection {
    /// Talks to a helper through what it writes and what it reads.
    pub fn new(
        input: impl AsyncRead + Send + Unpin + 'static,
        output: impl AsyncWrite + Send + Unpin + 'static,
    ) -> io::Result<Self> {
        let (streams, wanted) = async_channel::unbounded();
        let connection = connection(Both { input, output }, yamux::Mode::Client);
        let broken = Arc::<Broken>::default();
        let known = Arc::clone(&broken);
        thread::Builder::new()
            .name("helper connection".into())
            .spawn(move || {
                // A helper answers and never asks, so its streams are not taken.
                let ended = block_on(drive(connection, wanted, drop));
                let reason = match ended {
                    Ok(()) => "the helper ended".to_owned(),
                    Err(error) => cause(&error).to_string(),
                };
                *lock(&known.reason) = Some(reason);
                known.known.notify_all();
            })?;
        Ok(Self {
            streams,
            broken,
            running: Arc::default(),
        })
    }

    /// Starts a work, which ends when the handle is dropped. The sink hears of
    /// everything else, also of a lost connection.
    ///
    /// Fails only when this program can start no more threads.
    pub fn start<W: Work>(&self, work: W, sink: Sink<W>) -> Result<Handle<W::Request>, Lost> {
        let (sender, requests) = async_channel::bounded::<Request>(MAX_WAITING_REQUESTS);
        let over = Cancellation::waking({
            let sender = sender.clone();
            move || {
                sender.close();
            }
        });
        let handle = Handle::new(
            move |request| {
                let encode = move || wire::encode(Kind::Asked, &request);
                sender.try_send(Box::new(encode)).is_ok()
            },
            over.clone(),
        );
        let connection = self.clone();
        let running = self.running.note(over.clone());
        let follow = move || {
            let hear = |event: Arrived| {
                let event = event.decode()?;
                // Taken as well when nobody listens, as the work waits otherwise.
                if !over.is_cancelled() || W::unheard(Told::Event(&event)).is_some() {
                    sink(Told::Event(event));
                }
                Ok(())
            };
            let answer = wire::encode(Kind::Asked, &work)
                .and_then(|work| block_on(connection.follow(W::NAME, &work, requests, &hear)))
                .and_then(|answer| answer.decode());
            sink(Told::Ended(answer.unwrap_or_else(W::lost)));
        };
        spawn(W::NAME, running, Box::new(follow))?;
        Ok(handle)
    }

    /// Asks all works to end, and those that start later as well. Returns whether
    /// they did so within `limit`.
    pub fn close(&self, limit: Duration) -> bool {
        self.running.close(limit)
    }

    /// Ends the connection, also while there are clones of it. All works have to have
    /// ended. Later ones find no helper.
    pub fn end(&self) {
        self.streams.close();
    }

    /// Starts a work at the helper, and carries requests to it and events from it
    /// until it answers. `hear` may hold up this future, but no other.
    async fn follow(
        &self,
        name: &str,
        work: &[u8],
        requests: async_channel::Receiver<Request>,
        hear: &dyn Fn(Arrived) -> Result<(), Lost>,
    ) -> Result<Arrived, Lost> {
        let mut start = wire::encode(Kind::Asked, &name)?;
        start.extend(work);
        let (input, mut output) = split(self.open().await?);
        let send = async {
            let mut message = start;
            // Without a connection there is no answer either, which says why.
            while wire::write(&mut output, &message).await.is_ok()
                && let Ok(request) = requests.recv().await
            {
                message = request()?;
            }
            // Ends the work at the helper, which answers after that.
            let _ = output.close().await;
            pending().await
        };
        let receive = async {
            let mut input = BufReader::new(input);
            while let Ok(Some(message)) = wire::read(&mut input).await {
                match message.kind {
                    Kind::Event => hear(message)?,
                    Kind::Answer => return Ok(message),
                    Kind::Lost | Kind::Asked => return Err(message.decode()?),
                }
            }
            Err(self.broken())
        };
        or(send, receive).await
    }

    async fn open(&self) -> Result<yamux::Stream, Lost> {
        let (reply, opened) = async_channel::bounded(1);
        if self.streams.send(reply).await.is_ok()
            && let Ok(stream) = opened.recv().await
        {
            Ok(stream)
        } else {
            Err(self.broken())
        }
    }

    /// Why nothing arrives any more. Waits for the end of the connection, which the
    /// streams learn of before its reason is known.
    fn broken(&self) -> Lost {
        let reason = lock(&self.broken.reason);
        let (reason, _) = (self.broken.known)
            .wait_timeout_while(reason, REASON_LIMIT, |reason| reason.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        let reason = reason.as_deref();
        Lost::Disconnected(reason.unwrap_or("the helper gave no answer").into())
    }
}

/// What an error comes from in the end.
fn cause<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> &'a (dyn std::error::Error + 'static) {
    error.source().map_or(error, cause)
}

/// Runs the works of a window at the other end of a connection, until it goes
/// away. Works may still run then, see [`Place::close`].
pub fn serve(
    place: &Place,
    input: impl AsyncRead + Send + Unpin + 'static,
    output: impl AsyncWrite + Send + Unpin + 'static,
) -> io::Result<()> {
    let connection = connection(Both { input, output }, yamux::Mode::Server);
    // Kept, as the connection would end with it.
    let (_streams, wanted) = async_channel::bounded(1);
    let executor = LocalExecutor::new();
    let accept = |stream| executor.spawn(serve_work(place.clone(), stream)).detach();
    block_on(executor.run(drive(connection, wanted, accept))).map_err(io::Error::other)
}

/// Starts the work that a new stream asks for, and carries requests to it and
/// messages from it until it ends.
async fn serve_work(place: Place, stream: yamux::Stream) {
    let (input, mut output) = split(stream);
    let mut input = BufReader::new(input);
    let (Ok(Some(name)), Ok(Some(work))) =
        (wire::read(&mut input).await, wire::read(&mut input).await)
    else {
        return;
    };
    let (messages, told) = async_channel::bounded(1);
    let started = name.decode::<String>().and_then(|name| {
        let starter = place.works().starter(&name);
        starter.ok_or_else(|| Lost::NotStarted(format!("the helper does not know `{name}`")))?(
            &place, work, messages,
        )
    });
    let work = match started {
        Ok(work) => work,
        Err(lost) => {
            if let Ok(lost) = wire::encode(Kind::Lost, &lost) {
                let _ = wire::write(&mut output, &lost).await;
            }
            let _ = output.close().await;
            return;
        }
    };
    let send = async {
        while let Ok(message) = told.recv().await
            && wire::write(&mut output, &message).await.is_ok()
        {}
        let _ = output.close().await;
    };
    let receive = async {
        while let Ok(Some(request)) = wire::read(&mut input).await
            && work.send(request)
        {}
        // The window let go of the work, or the work has ended.
        drop(work);
        pending().await
    };
    or(send, receive).await;
}

fn connection<T: AsyncRead + AsyncWrite + Unpin>(
    stream: T,
    mode: yamux::Mode,
) -> yamux::Connection<T> {
    let mut config = yamux::Config::default();
    config.set_max_connection_receive_window(None);
    config.set_max_num_streams(MAX_STREAMS);
    yamux::Connection::new(stream, config, mode)
}

/// Moves the bytes of all streams, until the connection breaks or nobody can ask
/// for a stream any more.
async fn drive<T: AsyncRead + AsyncWrite + Unpin>(
    mut connection: yamux::Connection<T>,
    wanted: async_channel::Receiver<async_channel::Sender<yamux::Stream>>,
    mut accept: impl FnMut(yamux::Stream),
) -> Result<(), yamux::ConnectionError> {
    let mut wanted = pin!(wanted);
    let mut waiting = VecDeque::new();
    let mut is_closing = false;
    let ended = poll_fn(|cx| {
        loop {
            while !is_closing {
                match wanted.as_mut().poll_next(cx) {
                    Poll::Ready(Some(reply)) => waiting.push_back(reply),
                    Poll::Ready(None) => is_closing = true,
                    Poll::Pending => break,
                }
            }
            if is_closing && waiting.is_empty() {
                return connection.poll_close(cx);
            }
            if !waiting.is_empty()
                && let Poll::Ready(stream) = connection.poll_new_outbound(cx)?
                && let Some(reply) = waiting.pop_front()
            {
                // Nobody waits for it any more when this fails.
                let _ = reply.try_send(stream);
                continue;
            }
            match connection.poll_next_inbound(cx) {
                Poll::Ready(Some(stream)) => accept(stream?),
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Pending => return Poll::Pending,
            }
        }
    })
    .await;
    // The channel would keep what was asked in the last moment, without an answer.
    wanted.close();
    while wanted.try_recv().is_ok() {}
    ended
}

/// One stream made of two that go one way each.
struct Both<I, O> {
    input: I,
    output: O,
}

impl<I: AsyncRead + Unpin, O: Unpin> AsyncRead for Both<I, O> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.input).poll_read(cx, buffer)
    }
}

impl<I: Unpin, O: AsyncWrite + Unpin> AsyncWrite for Both<I, O> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.output).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.output).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.output).poll_close(cx)
    }
}

#[cfg(test)]
mod tests {
    use crossbeam_channel::{Receiver, Sender, bounded};
    use serde::{Deserialize, Serialize};

    use super::*;
    use crate::work::Question;

    /// An input that breaks when the test wants it, while the connection waits for that.
    struct Breaks {
        is_read: Sender<()>,
        breaks: Receiver<()>,
    }

    impl AsyncRead for Breaks {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            let _ = self.is_read.send(());
            let _ = self.breaks.recv();
            Poll::Ready(Err(io::Error::other("it broke")))
        }
    }

    #[derive(Serialize, Deserialize)]
    struct Nothing;

    impl Question for Nothing {
        const NAME: &'static str = "nothing";
        type Answer = String;

        fn answer(self, _: &Place) -> String {
            String::new()
        }

        fn lost(lost: Lost) -> String {
            lost.into()
        }
    }

    #[test]
    fn a_work_that_starts_while_the_connection_breaks_hears_of_it() {
        let (is_read, reads) = bounded(1);
        let (breaks_now, breaks) = bounded(0);
        let input = Breaks { is_read, breaks };
        let connection = Connection::new(input, futures_lite::io::sink()).unwrap();
        reads.recv().unwrap();
        let (tell, told) = bounded(1);
        let sink = move |told| match told {
            Told::Event(never) => match never {},
            Told::Ended(answer) => tell.send(answer).is_ok(),
        };
        let _work = connection.start(Nothing, Arc::new(sink)).unwrap();
        while connection.streams.is_empty() {
            thread::yield_now();
        }
        drop(breaks_now);
        let answer = told.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(answer, "the connection is lost: it broke");
        assert!(connection.close(Duration::from_secs(20)));
    }
}
