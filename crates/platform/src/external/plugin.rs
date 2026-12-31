//! The commands of a process plugin, in the window.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_host::{
    files::Files,
    work::{Lost, Told},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Effect, Invoke, MAX_EXPORTED_ROWS, PluginError, PluginProcess, Reply};
use crate::{
    activation::ActivationContext,
    command::{CommandContext, CommandDefinition},
    core::VIEW_MESSAGES,
    host::{Host, Running},
    id::{CommandId, DocumentKind, ViewId},
    module::ActivationError,
    text::Tone,
};

type Done = Box<dyn FnOnce(Result<Vec<Effect>, PluginError>, &mut CommandContext<'_>)>;

/// Starts a plugin's process when a command first needs it, and hands each reply
/// to the command that asked.
pub(crate) struct ProcessHost {
    host: Host,
    process: PluginProcess,
    running: RefCell<Option<Running<Invoke>>>,
    asked: RefCell<HashMap<u64, Done>>,
    next_request: Cell<u64>,
}

impl ProcessHost {
    pub(crate) fn new(host: Host, process: PluginProcess) -> Self {
        Self {
            host,
            process,
            running: RefCell::default(),
            asked: RefCell::default(),
            next_request: Cell::new(1),
        }
    }

    /// Sends a request. `done` is called later, unless the application exits before.
    fn submit(self: &Rc<Self>, command: CommandId, context: Value, done: Done) {
        let request = self.next_request.replace(self.next_request.get() + 1);
        self.asked.borrow_mut().insert(request, done);
        let mut running = self.running.borrow_mut();
        let process = running.get_or_insert_with(|| {
            let host = Rc::downgrade(self);
            self.host.start(self.process.clone(), move |told, cx| {
                if let Some(host) = host.upgrade() {
                    host.told(told, cx);
                }
            })
        });
        process.send(Invoke {
            request,
            command,
            context,
        });
    }

    fn told(&self, told: Told<Reply, Option<Lost>>, cx: &mut CommandContext<'_>) {
        match told {
            Told::Event(Reply { request, result }) => {
                let done = self.asked.borrow_mut().remove(&request);
                if let Some(done) = done {
                    done(result, cx);
                }
            }
            Told::Ended(lost) => {
                self.running.take();
                let error = lost.map_or(PluginError::ShutDown, |lost| {
                    PluginError::Reported(lost.to_string())
                });
                for (_, done) in self.asked.take() {
                    done(Err(error.clone()), cx);
                }
            }
        }
    }
}

/// Finds the executable a process package names.
pub(crate) fn find_program(
    files: &Files,
    package_dir: &Path,
    command: &str,
) -> Result<PathBuf, String> {
    let direct = Path::new(command);
    if direct.is_absolute() {
        return files
            .is_file(direct)
            .then(|| direct.to_owned())
            .ok_or_else(|| format!("executable `{command}` does not exist"));
    }
    let in_package = package_dir.join(command);
    if files.is_file(&in_package) {
        return Ok(in_package);
    }
    let beside_host = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|parent| parent.join(command)));
    match beside_host {
        Some(path) if files.is_file(&path) => Ok(path),
        _ => Err(format!(
            "executable `{command}` was not found in {} or next to the application",
            package_dir.display()
        )),
    }
}

/// An optional active document kind required by a process command.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RequiredDocument {
    kind: DocumentKind,
    reason: String,
}

/// Registers `command` so that invoking it asks the plugin behind `host`.
pub(crate) fn register_command(
    cx: &mut ActivationContext<'_>,
    host: &Rc<ProcessHost>,
    command: &CommandId,
    title: &str,
    required: Option<RequiredDocument>,
) -> Result<(), ActivationError> {
    let host = Rc::clone(host);
    let plugin = cx.module().clone();
    let id = command.clone();
    let title = title.to_owned();
    let mut definition = CommandDefinition::new(command.clone(), title.clone(), move |cx| {
        let document = cx.shell.active_document().map(|document| {
            json!({
                "kind": document.kind.as_str(),
                "resource": document.resource,
                "title": document.title,
                "data": document.provider.export(MAX_EXPORTED_ROWS),
            })
        });
        cx.shell.set_status(format!("Running {title}…"));
        cx.shell
            .trace_mut()
            .record("plugin.invoked", format!("{plugin} {id}"));
        let (plugin, title) = (plugin.clone(), title.clone());
        let done = move |result, cx: &mut CommandContext<'_>| match result {
            Ok(effects) => {
                for effect in effects {
                    match effect {
                        Effect::Output { lines } => {
                            for line in lines {
                                cx.shell.output().append(line, Tone::Normal);
                            }
                            cx.shell.show_view(ViewId::literal(VIEW_MESSAGES));
                        }
                        Effect::Status { text } => cx.shell.set_status(text),
                    }
                }
                (cx.shell.trace_mut()).record("plugin.completed", plugin.as_str());
            }
            Err(error) => {
                let message = format!("{title} failed (plugin `{plugin}`): {error}");
                cx.shell.trace_mut().record("plugin.failed", &message);
                cx.shell.show_failure(&ViewId::literal(VIEW_MESSAGES));
                cx.shell.report_failure(message);
            }
        };
        host.submit(id.clone(), json!({ "document": document }), Box::new(done));
        Ok(())
    });
    if let Some(required) = required {
        definition = definition.available_when(move |shell, _, _| {
            if shell
                .active_document()
                .is_some_and(|doc| doc.kind == required.kind)
            {
                Ok(())
            } else {
                Err(required.reason.clone())
            }
        });
    }
    cx.register_command(definition)
}
