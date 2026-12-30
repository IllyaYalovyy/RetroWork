//! Which servers the files of the open documents have.

use std::collections::HashMap;

use retrowork_host::task::ProcessSpec;
use retrowork_platform::{
    CommandContext, OutputLog, Tone,
    host::{Host, Running},
};

use crate::{
    LanguageServers, ResolvedWorkspace, ServerSpec,
    roots::ResolveWorkspace,
    window::{Path, PathBuf, Rc},
};

pub(crate) type Key = (String, PathBuf);

/// The adapter and the folder that a document belongs to.
pub(crate) struct Candidate {
    pub(crate) spec: Rc<ServerSpec>,
    pub(crate) key: Key,
    /// Lookup with the tools of an open project.
    pub(crate) command: Option<Result<ProcessSpec, String>>,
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
    /// The lookup that is under way. Folders are resolved one after the other.
    running: Option<(Key, Running)>,
}

impl Roots {
    pub(crate) fn get<'a>(&'a self, candidate: &'a Candidate) -> Option<&'a PathBuf> {
        if candidate.spec.resolves_workspaces() {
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
    pub(crate) fn process(&self, candidate: &Candidate) -> Option<&Result<ProcessSpec, String>> {
        self.resolved
            .get(&candidate.key)?
            .as_ref()
            .ok()?
            .process
            .as_ref()
    }

    /// Whether this document still needs its workspace resolved.
    pub(crate) fn is_pending(&self, candidate: &Candidate) -> bool {
        candidate.spec.resolves_workspaces() && !self.resolved.contains_key(&candidate.key)
    }

    /// Whether the candidate belongs to the root or still needs a lookup.
    pub(crate) fn may_belong(&self, candidate: &Candidate, root: &Path) -> bool {
        candidate.spec.resolves_workspaces()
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

    /// Lets failed lookups be tried again.
    pub(crate) fn retry(&mut self, only: Option<(&str, &Path)>) {
        self.resolved.retain(|(name, folder), result| {
            result.is_ok() || only.is_some_and(|only| only != (name.as_str(), folder.as_path()))
        });
    }

    /// Drops what no document needs any more, also a lookup, and starts the next one
    /// unless one is under way.
    pub(crate) fn update<'a>(
        &mut self,
        candidates: impl Iterator<Item = &'a Candidate>,
        host: &Host,
        output: &OutputLog,
    ) {
        let candidates: HashMap<_, _> = candidates
            .filter(|candidate| candidate.spec.resolves_workspaces())
            .map(|candidate| (&candidate.key, &candidate.command))
            .collect();
        self.resolved.retain(|key, _| candidates.contains_key(key));
        if (self.running.as_ref()).is_some_and(|(key, _)| candidates.contains_key(key)) {
            return;
        }
        self.running = None;
        for (key, command) in candidates {
            if self.resolved.contains_key(key) {
                continue;
            }
            match command.clone().transpose() {
                Ok(command) => {
                    let lookup = ResolveWorkspace {
                        server: key.0.clone(),
                        folder: key.1.clone().into(),
                        command,
                    };
                    let running = host.ask(lookup, |result, cx| {
                        if let Some(servers) = cx.services.get::<LanguageServers>() {
                            servers.root_resolved(result, cx);
                        }
                    });
                    self.running = Some((key.clone(), running));
                    break;
                }
                Err(reason) => self.record(key.clone(), Err(reason), output),
            }
        }
    }

    /// Takes the result of the lookup that was under way.
    pub(crate) fn complete(
        &mut self,
        result: Result<ResolvedWorkspace, String>,
        cx: &mut CommandContext<'_>,
    ) {
        if let Some((key, _)) = self.running.take() {
            if result.is_err() {
                cx.shell.trace_mut().record(
                    "language-server.workspace-lookup-failed",
                    key.1.display().to_string(),
                );
            }
            self.record(key, result, cx.shell.output());
        }
    }

    /// Forgets what was found, or is being looked for, with older inputs.
    pub(crate) fn refresh(&mut self, matches: impl Fn(&Key) -> bool) {
        self.resolved.retain(|key, _| !matches(key));
        self.running.take_if(|(key, _)| matches(key));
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
}
