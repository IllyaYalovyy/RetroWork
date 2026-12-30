//! Carries connections between programs here and programs where the projects are.
//!
//! They go through the connection that the window has anyway, so nothing else has to be
//! open between the two computers.

use std::{
    collections::BTreeMap,
    fmt,
    io::{self, ErrorKind, Read as _, Write as _},
    net::{Shutdown, TcpStream},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use crossbeam_channel::{Receiver, bounded, select, unbounded};
use retrowork_host::{
    Route,
    place::Place,
    work::{Cancellation, Link, Lost, Never, Told, Work},
};
use serde::{Deserialize, Serialize};
use serde_bytes::ByteBuf;

pub(crate) const LOCALHOST: &str = "localhost";

/// A port that can be reached from there.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct There {
    /// The computer that has it, as it is known there.
    pub(crate) host: String,
    pub(crate) port: u16,
}

impl There {
    /// A port of the other computer itself.
    pub fn own(port: u16) -> Self {
        let host = LOCALHOST.into();
        Self { host, port }
    }

    /// What a program there connects with.
    pub fn address(&self) -> (&str, u16) {
        (&self.host, self.port)
    }

    /// Reads `8080`, or `db:5432` for a computer that the other one knows.
    pub fn read(text: &str) -> Option<Self> {
        let text = text.trim();
        let (host, port) = text.rsplit_once(':').unwrap_or((LOCALHOST, text));
        let port = port.parse().ok().filter(|port| *port > 0)?;
        let is_name = !host.is_empty() && !host.contains(char::is_whitespace);
        is_name.then(|| Self {
            host: host.into(),
            port,
        })
    }
}

impl fmt::Display for There {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.host {
            LOCALHOST => write!(formatter, "{}", self.port),
            host => write!(formatter, "{host}:{}", self.port),
        }
    }
}

/// Most bytes of a connection that travel in one message, and most messages that the
/// program at the other end has not taken yet.
const CHUNK: usize = 64 * 1024;
const MAX_ON_THE_WAY: usize = 16;

/// How often to look whether the end was asked for while a program takes nothing.
const PATIENCE: Duration = Duration::from_millis(200);
/// How long to wait when no connection can be taken, because too many are open.
const FULL: Duration = Duration::from_millis(100);

/// What a connection leads to there.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum End {
    /// The program that listens at this port.
    Port(There),
    /// The program that has come to a socket of ours, by its number.
    Caller(u64),
}

/// The connections of programs that have come to a socket of ours, and wait for their
/// [`CarryBytes`].
#[derive(Clone, Debug, Default)]
pub(crate) struct Callers(Arc<Mutex<BTreeMap<u64, UnixStream>>>);

impl Callers {
    /// Keeps a connection and returns its number.
    pub fn add(&self, stream: UnixStream) -> u64 {
        let mut waiting = self.waiting();
        let number = (waiting.last_key_value()).map_or(0, |(last, _)| last + 1);
        waiting.insert(number, stream);
        number
    }

    fn take(&self, number: u64) -> Option<UnixStream> {
        self.waiting().remove(&number)
    }

    fn waiting(&self) -> MutexGuard<'_, BTreeMap<u64, UnixStream>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the two ends of a connection tell each other.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Part {
    /// What a program has sent. After an empty part it sends nothing more.
    Bytes(ByteBuf),
    /// The program has taken one part of the other one.
    Taken,
}

/// Carries a connection with a program there.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CarryBytes(End);

impl Work for CarryBytes {
    const NAME: &'static str = "carry bytes";
    type Request = Part;
    type Event = Part;
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Part, Part>) -> Self::Answer {
        let stream = match self.0 {
            End::Port(there) => TcpStream::connect(there.address())
                .map(socket)
                .map_err(|error| error.to_string())?,
            End::Caller(number) => (place.shared::<Callers>().next())
                .and_then(|callers| callers.take(number))
                .ok_or("the program is gone")?,
        };
        relay(
            &stream,
            link.requests(),
            |part| link.tell(part),
            link.over(),
        )
        .map(drop)
        .map_err(|error| error.to_string())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Connects a program here with one there. `over` is the end of the work that wants it.
/// Without a thread for that, the program here finds its connection closed.
pub(crate) fn connect(stream: UnixStream, route: &Route, end: End, over: &Cancellation) {
    let (route, over) = (route.clone(), over.clone());
    let _ = (thread::Builder::new().name("connection".into())).spawn(move || {
        let (come, parts) = unbounded();
        let sink = move |told| match told {
            Told::Event(part) => come.send(part).is_ok(),
            // The channel closes, as this function goes away with the work.
            Told::Ended(_) => true,
        };
        let Ok(program) = route.start(CarryBytes(end), Arc::new(sink)) else {
            return;
        };
        let is_whole = relay(&stream, &parts, |part| program.send(part), &over);
        if is_whole.unwrap_or(false) {
            // The program there may need time to take the rest.
            parts.iter().for_each(drop);
        }
    });
}

/// Carries the connection with the program of this end. `parts` come from the other end,
/// and `send` hands it one, which does not work when it is gone. Returns when both programs
/// have sent all, which is `true`, or when one of them is gone.
fn relay(
    stream: &UnixStream,
    parts: &Receiver<Part>,
    send: impl Fn(Part) -> bool + Sync,
    over: &Cancellation,
) -> io::Result<bool> {
    stream.set_write_timeout(Some(PATIENCE))?;
    let (take, taken) = bounded(MAX_ON_THE_WAY);
    for _ in 0..MAX_ON_THE_WAY {
        let _ = take.try_send(());
    }
    // The other end sends no more than it may, so this stays short.
    let (write, to_write) = unbounded::<ByteBuf>();
    // Closes when both threads have ended.
    let (busy, done) = bounded::<Never>(0);
    let send = &send;
    thread::scope(move |scope| {
        let writes = busy.clone();
        let writer = thread::Builder::new()
            .name("to program".into())
            .spawn_scoped(scope, move || {
                let _writes = writes;
                let mut parts = to_write.iter().take_while(|bytes| !bytes.is_empty());
                let is_whole = parts.all(|bytes| {
                    let is_taken = give(stream, &bytes, over);
                    if is_taken {
                        // What has come is written also when the other end is gone.
                        send(Part::Taken);
                    }
                    is_taken
                });
                let _ = stream.shutdown(match is_whole {
                    true => Shutdown::Write,
                    false => Shutdown::Both,
                });
                is_whole
            })?;
        thread::Builder::new()
            .name("from program".into())
            .spawn_scoped(scope, move || {
                let _reads = busy;
                each_part(stream, |bytes| {
                    taken.recv().is_ok() && send(Part::Bytes(bytes))
                });
            })?;
        // One direction must not keep the other one waiting, so this only hands on.
        loop {
            select! {
                recv(parts) -> part => match part {
                    Ok(Part::Bytes(bytes)) => {
                        let _ = write.send(bytes);
                    }
                    Ok(Part::Taken) => {
                        let _ = take.try_send(());
                    }
                    Err(_) => {
                        // Nobody takes any more what this program sends.
                        let _ = stream.shutdown(Shutdown::Read);
                        break;
                    }
                },
                recv(done) -> _ => break,
            }
        }
        drop((take, write));
        Ok(writer.join().unwrap_or(false))
    })
}

/// Hands on what a program sends, and an empty part when it sends nothing more. Stops when
/// `take` returns false.
fn each_part(mut stream: &UnixStream, take: impl Fn(ByteBuf) -> bool) {
    let mut chunk = vec![0; CHUNK];
    loop {
        let count = match stream.read(&mut chunk) {
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            // Nothing comes from a program that is gone either.
            read => read.unwrap_or(0),
        };
        if !take(ByteBuf::from(&chunk[..count])) || count == 0 {
            return;
        }
    }
}

/// Lets a program take all bytes. Returns false if it is gone, or if it takes nothing when
/// the end was asked for.
fn give(mut stream: &UnixStream, mut bytes: &[u8], over: &Cancellation) -> bool {
    while !bytes.is_empty() {
        match stream.write(bytes) {
            Ok(count) if count > 0 => bytes = &bytes[count..],
            Err(error)
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
                    && !over.is_cancelled() => {}
            _ => return false,
        }
    }
    true
}

/// A connection through the network is used like one on the same computer once it is there.
pub(crate) fn socket(stream: TcpStream) -> UnixStream {
    // Short messages are sent at once. Without this they only take longer.
    let _ = stream.set_nodelay(true);
    OwnedFd::from(stream).into()
}

/// Hands on each connection that comes to the `listener` until the window lets go, which
/// closes `requests`.
pub(crate) fn each_caller(
    requests: &Receiver<Never>,
    listener: &impl AsFd,
    incoming: impl Iterator<Item = io::Result<UnixStream>>,
    mut take: impl FnMut(UnixStream),
) -> io::Result<()> {
    // Shutting it down ends the waiting, also when nobody can connect with it any more.
    let listening = UnixStream::from(listener.as_fd().try_clone_to_owned()?);
    let is_over = AtomicBool::new(false);
    thread::scope(|scope| {
        let over = &is_over;
        thread::Builder::new()
            .name("listening".into())
            .spawn_scoped(scope, move || {
                let _ = requests.recv();
                over.store(true, Ordering::SeqCst);
                let _ = listening.shutdown(Shutdown::Both);
            })?;
        for stream in incoming {
            match stream {
                _ if is_over.load(Ordering::SeqCst) => break,
                Ok(stream) => take(stream),
                Err(_) => thread::sleep(FULL),
            }
        }
        Ok(())
    })
}
