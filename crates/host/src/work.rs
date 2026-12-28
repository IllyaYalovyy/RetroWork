//! Work that runs beside the files of a window.
//!
//! A window never touches the files it shows. It starts a [`Work`], which runs
//! at the [`Place`] of the files: on a thread of this program, or in a helper
//! program on another computer or in a container. Both ends only exchange
//! [messages](Message), so a work does not know which of the two it is.

use std::{
    any::{Any, TypeId, type_name},
    collections::{BTreeMap, HashMap},
    fmt,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use crossbeam_channel::{Receiver, TrySendError, bounded};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    lock,
    place::Place,
    wire::{self, Arrived, Kind},
};

/// Requests that may wait for a work. A window sends what its user does, so only
/// a work that hangs gets this far behind.
pub(crate) const MAX_WAITING_REQUESTS: usize = 4096;

/// Data that can travel between a window and the place of its files.
///
/// It must not have an option directly inside another one, because `Some(None)`
/// arrives as `None`.
pub trait Message: Serialize + DeserializeOwned + Send + 'static {}

impl<T: Serialize + DeserializeOwned + Send + 'static> Message for T {}

/// The message of a work that has none to send or to take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Never {}

/// Work that runs beside the files. The value itself says what is to be done.
pub trait Work: Message {
    /// Tells the work from all others.
    const NAME: &'static str;
    /// What the window sends while the work runs.
    type Request: Message;
    /// What the work tells the window while it runs.
    type Event: Message;
    /// What the work ends with.
    type Answer: Message;

    /// Does the work on a thread of its own. It should end soon after it
    /// [is over](Link::is_over).
    fn run(self, place: &Place, link: &Link<Self::Request, Self::Event>) -> Self::Answer;

    /// The answer when the work could not give one.
    fn lost(lost: Lost) -> Self::Answer;

    /// What the user has to know of something that nobody heard, because the window let
    /// go of the work before. That is mostly nothing. It matters if something is lost
    /// that the user did, such as a last change that cannot be written.
    fn unheard(_told: Told<&Self::Event, &Self::Answer>) -> Option<String> {
        None
    }
}

/// Work that only gives an answer.
pub trait Question: Message {
    /// Tells the question from all other works.
    const NAME: &'static str;
    /// What answers it.
    type Answer: Message;

    /// Finds the answer on a thread of its own.
    fn answer(self, place: &Place) -> Self::Answer;

    /// The answer when none could be given.
    fn lost(lost: Lost) -> Self::Answer;
}

impl<Q: Question> Work for Q {
    const NAME: &'static str = Q::NAME;
    type Request = Never;
    type Event = Never;
    type Answer = Q::Answer;

    fn run(self, place: &Place, _: &Link<Never, Never>) -> Self::Answer {
        self.answer(place)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Q::lost(lost)
    }
}

/// Why a work gave no answer of its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum Lost {
    /// The work broke off with a programming error.
    #[error("RetroWork made a mistake: {0}")]
    Crashed(String),
    /// Nothing could be started for it.
    #[error("cannot start the work: {0}")]
    NotStarted(String),
    /// A message could not be written or read.
    #[error("cannot exchange data: {0}")]
    Unreadable(String),
    /// The other side is gone.
    #[error("the connection is lost: {0}")]
    Disconnected(String),
}

/// Lost work often answers with the reason as text.
impl From<Lost> for String {
    fn from(lost: Lost) -> Self {
        lost.to_string()
    }
}

/// Lets one side end what the other is doing.
#[derive(Clone, Default)]
pub struct Cancellation(Arc<Signal>);

#[derive(Default)]
struct Signal {
    is_set: AtomicBool,
    /// Wakes the side that is to end. It can be called more than once.
    wake: Option<Box<dyn Fn() + Send + Sync>>,
    /// Why the work cannot go on, when nobody chose to end it.
    failure: Mutex<Option<Lost>>,
}

impl Cancellation {
    /// Calls `wake` when the end is asked for.
    pub(crate) fn waking(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(Signal {
            wake: Some(Box::new(wake)),
            ..Signal::default()
        }))
    }

    /// Asks for the end.
    pub fn cancel(&self) {
        self.0.is_set.store(true, Ordering::Release);
        if let Some(wake) = &self.0.wake {
            wake();
        }
    }

    /// Whether the end was asked for.
    pub fn is_cancelled(&self) -> bool {
        self.0.is_set.load(Ordering::Acquire)
    }

    /// Ends a work that cannot go on. The first reason counts.
    fn fail(&self, reason: Lost) {
        lock(&self.0.failure).get_or_insert(reason);
        self.cancel();
    }
}

impl fmt::Debug for Cancellation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Cancellation")
            .field(&self.is_cancelled())
            .finish()
    }
}

/// Connects a work with the window that started it.
pub struct Link<R, E> {
    requests: Receiver<R>,
    teller: Teller<E>,
    over: Cancellation,
}

impl<R, E> Link<R, E> {
    /// Tells the window something. See [`Teller::tell`].
    pub fn tell(&self, event: E) -> bool {
        self.teller.tell(event)
    }

    /// Tells the window something from another thread of the work.
    pub fn teller(&self) -> Teller<E> {
        self.teller.clone()
    }

    /// The requests in the order they were sent. The channel closes when the
    /// work is over.
    pub fn requests(&self) -> &Receiver<R> {
        &self.requests
    }

    /// Whether the work should end, mostly because the window let go of it. Its
    /// answer has no use then.
    pub fn is_over(&self) -> bool {
        self.over.is_cancelled()
    }

    /// Tells when the work should end.
    pub fn over(&self) -> &Cancellation {
        &self.over
    }
}

/// Tells the window about a work.
pub struct Teller<E>(Arc<dyn Fn(E) -> bool + Send + Sync>);

impl<E> Clone for Teller<E> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<E> Teller<E> {
    /// Hands an event to the window, and waits while it is behind with those
    /// before. Returns false when nobody listens any more. Then only what the user
    /// [has to know](Work::unheard) still gets there.
    pub fn tell(&self, event: E) -> bool {
        self.0(event)
    }
}

/// What a window hears from a work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Told<E, A> {
    /// Something happened, and the work goes on.
    Event(E),
    /// The work ended. Nothing comes after it.
    Ended(A),
}

/// Takes what a work tells, on the threads of the work. It may wait, which holds
/// up the work. Returns false when nobody listens any more.
pub type Sink<W> = Arc<dyn Fn(Told<<W as Work>::Event, <W as Work>::Answer>) -> bool + Send + Sync>;

/// A window's hold on a work. Dropping it ends the work.
pub struct Handle<R> {
    send: Box<dyn Fn(R) -> bool + Send + Sync>,
    over: Cancellation,
}

impl<R> Handle<R> {
    pub(crate) fn new(
        send: impl Fn(R) -> bool + Send + Sync + 'static,
        over: Cancellation,
    ) -> Self {
        Self {
            send: Box::new(send),
            over,
        }
    }

    /// Sends the work a request. Returns false when the work has ended, or hangs.
    pub fn send(&self, request: R) -> bool {
        (self.send)(request)
    }
}

impl<R> Drop for Handle<R> {
    fn drop(&mut self) {
        self.over.cancel();
    }
}

impl<R> fmt::Debug for Handle<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Handle").field(&self.over).finish()
    }
}

/// Sends a message through its encoding in debug builds. So each test of a work
/// also shows that it can run in a helper.
fn travel<T: Message>(message: T) -> Result<T, Lost> {
    if cfg!(debug_assertions) {
        wire::copy(&message)
    } else {
        Ok(message)
    }
}

/// What a place can do: the works it knows by name, and what they share.
#[derive(Default)]
pub struct Works {
    starters: BTreeMap<&'static str, (TypeId, Starter)>,
    shared: HashMap<TypeId, Vec<Box<dyn Any + Send + Sync>>>,
    before_all: Vec<fn(&Place)>,
}

/// Starts a work for a window at the other end of a connection. The messages for
/// the window go into the channel.
pub(crate) type Starter =
    fn(&Place, Arrived, async_channel::Sender<Vec<u8>>) -> Result<Handle<Arrived>, Lost>;

impl Works {
    /// Adds a work.
    ///
    /// # Panics
    ///
    /// Panics when another work has its name.
    pub fn add<W: Work>(&mut self) -> &mut Self {
        let added = (TypeId::of::<W>(), start_encoded::<W> as Starter);
        let (known, _) = *self.starters.entry(W::NAME).or_insert(added);
        assert!(
            known == added.0,
            "`{}` has the name `{}` of another work",
            type_name::<W>(),
            W::NAME
        );
        self
    }

    /// Gives all works of the place a value. Several of one type can be shared.
    pub fn share<T: Any + Send + Sync>(&mut self, value: T) -> &mut Self {
        (self.shared.entry(TypeId::of::<T>()).or_default()).push(Box::new(value));
        self
    }

    /// Lets the place do something before its first work. All works wait until it has
    /// ended, the window does not.
    pub fn before_all(&mut self, step: fn(&Place)) -> &mut Self {
        self.before_all.push(step);
        self
    }

    /// What [`Self::before_all`] has added, in that order.
    pub(crate) fn steps_before_all(&self) -> &[fn(&Place)] {
        &self.before_all
    }

    /// The names of all works, in alphabetical order.
    pub fn names(&self) -> impl Iterator<Item = &'static str> {
        self.starters.keys().copied()
    }

    pub(crate) fn starter(&self, name: &str) -> Option<Starter> {
        self.starters.get(name).map(|(_, starter)| *starter)
    }

    pub(crate) fn shared<T: Any>(&self) -> impl Iterator<Item = &T> {
        (self.shared.get(&TypeId::of::<T>()).into_iter().flatten())
            .filter_map(|value| value.downcast_ref())
    }
}

/// Starts a work for a window of this program.
pub(crate) fn start<W: Work>(
    place: &Place,
    work: W,
    sink: Sink<W>,
) -> Result<Handle<W::Request>, Lost> {
    debug_assert!(
        place.works().starter(W::NAME).is_some(),
        "`{}` is not among the works of its place",
        W::NAME
    );
    let events = Arc::clone(&sink);
    begin(
        place,
        || travel(work),
        travel,
        move |event| Ok(events(Told::Event(travel(event)?))),
        move |answer: Result<W::Answer, Lost>| {
            let answer = answer.and_then(travel);
            sink(Told::Ended(answer.unwrap_or_else(W::lost)));
        },
    )
}

/// Starts a work for a window at the other end of a connection.
fn start_encoded<W: Work>(
    place: &Place,
    work: Arrived,
    messages: async_channel::Sender<Vec<u8>>,
) -> Result<Handle<Arrived>, Lost> {
    let events = messages.clone();
    begin(
        place,
        move || work.decode::<W>(),
        |request: Arrived| request.decode(),
        move |event| {
            let event = wire::encode(Kind::Event, &event)?;
            Ok(events.send_blocking(event).is_ok())
        },
        move |answer| {
            let end = answer
                .and_then(|answer| wire::encode(Kind::Answer, &answer))
                .or_else(|lost| wire::encode(Kind::Lost, &lost));
            if let Ok(end) = end {
                // Nobody waits for it any more when this fails.
                let _ = messages.send_blocking(end);
            }
        },
    )
}

/// Starts a work on a thread of its own. The closures say how the work and its
/// requests arrive, and how its events and its answer leave.
fn begin<W: Work, R: 'static>(
    place: &Place,
    work: impl FnOnce() -> Result<W, Lost> + Send + 'static,
    arrive: impl Fn(R) -> Result<W::Request, Lost> + Send + Sync + 'static,
    tell: impl Fn(W::Event) -> Result<bool, Lost> + Send + Sync + 'static,
    end: impl FnOnce(Result<W::Answer, Lost>) + Send + 'static,
) -> Result<Handle<R>, Lost> {
    let (sender, requests) = bounded(MAX_WAITING_REQUESTS);
    let sender = Arc::new(Mutex::new(Some(sender)));
    // Without a sender the work gets no more requests, which wakes it.
    let over = Cancellation::waking({
        let sender = Arc::clone(&sender);
        move || drop(lock(&sender).take())
    });
    let handle = {
        let over = over.clone();
        let failing = over.clone();
        let send = move |request| {
            let Some(sender) = lock(&sender).clone() else {
                return false;
            };
            let lost = match arrive(request).map(|request| sender.try_send(request)) {
                Ok(Ok(())) => return true,
                Ok(Err(TrySendError::Disconnected(_))) => return false,
                Ok(Err(TrySendError::Full(_))) => Lost::Crashed("a work hangs".into()),
                Err(lost) => lost,
            };
            failing.fail(lost);
            false
        };
        Handle::new(send, over)
    };
    let place = place.clone();
    let running = place.note_running(over.clone());
    thread::Builder::new()
        .name(W::NAME.into())
        .spawn(move || {
            let _running = running;
            end(work().and_then(|work| run(work, &place, requests, over, tell)));
        })
        .map_err(|error| Lost::NotStarted(error.to_string()))?;
    Ok(handle)
}

/// Runs a work on this thread. `tell` brings an event to the window, and fails when
/// the event cannot travel.
fn run<W: Work>(
    work: W,
    place: &Place,
    requests: Receiver<W::Request>,
    over: Cancellation,
    tell: impl Fn(W::Event) -> Result<bool, Lost> + Send + Sync + 'static,
) -> Result<W::Answer, Lost> {
    let teller = {
        let over = over.clone();
        Teller(Arc::new(move |event| {
            let is_over = over.is_cancelled();
            if is_over && W::unheard(Told::Event(&event)).is_none() {
                return false;
            }
            let is_told = tell(event).unwrap_or_else(|lost| {
                over.fail(lost);
                false
            });
            is_told && !is_over
        }))
    };
    let link = Link {
        requests,
        teller,
        over,
    };
    let answer = catch_unwind(AssertUnwindSafe(|| {
        place.prepare();
        work.run(place, &link)
    }));
    // Nothing is told after the answer, also by threads that the work leaves behind.
    link.over.cancel();
    if let Some(lost) = lock(&link.over.0.failure).take() {
        return Err(lost);
    }
    answer.map_err(|panic| {
        let reason = (panic.downcast_ref::<String>().cloned())
            .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()));
        Lost::Crashed(reason.unwrap_or_else(|| "an unknown error".to_owned()))
    })
}
