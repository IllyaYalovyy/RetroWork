//! Resolves workspace roots off the UI thread, one candidate at a time.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    thread,
};

use retrowork_host::work::Cancellation;
use retrowork_platform::{CommandContext, Inbox, OutputLog, Tone};

use crate::{LanguageServers, ResolvedWorkspace, ServerSpec};

pub(crate) type Key = (String, PathBuf);

/// The adapter and candidate folder selected when a document opens or moves.
pub(crate) struct Candidate {
    pub(crate) spec: Rc<ServerSpec>,
    pub(crate) key: Key,
    /// Lookup with an open project's tools, selected before leaving the UI thread.
    pub(crate) command: Option<Result<retrowork_host::task::ProcessSpec, String>>,
}

impl Candidate {
    pub(crate) fn new(spec: Rc<ServerSpec>, folder: PathBuf) -> Self {
        let key = (spec.name.clone(), folder);
        let command = spec
            .workspace_command
            .as_ref()
            .and_then(|choose| choose(&key.1));
        Self { spec, key, command }
    }

    /// The nearest candidate folder, before workspace resolution.
    pub(crate) fn folder(&self) -> &Path {
        &self.key.1
    }
}

#[derive(Default)]
pub(crate) struct Roots {
    /// Results, including failures, are retained only while a candidate is in use.
    resolved: HashMap<Key, Result<ResolvedWorkspace, String>>,
    /// A cancelled lookup keeps this slot until its worker finishes.
    running: Option<(Key, Cancellation)>,
}

impl Roots {
    pub(crate) fn get<'a>(&'a self, candidate: &'a Candidate) -> Option<&'a PathBuf> {
        if candidate.spec.workspace_root.is_some() {
            self.resolved
                .get(&candidate.key)?
                .as_ref()
                .ok()
                .map(|workspace| &workspace.root)
        } else {
            Some(&candidate.key.1)
        }
    }

    /// The process selected by the root resolver, if the adapter supplies one.
    pub(crate) fn process(
        &self,
        candidate: &Candidate,
    ) -> Option<&Result<retrowork_host::task::ProcessSpec, String>> {
        self.resolved
            .get(&candidate.key)?
            .as_ref()
            .ok()?
            .process
            .as_ref()
    }

    /// Whether this document still needs its workspace resolved.
    pub(crate) fn is_pending(&self, candidate: &Candidate) -> bool {
        candidate.spec.workspace_root.is_some() && !self.resolved.contains_key(&candidate.key)
    }

    /// Whether the candidate belongs to the root or still needs a lookup.
    pub(crate) fn may_belong(&self, candidate: &Candidate, root: &Path) -> bool {
        candidate.spec.workspace_root.is_some()
            && match self.resolved.get(&candidate.key) {
                Some(Ok(found)) => found.root == root,
                Some(Err(_)) => candidate.folder().starts_with(root),
                None => true,
            }
    }

    pub(crate) fn failure(&self, candidate: &Candidate) -> Option<&str> {
        self.resolved
            .get(&candidate.key)?
            .as_ref()
            .err()
            .map(String::as_str)
    }

    pub(crate) fn failures(&self) -> impl Iterator<Item = (&str, &Path, &str)> {
        self.resolved.iter().filter_map(|((name, folder), result)| {
            Some((
                name.as_str(),
                folder.as_path(),
                result.as_ref().err()?.as_str(),
            ))
        })
    }

    /// Makes failed lookups eligible for the worker again.
    pub(crate) fn retry(&mut self, only: Option<(&str, &Path)>) {
        self.resolved.retain(|(name, folder), result| {
            result.is_ok() || only.is_some_and(|only| only != (name.as_str(), folder.as_path()))
        });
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
            .filter_map(|candidate| {
                Some((
                    &candidate.key,
                    (candidate.spec.workspace_root?, &candidate.command),
                ))
            })
            .collect();
        self.resolved.retain(|key, _| candidates.contains_key(key));
        if let Some((key, cancellation)) = &self.running {
            if !candidates.contains_key(key) {
                cancellation.cancel();
            }
            return;
        }
        for (key, (resolve, command)) in candidates {
            if self.resolved.contains_key(key) {
                continue;
            }
            let cancellation = Cancellation::default();
            let worker_key = key.clone();
            let worker_cancellation = cancellation.clone();
            let inbox = inbox.clone();
            let command = command.clone();
            match thread::Builder::new()
                .name("language-server-root".into())
                .spawn(move || {
                    let result = command
                        .transpose()
                        .and_then(|command| resolve(&worker_key.1, command, &worker_cancellation));
                    let _ = inbox.post_blocking(Box::new(move |cx| {
                        if let Some(servers) = cx.services.get::<LanguageServers>() {
                            servers.root_resolved(result, cx);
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
    pub(crate) fn complete(
        &mut self,
        result: Result<ResolvedWorkspace, String>,
        cx: &mut CommandContext<'_>,
    ) {
        if let Some((key, cancellation)) = self.running.take()
            && !cancellation.is_cancelled()
        {
            if result.is_err() {
                cx.shell.trace_mut().record(
                    "language-server.workspace-lookup-failed",
                    key.1.display().to_string(),
                );
            }
            self.record(key, result, cx.shell.output());
        }
    }

    /// Invalidates cached lookups and discards in-flight reads of older inputs.
    pub(crate) fn refresh(&mut self, matches: impl Fn(&Key) -> bool) {
        self.resolved.retain(|key, _| !matches(key));
        if let Some((key, cancellation)) = &self.running
            && matches(key)
        {
            cancellation.cancel();
        }
    }

    fn record(&mut self, key: Key, result: Result<ResolvedWorkspace, String>, output: &OutputLog) {
        if let Err(reason) = &result {
            output.append(
                format!(
                    "Cannot locate the workspace for {}: {reason}",
                    key.1.display()
                ),
                Tone::Error,
            );
        }
        self.resolved.insert(key, result);
    }

    pub(crate) fn cancel(&self) {
        if let Some((_, cancellation)) = &self.running {
            cancellation.cancel();
        }
    }
}
