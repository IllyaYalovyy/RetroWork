//! Finds the folders that servers are started for.
//!
//! This is done beside the files. The window keeps what was found while a document needs it.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_host::{
    RawPath,
    files::Files,
    place::Place,
    task::ProcessSpec,
    work::{Cancellation, Link, Lost, Never, Question, Work, Works},
};
use retrowork_platform::{
    CommandContext, OutputLog, Tone,
    host::{Host, Running},
};
use serde::{Deserialize, Serialize};

use crate::{LanguageServers, ResolvedWorkspace, ServerSpec};

/// Resolves the folder of a file to the workspace that it is part of, with the lookup that
/// [`ServerSpec::workspace_command`] chose, if there is one.
pub type WorkspaceRoot =
    fn(&Place, &Path, Option<ProcessSpec>, &Cancellation) -> Result<ResolvedWorkspace, String>;

/// How to find the folder that the server for a file is started for.
#[derive(Clone, Copy, Debug)]
pub struct ServerRoots {
    /// The folder that a file belongs to, such as the nearest one with a manifest. `None`
    /// means that the server does not handle the file.
    pub folder: fn(&Files, &Path) -> Option<PathBuf>,
    /// Resolves such a folder to the shared workspace root. Servers with this resolver
    /// follow the open roots supplied by the adapter. Without it the folder is the root.
    pub workspace: Option<WorkspaceRoot>,
}

/// The [`ServerRoots`] of the server with this name.
struct Shared {
    server: String,
    roots: ServerRoots,
}

/// Lets the works of this module find the folders of the server that is registered as
/// `server`. Its [`ServerSpec`] has the same `roots`.
pub fn share_roots(works: &mut Works, server: &str, roots: ServerRoots) {
    works.share(Shared {
        server: server.to_owned(),
        roots,
    });
}

fn roots_of<'a>(place: &'a Place, server: &str) -> Option<&'a ServerRoots> {
    (place.shared::<Shared>())
        .find(|shared| shared.server == server)
        .map(|shared| &shared.roots)
}

/// Finds the folder that each file belongs to, for the server with the name before it.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindFolders(pub(crate) Vec<(String, RawPath)>);

impl Question for FindFolders {
    const NAME: &'static str = "find the folders of sources";
    /// One for each file, in their order.
    type Answer = Result<Vec<Option<RawPath>>, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let Self(files) = self;
        (files.into_iter())
            .map(|(server, file)| {
                let roots = roots_of(place, &server)
                    .ok_or_else(|| format!("{server} has not shared how to find them"))?;
                Ok((roots.folder)(place.files(), &file).map(RawPath::from))
            })
            .collect()
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Resolves a folder to the workspace that it is part of.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ResolveWorkspace {
    server: String,
    folder: RawPath,
    command: Option<ProcessSpec>,
}

impl Work for ResolveWorkspace {
    const NAME: &'static str = "resolve a workspace";
    type Request = Never;
    type Event = Never;
    type Answer = Result<ResolvedWorkspace, String>;

    fn run(self, place: &Place, link: &Link<Never, Never>) -> Self::Answer {
        let resolve = (roots_of(place, &self.server))
            .and_then(|roots| roots.workspace)
            .ok_or_else(|| format!("{} has not shared how to resolve it", self.server))?;
        resolve(place, &self.folder, self.command, link.over())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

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
