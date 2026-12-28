//! A bounded stdio connection to a local Debug Adapter Protocol server.

use std::{
    cell::Cell,
    io::{BufReader, BufWriter},
    sync::{
        Arc, OnceLock,
        mpsc::{self, SyncSender},
    },
    thread,
    time::Duration,
};

use serde_json::{Value, json};

use crate::{framing, here};
use retrowork_host::task::{Process, ProcessSpec, TaskOutcome};

pub use ::dap::{base_message::Sendable, events, requests, responses, types};

/// A message from the adapter or the reason its connection closed.
#[derive(Debug)]
pub enum Update {
    /// A protocol message sent by the adapter.
    Message(Box<Sendable>),
    /// The connection ended; the text says why.
    Closed(String),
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

/// A connection that owns the adapter process. Dropping it requests teardown.
/// The reader waits for cleanup and the writer sends requests in order.
pub struct Client {
    process: Process,
    next: Cell<i64>,
    outgoing: SyncSender<requests::Request>,
}

impl Client {
    /// Starts the adapter and delivers updates from the reader thread.
    pub fn start(
        spec: &ProcessSpec,
        deliver: impl Fn(Update) + Send + 'static,
    ) -> Result<Self, String> {
        #[cfg(target_os = "linux")]
        let (process, stdin, stdout) = Process::start_debug_adapter(&here(), spec)?;
        #[cfg(not(target_os = "linux"))]
        let (process, stdin, stdout) = Process::start(&here(), spec)?;
        let (outgoing, commands) = mpsc::sync_channel::<requests::Request>(64);
        let writer_process = process.clone();
        let failure = Arc::new(OnceLock::new());
        let write_failure = failure.clone();
        thread::Builder::new()
            .name("dap-writer".into())
            .spawn(move || {
                let mut stdin = BufWriter::new(stdin);
                while let Ok(request) = commands.recv() {
                    // The crate's Request contains seq and command but omits the
                    // shared protocol discriminator for client-to-server messages.
                    let result = serde_json::to_value(request)
                        .map_err(std::io::Error::from)
                        .and_then(|mut message| {
                            message["type"] = json!("request");
                            name_as_the_protocol(&mut message);
                            if let Some(arguments) = message["arguments"].as_object_mut() {
                                arguments.retain(|_, value| !value.is_null());
                            }
                            framing::write(&mut stdin, &message)
                        });
                    if let Err(error) = result {
                        let _ =
                            write_failure.set(format!("cannot write debugger request: {error}"));
                        drop(commands);
                        writer_process.stop_debugger();
                        break;
                    }
                }
            })
            .map_err(|error| format!("cannot start debugger writer: {error}"))?;

        let reader_process = process.clone();
        let reader = thread::Builder::new()
            .name("dap-reader".into())
            .spawn(move || {
                let mut stdout = BufReader::new(stdout);
                loop {
                    match framing::read::<Value>(&mut stdout) {
                        Ok(Some(mut value)) => {
                            // The launch method is optional metadata. Keep the process
                            // identity when an adapter sends an extension value here.
                            if value.get("event").and_then(Value::as_str) == Some("process")
                                && let Some(body) = value["body"].as_object_mut()
                                && body.get("startMethod").is_some_and(|method| {
                                    serde_json::from_value::<types::ProcessEventStartMethod>(
                                        method.clone(),
                                    )
                                    .is_err()
                                })
                            {
                                body.remove("startMethod");
                            }
                            // An adapter may send events outside this library's version.
                            if let Ok(message) =
                                serde_json::from_value::<::dap::base_message::BaseMessage>(value)
                            {
                                deliver(Update::Message(Box::new(message.message)));
                            }
                        }
                        Ok(None) => break,
                        Err(error) => {
                            let _ = failure.set(format!("invalid adapter output: {error}"));
                            reader_process.stop_debugger();
                            break;
                        }
                    }
                }
                let outcome = reader_process.finish_debugger();
                let reason = failure.get().cloned().unwrap_or_else(|| match outcome {
                    Some(TaskOutcome::Exited(code)) => {
                        format!("adapter exited with status {code}")
                    }
                    Some(TaskOutcome::Signalled(signal)) => {
                        format!("adapter died from signal {signal}")
                    }
                    _ => "adapter closed its output stream".into(),
                });
                let stderr = reader_process.stderr_tail(Duration::from_millis(100));
                let detail = stderr
                    .last()
                    .map_or(reason.clone(), |line| format!("{reason}: {line}"));
                deliver(Update::Closed(detail));
            });
        if let Err(error) = reader {
            process.kill();
            return Err(format!("cannot start debugger reader: {error}"));
        }
        Ok(Self {
            process,
            next: Cell::new(1),
            outgoing,
        })
    }

    /// Queues a request and returns the sequence number used to match its response.
    pub fn request(&self, command: requests::Command) -> Result<i64, String> {
        let seq = self.next.get();
        self.outgoing
            .try_send(requests::Request { seq, command })
            .map_err(|error| format!("cannot send debugger request: {error}"))?;
        self.next.set(seq + 1);
        Ok(seq)
    }

    /// Gives disconnect a grace period, then forces and waits for cleanup.
    /// Call from a worker because reaping may outlast the disconnect timeout.
    pub fn wait_for_exit(&self, timeout: Duration) {
        let _ = self.process.wait(timeout);
        self.process.kill();
    }

    /// Forces teardown. The reader reports closure after cleanup completes.
    pub fn stop(&self) {
        self.process.stop_debugger();
    }

    /// Returns the process group leader for this connection.
    pub fn pid(&self) -> u32 {
        self.process.pid()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.stop();
    }
}
