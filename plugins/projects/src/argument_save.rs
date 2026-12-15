//! Saves run arguments in submission order and publishes each committed edit
//! through the platform inbox.

use super::*;
use configurations::{Set, check_arguments, write_shared_from};
use std::{
    sync::{
        Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

/// Bounds the number of argument submissions waiting for disk I/O.
const MAX_SAVES: usize = 16;
const SAVING: &str = "Saving run arguments…";

/// The project keeps displaying committed values until each queued edit returns.
#[derive(Default)]
pub(crate) struct ArgumentSaves {
    pending: usize,
    failed: BTreeMap<String, String>,
    /// Pending jobs in this project share one worktree reservation.
    lease: Weak<()>,
}

impl ArgumentSaves {
    /// Other configuration writers and launch admission must wait for the queue.
    pub(crate) fn idle(&self) -> Result<(), String> {
        if self.pending == 0 {
            Ok(())
        } else {
            Err(SAVING.into())
        }
    }

    /// Reports an uncommitted edit to the named run.
    pub(crate) fn check_run(&self, name: &str) -> Result<(), String> {
        match self.failed.get(name) {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    /// Supplies a persistent error for the dialog after the status changes.
    pub(crate) fn error(&self) -> Option<String> {
        self.failed.values().next().cloned()
    }

    /// Keeps a failure attached to the same run after a rename.
    pub(crate) fn configurations_changed(
        &mut self,
        set: &Set,
        renamed: Option<(configurations::Kind, &str, &str)>,
    ) {
        if let Some((configurations::Kind::Run, old, new)) = renamed
            && let Some(error) = self.failed.remove(old)
        {
            self.failed.insert(new.to_owned(), error);
        }
        self.failed.retain(|name, _| set.run(name).is_some());
    }
}

/// The disk transaction uses the project model at the start of this edit.
struct Save {
    lease: Arc<()>,
    session: u64,
    project: Arc<Project>,
    provider: Option<Arc<dyn ProjectProvider>>,
    facts: serde_json::Value,
    set: Set,
    text: Option<String>,
    name: String,
    arguments: Vec<String>,
}

impl Save {
    fn commit(self) -> Result<(Set, String), String> {
        let root = &self.project.root;
        let mut text = config::ProjectConfig::read_text(root)?;
        let provider = self.provider.as_deref();
        let mut set = if self.text.as_ref() == Some(&text) {
            self.set
        } else {
            let config = config::ProjectConfig::parse(&text)?;
            Set::read(&config, &self.project, provider, &self.facts, None)?
        };
        let run = set
            .runs
            .iter_mut()
            .find(|run| run.name == self.name)
            .ok_or("the run configuration no longer exists")?;
        if run.arguments != self.arguments {
            run.arguments = self.arguments;
            set.check(&self.project, provider, &self.facts)?;
            text = write_shared_from(root, &text, &set)?;
        }
        Ok((set, text))
    }
}

/// A single writer preserves submission order even when projects switch.
pub(crate) struct Writer {
    sender: mpsc::SyncSender<Save>,
    worker: thread::JoinHandle<Result<(), String>>,
}

impl Writer {
    fn start(inbox: retrowork_platform::Inbox) -> Result<Self, CommandError> {
        let (sender, receiver) = mpsc::sync_channel::<Save>(MAX_SAVES);
        let worker = thread::Builder::new()
            .name("run-args-save".into())
            .spawn(move || {
                // A queued completion can be discarded when the inbox closes.
                let mut unreported: Vec<(Arc<AtomicBool>, String)> = Vec::new();
                for save in receiver {
                    unreported.retain(|(reported, _)| !reported.load(Ordering::Relaxed));
                    let lease = Arc::clone(&save.lease);
                    let session = save.session;
                    let name = save.name.clone();
                    let result = save.commit().map_err(|error| {
                        format!("Could not save arguments for {name}: {error}. Submit the arguments again to retry.")
                    });
                    let reported = result.as_ref().err().map(|message| {
                        let reported = Arc::new(AtomicBool::new(false));
                        unreported.push((Arc::clone(&reported), message.clone()));
                        reported
                    });
                    let _ = inbox.post_blocking(Box::new(move |cx: &mut CommandContext<'_>| {
                        if let Some(workspace) = cx.services.get::<ProjectWorkspace>()
                            && workspace.finish_argument_save(session, name, result, cx)
                            && let Some(reported) = reported
                        {
                            reported.store(true, Ordering::Relaxed);
                        }
                        drop(lease);
                    }));
                }
                let errors: Vec<_> = unreported.into_iter()
                    .filter_map(|(reported, error)| (!reported.load(Ordering::Relaxed)).then_some(error))
                    .collect();
                if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
            })
            .map_err(|error| {
                CommandError::failed(format!("could not start the argument writer: {error}"))
            })?;
        Ok(Self { sender, worker })
    }

    fn submit(&self, save: Save) -> Result<(), CommandError> {
        self.sender.try_send(save).map_err(|error| {
            let message = match error {
                mpsc::TrySendError::Full(_) => {
                    "Run argument saves are still queued. Try again after they finish."
                }
                mpsc::TrySendError::Disconnected(_) => "The run argument writer stopped.",
            };
            CommandError::failed(message)
        })
    }

    /// Closes submission so the exit flow can wait for the accepted edits.
    pub(crate) fn finish(self) -> retrowork_platform::ShutdownWorker {
        drop(self.sender);
        retrowork_platform::ShutdownWorker::Fallible(self.worker)
    }
}

impl ProjectWorkspace {
    /// Queues a validated argument list without accessing the filesystem.
    pub(crate) fn save_run_arguments(
        &self,
        name: String,
        arguments: Vec<String>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        check_arguments(&arguments).map_err(CommandError::Failed)?;
        let mut state = self.state.borrow_mut();
        let session = &mut state.active;
        let current = session
            .current
            .as_ref()
            .ok_or_else(|| CommandError::failed("no project is open"))?;
        let lease = if let Some(lease) = session.argument_saves.lease.upgrade() {
            lease
        } else {
            let path = current.project.root.join(config::CONFIG_PATH);
            if let Some(reason) = cx.shell.file_reservation_reason(&path, None) {
                return Err(CommandError::failed(reason));
            }
            let lease = cx
                .shell
                .reserve_edit(vec![(path, None)])
                .ok_or_else(|| CommandError::failed("A workspace edit is in progress"))?;
            session.argument_saves.lease = Arc::downgrade(&lease);
            lease
        };
        let save = Save {
            lease,
            session: session.id,
            project: current.project.clone(),
            provider: current.provider.clone(),
            facts: session.configured.facts.clone(),
            set: session.configured.set.clone(),
            text: session
                .configured
                .error
                .is_none()
                .then(|| session.configured.text.clone())
                .flatten(),
            name,
            arguments,
        };
        let mut writer = self.argument_writer.borrow_mut();
        if writer.is_none() {
            *writer = Some(Writer::start(cx.services.inbox())?);
        }
        writer.as_ref().expect("writer was started").submit(save)?;
        session.argument_saves.pending += 1;
        cx.shell
            .trace_mut()
            .record("configuration.arguments-queued", "");
        cx.shell.set_status(SAVING);
        Ok(())
    }

    fn finish_argument_save(
        &self,
        id: u64,
        name: String,
        result: Result<(Set, String), String>,
        cx: &mut CommandContext<'_>,
    ) -> bool {
        let notify = {
            let mut state = self.state.borrow_mut();
            let active = state.active.id == id;
            let session = if active {
                &mut state.active
            } else {
                let Some(session) = state.others.get_mut(&id) else {
                    return false;
                };
                session
            };
            session.argument_saves.pending -= 1;
            match result {
                Ok((mut set, text)) => {
                    let project = &session
                        .current
                        .as_ref()
                        .expect("the project is open")
                        .project;
                    // A manifest refresh can remove a target while the save is in flight.
                    set.drop_missing_runs(project, |message| {
                        cx.shell.output().append(message, Tone::Warning)
                    });
                    let notify = session.configured.set.builds != set.builds;
                    session.configured.set = set;
                    session.configured.text = Some(text);
                    session.configured.error = None;
                    session
                        .argument_saves
                        .configurations_changed(&session.configured.set, None);
                    session.argument_saves.failed.remove(&name);
                    let description = format!("{name}: arguments changed");
                    cx.shell
                        .trace_mut()
                        .record("configuration.changed", &description);
                    if active && session.argument_saves.pending == 0 {
                        cx.shell.set_status(description);
                    }
                    notify
                }
                Err(message) => {
                    cx.shell
                        .trace_mut()
                        .record("configuration.save-failed", &message);
                    cx.shell.output().append(&message, Tone::Warning);
                    if active {
                        cx.shell.set_status(message.clone());
                    }
                    session.argument_saves.failed.insert(name, message);
                    false
                }
            }
        };
        if notify {
            self.configurations_changed(cx);
        }
        true
    }
}
