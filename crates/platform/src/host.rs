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
    sync::Arc,
    time::Duration,
};

use crossbeam_channel::{Receiver, bounded};
use retrowork_host::{
    Route,
    work::{Handle, Lost, Message, Never, Sink, Told, Work},
};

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
        let mut then = Some(then);
        self.start(question, move |told, cx| match told {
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
        let id = self.started.next.get();
        self.started.next.set(id + 1);
        let running = Running {
            id,
            started: Rc::downgrade(&self.started),
            requests: PhantomData,
        };
        let Some(route) = self.started.route(self.is_own) else {
            return running;
        };
        let callback: Callback<W> = Box::new(told);
        self.started.works.borrow_mut().insert(
            id,
            StartedWork {
                handle: None,
                told: Some(Box::new(callback)),
                #[cfg(feature = "test-support")]
                question: (std::any::TypeId::of::<W::Event>() == std::any::TypeId::of::<Never>())
                    .then_some(W::NAME),
            },
        );
        match route.start(work, self.sink::<W>(id)) {
            Ok(handle) => {
                if let Some(work) = self.started.works.borrow_mut().get_mut(&id) {
                    work.handle = Some(Box::new(handle));
                }
            }
            Err(lost) => (self.inbox).post_from_window(Box::new(move |cx| {
                deliver::<W>(id, Told::Ended(W::lost(lost)), cx);
            })),
        }
        running
    }

    /// Hands what a work tells to the window's thread.
    fn sink<W: Work>(&self, id: u64) -> Sink<W> {
        let inbox = self.inbox.clone();
        let (waiting, handled) = bounded(MAX_WAITING);
        Arc::new(move |told| {
            if waiting.send(()).is_err() {
                return false;
            }
            let message = Waiting(handled.clone());
            let posted = inbox.post_blocking(Box::new(move |cx| {
                deliver::<W>(id, told, cx);
                drop(message);
            }));
            posted.is_ok()
        })
    }
}

/// Counts as a message that waits for the window until it is dropped.
struct Waiting(Receiver<()>);

impl Drop for Waiting {
    fn drop(&mut self) {
        let _ = self.0.try_recv();
    }
}

/// Calls the callback of a work, unless nobody holds the work any more.
fn deliver<W: Work>(id: u64, told: Told<W::Event, W::Answer>, cx: &mut CommandContext<'_>) {
    let started = Rc::clone(cx.services.started());
    let has_ended = matches!(told, Told::Ended(_));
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
    callback(told, cx);
    if !has_ended && let Some(work) = started.works.borrow_mut().get_mut(&id) {
        work.told = Some(callback);
    }
}

/// A window's hold on a work. Dropping it asks the work to end, and nothing that
/// it tells is handed on any more.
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
}

struct StartedWork {
    /// Its [`Handle`], which ends the work when it is dropped.
    handle: Option<Box<dyn Any>>,
    /// Its [`Callback`], except while that runs.
    told: Option<Box<dyn Any>>,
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
    /// Waits for the end of all works.
    pub(crate) fn wait(&self) {
        self.project.close(Duration::MAX);
        self.own.close(Duration::MAX);
    }
}

/// Why a work gave no answer, as the reason of a failed command.
impl From<Lost> for crate::CommandError {
    fn from(lost: Lost) -> Self {
        Self::failed(lost)
    }
}
