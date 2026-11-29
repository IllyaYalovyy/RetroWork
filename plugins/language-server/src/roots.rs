//! Resolves workspace roots off the UI thread, one candidate at a time.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    thread,
};

use retrowork_platform::{Inbox, OutputLog, Tone, task::Cancellation};

use crate::{LanguageServers, ServerSpec};

type Key = (String, PathBuf);

/// The adapter and candidate folder selected when a document opens or moves.
pub(crate) struct Candidate {
    pub(crate) spec: Rc<ServerSpec>,
    key: Key,
}

impl Candidate {
    pub(crate) fn new(spec: Rc<ServerSpec>, folder: PathBuf) -> Self {
        let key = (spec.name.clone(), folder);
        Self { spec, key }
    }
}

#[derive(Default)]
pub(crate) struct Roots {
    /// Results, including failures, are retained only while a candidate is in use.
    resolved: HashMap<Key, Option<PathBuf>>,
    /// A cancelled lookup keeps this slot until its worker finishes.
    running: Option<(Key, Cancellation)>,
}

impl Roots {
    pub(crate) fn get<'a>(&'a self, candidate: &'a Candidate) -> Option<&'a PathBuf> {
        if candidate.spec.workspace_root.is_some() {
            self.resolved.get(&candidate.key)?.as_ref()
        } else {
            Some(&candidate.key.1)
        }
    }

    /// Whether the candidate belongs to the root or still needs a lookup.
    pub(crate) fn may_belong(&self, candidate: &Candidate, root: &Path) -> bool {
        candidate.spec.workspace_root.is_some()
            && self
                .resolved
                .get(&candidate.key)
                .is_none_or(|found| found.as_deref() == Some(root))
    }

    /// Drops stale results, cancels work with no documents, and starts the
    /// next lookup if the worker slot is free.
    pub(crate) fn update<'a>(
        &mut self,
        candidates: impl Iterator<Item = &'a Candidate>,
        inbox: &Inbox,
        output: &OutputLog,
    ) {
        let candidates: HashMap<_, _> = candidates
            .filter_map(|candidate| Some((&candidate.key, candidate.spec.workspace_root?)))
            .collect();
        self.resolved.retain(|key, _| candidates.contains_key(key));
        if let Some((key, cancellation)) = &self.running {
            if !candidates.contains_key(key) {
                cancellation.cancel();
            }
            return;
        }
        for (key, resolve) in candidates {
            if self.resolved.contains_key(key) {
                continue;
            }
            let cancellation = Cancellation::default();
            let worker_key = key.clone();
            let worker_cancellation = cancellation.clone();
            let inbox = inbox.clone();
            match thread::Builder::new()
                .name("language-server-root".into())
                .spawn(move || {
                    let result = resolve(&worker_key.1, &worker_cancellation);
                    let _ = inbox.post_blocking(Box::new(move |cx| {
                        if let Some(servers) = cx.services.get::<LanguageServers>() {
                            servers.root_resolved(result, cx.shell.output());
                        }
                    }));
                }) {
                Ok(_) => {
                    self.running = Some((key.clone(), cancellation));
                    break;
                }
                Err(error) => self.record(key.clone(), Err(error.to_string()), output),
            }
        }
    }

    /// Completes the current lookup. A result can arrive after cancellation.
    pub(crate) fn complete(&mut self, result: Result<PathBuf, String>, output: &OutputLog) {
        if let Some((key, cancellation)) = self.running.take()
            && !cancellation.is_cancelled()
        {
            self.record(key, result, output);
        }
    }

    fn record(&mut self, key: Key, result: Result<PathBuf, String>, output: &OutputLog) {
        if let Err(reason) = &result {
            output.append(
                format!(
                    "Cannot locate the workspace for {}: {reason}",
                    key.1.display()
                ),
                Tone::Error,
            );
        }
        self.resolved.insert(key, result.ok());
    }

    pub(crate) fn cancel(&self) {
        if let Some((_, cancellation)) = &self.running {
            cancellation.cancel();
        }
    }
}
