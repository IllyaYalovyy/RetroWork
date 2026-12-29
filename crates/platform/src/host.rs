//! Files and programs, for code on the window's thread.
//!
//! That thread never waits for a disk, a program or a network. It starts a
//! [`Work`], which runs beside the files, and is told later what came of it.

use std::{
    any::Any,
    cell::{Cell, RefCell},
    collections::BTreeMap,
    marker::PhantomData,
    rc::{Rc, Weak},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use crossbeam_channel::{Receiver, bounded};
use retrowork_host::{
    Route,
    place::Place,
    work::{Handle, Link, Lost, Message, Never, Sink, Told, Work},
};
use serde::{Deserialize, Serialize};

use crate::{CommandContext, services::Inbox};

/// Most messages of a work that wait for the window. The work waits with more.
const MAX_WAITING: usize = 8;

/// Reaches files and programs: those of the project the window shows, or those
/// that belong to the user of the window.
///
/// Callbacks run on the window's thread with the services of the module that the
/// host was given to, and in the order in which their work told something.
#[derive(Clone)]
pub struct Host {
    started: Rc<Started>,
    inbox: Inbox,
    is_own: bool,
}

/// Takes what a work tells.
type Callback<W> =
    Box<dyn FnMut(Told<<W as Work>::Event, <W as Work>::Answer>, &mut CommandContext<'_>)>;

impl Host {
    pub(crate) fn new(started: &Rc<Started>, inbox: Inbox, is_own: bool) -> Self {
        Self {
            started: Rc::clone(started),
            inbox,
            is_own,
        }
    }

    /// Reaches what belongs to the user of the window, for the same module.
    pub fn own(&self) -> Self {
        Self::new(&self.started, self.inbox.clone(), true)
    }

    /// What the modules [share](retrowork_host::work::Works::share) with all works.
    pub fn shared<T: Any + Clone>(&self) -> Vec<T> {
        match self.started.route(true) {
            // The window has the works of all modules, wherever the project is.
            Some(Route::Here(place)) => place.shared().cloned().collect(),
            _ => Vec::new(),
        }
    }

    /// Asks something that has one answer. Unless the result is dropped before,
    /// `then` is called once.
    pub fn ask<W: Work<Event = Never>>(
        &self,
        question: W,
        then: impl FnOnce(W::Answer, &mut CommandContext<'_>) + 'static,
    ) -> Running<W::Request> {
        self.ask_after(Duration::ZERO, question, then)
    }

    /// Asks something once the user has rested for so long. See
    /// [`start_after`](Self::start_after).
    pub fn ask_after<W: Work<Event = Never>>(
        &self,
        rest: Duration,
        question: W,
        then: impl FnOnce(W::Answer, &mut CommandContext<'_>) + 'static,
    ) -> Running<W::Request> {
        let mut then = Some(then);
        self.start_after(rest, question, move |told, cx| match told {
            Told::Ended(answer) => {
                if let Some(then) = then.take() {
                    then(answer, cx);
                }
            }
            Told::Event(never) => match never {},
        })
    }

    /// Starts a work. `told` is called with all that it tells, last with its answer,
    /// until the result is dropped.
    pub fn start<W: Work>(
        &self,
        work: W,
        told: impl FnMut(Told<W::Event, W::Answer>, &mut CommandContext<'_>) + 'static,
    ) -> Running<W::Request> {
        self.start_after(Duration::ZERO, work, told)
    }

    /// Starts a work after a `rest`. This is for work that follows the user, who types on
    /// or goes elsewhere: dropped before the end of the rest, it never begins and nothing
    /// of it travels. It takes no requests before.
    pub fn start_after<W: Work>(
        &self,
        rest: Duration,
        work: W,
        told: impl FnMut(Told<W::Event, W::Answer>, &mut CommandContext<'_>) + 'static,
    ) -> Running<W::Request> {
        let running = self.enter::<W>(Box::new(told));
        let id = running.id;
        if rest.is_zero() {
            self.begin(id, work);
        } else {
            let host = self.clone();
            let resting = self.rest(rest, Box::new(move || host.begin(id, work)));
            self.hold(id, resting);
        }
        running
    }

    /// Starts a work whose news go to `sink` on the thread where they arrive, and not to
    /// the window. This is for news that take long to be worked in. The work ends when the
    /// result is dropped, or with the window.
    pub fn start_aside<W: Work>(&self, work: W, sink: Sink<W>) -> Result<Handle<W::Request>, Lost> {
        match self.started.route(self.is_own) {
            Some(route) => route.start(work, sink),
            None => Err(Lost::NotStarted("the window is closing".into())),
        }
    }

    /// Calls `then` once so much time has passed, unless the result is dropped before.
    fn rest(&self, rest: Duration, then: Box<dyn FnOnce()>) -> Running {
        let own = self.own();
        let mut then = Some(then);
        let resting = own.enter::<Rest>(Box::new(move |told, _| match told {
            Told::Ended(()) => {
                if let Some(then) = then.take() {
                    then();
                }
            }
            Told::Event(never) => match never {},
        }));
        own.begin(resting.id, Rest(rest));
        resting
    }

    /// Makes room for a work that tells `callback` something.
    fn enter<W: Work>(&self, callback: Callback<W>) -> Running<W::Request> {
        let id = self.started.next.get();
        self.started.next.set(id + 1);
        if self.started.route(self.is_own).is_some() {
            let work = StartedWork {
                handle: None,
                told: Some(Box::new(callback)),
                is_dismissed: Arc::default(),
                #[cfg(feature = "test-support")]
                question: (std::any::TypeId::of::<W::Event>() == std::any::TypeId::of::<Never>())
                    .then_some(W::NAME),
            };
            self.started.works.borrow_mut().insert(id, work);
        }
        Running {
            id,
            started: Rc::downgrade(&self.started),
            requests: PhantomData,
        }
    }

    /// Starts the work with this id, unless nobody holds it any more.
    fn begin<W: Work>(&self, id: u64, work: W) {
        let Some(route) = self.started.route(self.is_own) else {
            return;
        };
        match route.start(work, self.sink::<W>(id)) {
            Ok(handle) => self.hold(id, handle),
            Err(lost) => {
                let letter = self.letters::<W>(id)(Told::Ended(W::lost(lost)));
                (self.inbox).post_from_window(Box::new(move |cx| deliver(id, letter, cx)));
            }
        }
    }

    /// Keeps `handle` in place of the one before for as long as the work with this id is
    /// held.
    fn hold(&self, id: u64, handle: impl Any) {
        let mut other: Option<Box<dyn Any>> = Some(Box::new(handle));
        if let Some(work) = self.started.works.borrow_mut().get_mut(&id) {
            std::mem::swap(&mut work.handle, &mut other);
        }
        // Dropped after the table is free, as it can be a hold on another work there.
        drop(other);
    }

    /// Puts what the work with this id tells into letters for the window's thread.
    fn letters<W: Work>(
        &self,
        id: u64,
    ) -> impl Fn(Told<W::Event, W::Answer>) -> Letter<W> + Send + Sync + use<W> {
        let works = self.started.works.borrow();
        let is_dismissed = works.get(&id).map(|work| Arc::clone(&work.is_dismissed));
        let is_dismissed = is_dismissed.unwrap_or_default();
        let unheard = self.started.unheard();
        move |told| Letter {
            told: Some(told),
            unheard: unheard.clone(),
            is_dismissed: Arc::clone(&is_dismissed),
        }
    }

    /// Hands what a work tells to the window's thread.
    fn sink<W: Work>(&self, id: u64) -> Sink<W> {
        let inbox = self.inbox.clone();
        let letter = self.letters::<W>(id);
        let (waiting, handled) = bounded(MAX_WAITING);
        Arc::new(move |told| {
            let letter = letter(told);
            if waiting.send(()).is_err() {
                return false;
            }
            let message = Waiting(handled.clone());
            let posted = inbox.post_blocking(Box::new(move |cx| {
                deliver(id, letter, cx);
                drop(message);
            }));
            posted.is_ok()
        })
    }
}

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

/// Counts as a message that waits for the window until it is dropped.
struct Waiting(Receiver<()>);

impl Drop for Waiting {
    fn drop(&mut self) {
        let _ = self.0.try_recv();
    }
}

/// What a work told, on its way to the window's thread. If nobody gets it there, what the
/// user has to know of it is noted.
struct Letter<W: Work> {
    told: Option<Told<W::Event, W::Answer>>,
    unheard: Unheard,
    is_dismissed: Arc<AtomicBool>,
}

impl<W: Work> Drop for Letter<W> {
    fn drop(&mut self) {
        let told = self.told.as_ref().map(|told| match told {
            Told::Event(event) => Told::Event(event),
            Told::Ended(answer) => Told::Ended(answer),
        });
        if let Some(problem) = told.and_then(W::unheard) {
            let is_dismissed = Arc::clone(&self.is_dismissed);
            self.unheard.lock().push(Note {
                problem,
                is_dismissed,
            });
        }
    }
}

/// What the user has to know of works that the window had let go of.
#[derive(Clone, Default)]
pub(crate) struct Unheard(Arc<Mutex<Vec<Note>>>);

struct Note {
    problem: String,
    /// The work can still be dismissed after it told this.
    is_dismissed: Arc<AtomicBool>,
}

impl Unheard {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Note>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Everything that was noted since the last time and matters.
    pub(crate) fn take(&self) -> Vec<String> {
        let notes = std::mem::take(&mut *self.lock());
        (notes.into_iter())
            .filter(|note| !note.is_dismissed.load(Ordering::SeqCst))
            .map(|note| note.problem)
            .collect()
    }
}

/// Calls the callback of a work, unless nobody holds the work any more.
fn deliver<W: Work>(id: u64, mut letter: Letter<W>, cx: &mut CommandContext<'_>) {
    let started = Rc::clone(cx.services.started());
    let has_ended = matches!(letter.told, Some(Told::Ended(_)));
    // Taken out of the table while it runs, as it may start and drop works.
    let taken = if has_ended {
        let ended = started.works.borrow_mut().remove(&id);
        ended.and_then(|work| work.told)
    } else {
        let mut works = started.works.borrow_mut();
        works.get_mut(&id).and_then(|work| work.told.take())
    };
    let Some(mut callback) = taken.and_then(|told| told.downcast::<Callback<W>>().ok()) else {
        return;
    };
    if let Some(told) = letter.told.take() {
        callback(told, cx);
    }
    if !has_ended && let Some(work) = started.works.borrow_mut().get_mut(&id) {
        work.told = Some(callback);
    }
}

/// A window's hold on a work. Dropping it asks the work to end, and nothing that
/// it tells is handed on any more. But the user reads what they have to know of it.
#[must_use = "dropping it ends the work; `detach` lets it go on"]
pub struct Running<R = Never> {
    id: u64,
    started: Weak<Started>,
    requests: PhantomData<fn(R)>,
}

impl<R: Message> Running<R> {
    /// Sends the work a request. Returns false when the work has ended, or hangs.
    pub fn send(&self, request: R) -> bool {
        self.started.upgrade().is_some_and(|started| {
            let works = started.works.borrow();
            let handle = works.get(&self.id).and_then(|work| work.handle.as_ref());
            handle
                .and_then(|handle| handle.downcast_ref::<Handle<R>>())
                .is_some_and(|handle| handle.send(request))
        })
    }

    /// Whether the answer has not been handed on yet.
    pub fn is_running(&self) -> bool {
        (self.started.upgrade())
            .is_some_and(|started| started.works.borrow().contains_key(&self.id))
    }

    /// Asks the work to end. The user need not know how it does, because nothing depends
    /// on it any more.
    pub fn dismiss(self) {
        if let Some(started) = self.started.upgrade()
            && let Some(work) = started.works.borrow().get(&self.id)
        {
            work.is_dismissed.store(true, Ordering::SeqCst);
        }
    }

    /// Lets the work go on to its end without anyone holding it.
    pub fn detach(mut self) {
        self.started = Weak::new();
    }
}

impl<R> Drop for Running<R> {
    fn drop(&mut self) {
        if let Some(started) = self.started.upgrade() {
            let ended = started.works.borrow_mut().remove(&self.id);
            // Dropped after the table is free, as the callback may hold other works.
            drop(ended);
        }
    }
}

impl<R> std::fmt::Debug for Running<R> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_tuple("Running").field(&self.id).finish()
    }
}

/// The works that a window has started and that have not ended.
#[derive(Default)]
pub(crate) struct Started {
    /// Without them nothing starts.
    routes: Option<Routes>,
    is_closed: Cell<bool>,
    works: RefCell<BTreeMap<u64, StartedWork>>,
    next: Cell<u64>,
}

/// The ways to the places a window works with.
#[derive(Clone)]
pub(crate) struct Routes {
    /// To the files of the project.
    pub(crate) project: Route,
    /// To the files of the user, such as the settings.
    pub(crate) own: Route,
    /// What the user has to know of what happened there.
    pub(crate) unheard: Unheard,
}

struct StartedWork {
    /// Its [`Handle`], which ends the work when it is dropped, or what it still waits for.
    handle: Option<Box<dyn Any>>,
    /// Its [`Callback`], except while that runs.
    told: Option<Box<dyn Any>>,
    /// Whether the user need not know what nobody hears of it.
    is_dismissed: Arc<AtomicBool>,
    /// The name, if it only has an answer to give.
    #[cfg(feature = "test-support")]
    question: Option<&'static str>,
}

impl Started {
    pub(crate) fn new(routes: Routes) -> Self {
        Self {
            routes: Some(routes),
            ..Self::default()
        }
    }

    fn route(&self, is_own: bool) -> Option<Route> {
        let routes = (self.routes.as_ref()).filter(|_| !self.is_closed.get())?;
        Some(if is_own { &routes.own } else { &routes.project }.clone())
    }

    /// Where to note what the user has to know of works.
    pub(crate) fn unheard(&self) -> Unheard {
        let routes = self.routes.as_ref();
        routes.map_or_else(Unheard::default, |routes| routes.unheard.clone())
    }

    /// The questions without an answer.
    #[cfg(feature = "test-support")]
    pub(crate) fn questions(&self) -> Vec<&'static str> {
        let works = self.works.borrow();
        works.values().filter_map(|work| work.question).collect()
    }

    /// Asks all works to end and starts no more. The routes tell when they have.
    /// Gives nothing the second time.
    pub(crate) fn close(&self) -> Option<Routes> {
        let is_first = !self.is_closed.replace(true);
        // Dropped after the table is free, as a callback may hold other works.
        drop(self.works.take());
        self.routes.clone().filter(|_| is_first)
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn names_of_works(&self) -> Vec<&'static str> {
        match self.route(true) {
            Some(Route::Here(place)) => place.works().names().collect(),
            _ => Vec::new(),
        }
    }

    /// Kills all programs on this computer. See [`Route::kill_programs`].
    pub(crate) fn kill_programs(&self) -> bool {
        let Some(routes) = &self.routes else {
            return true;
        };
        let project = routes.project.kill_programs();
        routes.own.kill_programs() && project
    }
}

impl Routes {
    /// Waits for the end of all works. Returns what the user has to know of them.
    pub(crate) fn wait(&self) -> Vec<String> {
        // One of the own works can be there to carry the connection. It hears of the end
        // first, as it is of no use to wait for a connection that is gone.
        self.own.close(Duration::ZERO);
        self.project.close(Duration::MAX);
        self.project.end();
        self.own.close(Duration::MAX);
        self.unheard.take()
    }
}

/// Why a work gave no answer, as the reason of a failed command.
impl From<Lost> for crate::CommandError {
    fn from(lost: Lost) -> Self {
        Self::failed(lost)
    }
}
