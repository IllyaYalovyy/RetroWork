//! The window's end of a debug adapter.

use std::cell::Cell;

use retrowork_host::{task::ProcessSpec, work::Told};

use serde_json::{Value, json};

use super::{Order, RunAdapter, Said, Sendable, requests, types};
use crate::{
    CommandContext,
    host::{Host, Running},
};

/// The window's connection to an adapter. Dropping it ends the adapter, which gets a
/// moment to do what it was asked last.
pub struct Client {
    running: Running<Order>,
    next: Cell<i64>,
}

impl Client {
    /// Starts an adapter. `told` is called with all that it says, last with the reason why
    /// the connection closed or why it could not be started.
    pub fn start(
        host: &Host,
        spec: ProcessSpec,
        told: impl FnMut(Told<Said, Result<String, String>>, &mut CommandContext<'_>) + 'static,
    ) -> Self {
        Self {
            running: host.start(RunAdapter(spec), told),
            next: Cell::new(1),
        }
    }

    /// Sends a request and returns the number that its response has. An adapter that has
    /// just ended gives no response, but the reason for its end is told after this.
    pub fn request(&self, command: requests::Command) -> Result<i64, String> {
        let seq = self.next.get();
        let request = request(seq, command).map_err(|error| error.to_string())?;
        let is_sent = self.running.send(Order::Ask(request));
        if !is_sent && !self.running.is_running() {
            return Err("cannot send debugger request: the connection is closed".into());
        }
        self.next.set(seq + 1);
        Ok(seq)
    }

    /// Ends the adapter at once. The connection closes when it is cleaned up.
    pub fn stop(&self) {
        self.running.send(Order::Kill);
    }
}

/// The request number `seq`, as an adapter gets it.
pub fn request(seq: i64, command: requests::Command) -> serde_json::Result<Value> {
    // The type of the library has the number and the command, but not the word that tells
    // requests from other messages.
    let mut message = serde_json::to_value(requests::Request { seq, command })?;
    message["type"] = json!("request");
    name_as_the_protocol(&mut message);
    // What is missing is not named. GDB 16 refuses a request with `null` as its arguments.
    if let Some(arguments) = message["arguments"].as_object_mut() {
        arguments.retain(|_, value| !value.is_null());
    } else if let Some(message) = message.as_object_mut() {
        message.remove("arguments");
    }
    Ok(message)
}

/// Gives the rules of line breakpoints in `request` the names of the protocol,
/// which the library's type does not have. An adapter leaves out unknown ones.
fn name_as_the_protocol(request: &mut Value) {
    let breakpoints = request.pointer_mut("/arguments/breakpoints");
    let breakpoints = breakpoints.and_then(Value::as_array_mut).into_iter();
    for breakpoint in breakpoints.flatten().filter_map(Value::as_object_mut) {
        for (name, known) in [
            ("hit_condition", "hitCondition"),
            ("log_message", "logMessage"),
        ] {
            if let Some(value) = breakpoint.remove(name) {
                breakpoint.insert(known.into(), value);
            }
        }
    }
}

/// Reads what an adapter says. It may send messages that this version of the library does
/// not know, which are `None`.
pub fn message(mut value: Value) -> Option<Sendable> {
    // The launch method is optional metadata. Keep the process
    // identity when an adapter sends an extension value here.
    if value.get("event").and_then(Value::as_str) == Some("process")
        && let Some(body) = value["body"].as_object_mut()
        && body.get("startMethod").is_some_and(|method| {
            serde_json::from_value::<types::ProcessEventStartMethod>(method.clone()).is_err()
        })
    {
        body.remove("startMethod");
    }
    let message = serde_json::from_value::<::dap::base_message::BaseMessage>(value).ok()?;
    Some(message.message)
}
