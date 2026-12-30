//! The connection to a running language server.

use std::cell::Cell;

use retrowork_host::{task::ProcessSpec, work::Told};
use retrowork_platform::{
    CommandContext,
    host::{Host, Running},
};

use crate::connection::{
    Ended, Event, Order, Outgoing, QUEUE_CAPACITY, Refused, RunServer, WRITTEN,
};

/// The window's end of a server.
///
/// Dropping it stops the server like [`Self::stop`], but nobody hears any more what became
/// of it.
pub(crate) struct Connection {
    running: Running<Order>,
    /// How many messages the server may not have read yet.
    unread: Cell<usize>,
}

impl Connection {
    /// Starts `spec` with `initialize` as its first message. `told` hears what the server
    /// says, and at the end what became of it.
    pub(crate) fn start(
        host: &Host,
        spec: ProcessSpec,
        initialize: lsp_server::Request,
        told: impl FnMut(Told<Event, Ended>, &mut CommandContext<'_>) + 'static,
    ) -> Self {
        Self {
            running: host.start(RunServer { spec, initialize }, told),
            unread: Cell::new(0),
        }
    }

    /// Sends `message` without waiting. When it is refused because the queue is full,
    /// [`Event::Written`] follows once the server has caught up.
    pub(crate) fn send(&self, message: Outgoing) -> Result<(), Refused> {
        if self.unread.get() == QUEUE_CAPACITY {
            return Err(Refused::Full);
        }
        if !self.running.send(Order::Send(message)) {
            return Err(Refused::Closed);
        }
        self.unread.set(self.unread.get() + 1);
        Ok(())
    }

    /// Takes note of [`Event::Written`]: there is room for as many messages again.
    pub(crate) fn note_written(&self) {
        self.unread.set(self.unread.get().saturating_sub(WRITTEN));
    }

    /// Asks the server to end and returns at once. Its end is still told.
    pub(crate) fn stop(&self) {
        self.running.send(Order::Stop);
    }
}
