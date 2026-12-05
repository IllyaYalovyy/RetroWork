//! A single running Cargo check and a replaceable pending request.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashSet, btree_map::Entry},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, atomic::Ordering, mpsc},
    thread,
};

use retrowork_cargo::{CheckTool, check_diagnostic};
use retrowork_platform::{
    CommandContext, DocumentId, DocumentObserver, Inbox, ModuleResource, Severity, Shell,
    TextPoint, Tone,
    document_session::{Diagnostic as EditorDiagnostic, DocumentSession},
    task::{self, Stream, TaskEvent, TaskHandle, TaskOutcome},
};
use retrowork_projects::{BuildConfiguration, Diagnostic, Project, ProjectWorkspace};

use crate::{cargo_root, policy::Policy};

const MAX_DIAGNOSTICS: usize = 1_000;

#[derive(Clone, PartialEq)]
struct Settings {
    tool: CheckTool,
    build: Option<BuildConfiguration>,
}

impl Settings {
    fn at(workspace: &ProjectWorkspace, root: &Path) -> Option<Self> {
        Some(Self {
            tool: Policy::at(workspace, root).check.tool()?,
            build: workspace.build_configuration_for_root(root),
        })
    }
}

struct Request {
    project: Arc<Project>,
    settings: Settings,
}

impl Request {
    fn still_enabled(&self, workspace: &ProjectWorkspace) -> bool {
        Settings::at(workspace, &self.project.root).as_ref() == Some(&self.settings)
    }
}

#[derive(PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    revision: u64,
    baseline: u64,
}

impl Stamp {
    fn of(session: &DocumentSession) -> Option<Self> {
        let status = session.status();
        (!status.dirty && !status.saving && status.external.is_none()).then(|| Self {
            path: session.path(),
            revision: session.revision(),
            baseline: session.baseline().load(Ordering::Acquire),
        })
    }
}

struct Running {
    request: Request,
    handle: TaskHandle,
    stamps: BTreeMap<DocumentId, Stamp>,
    superseded: bool,
}

impl Running {
    fn cancel(&mut self, shell: &mut Shell) {
        if !self.superseded {
            self.superseded = true;
            self.handle.cancel();
            shell.trace_mut().record(
                "rust.check.cancelled",
                self.request.project.root.display().to_string(),
            );
        }
    }
}

#[derive(Default)]
struct State {
    running: Option<Running>,
    pending: Option<Request>,
    published: BTreeMap<PathBuf, Published>,
    /// Private Cargo artifacts retained while each project's checks are enabled.
    artifacts: BTreeMap<PathBuf, Arc<Artifacts>>,
    cleanup: Option<Cleanup>,
}

struct Cleanup {
    sender: mpsc::Sender<tempfile::TempDir>,
    worker: thread::JoinHandle<()>,
}

/// Queues deletion when both the project and its running check release ownership.
struct Artifacts {
    directory: Option<tempfile::TempDir>,
    cleanup: mpsc::Sender<tempfile::TempDir>,
}

impl Artifacts {
    fn path(&self) -> &Path {
        self.directory.as_ref().expect("directory is owned").path()
    }
}

impl Drop for Artifacts {
    fn drop(&mut self) {
        let directory = self.directory.take().expect("directory is owned");
        if let Err(error) = self.cleanup.send(directory) {
            // A stopped worker cannot delete the directory. Avoid deleting it on the caller.
            let _ = error.0.keep();
        }
    }
}

/// Drains queued directories even after the UI inbox closes.
fn start_cleanup(
    mut remove: impl FnMut(tempfile::TempDir) + Send + 'static,
) -> std::io::Result<Cleanup> {
    let (sender, queue) = mpsc::channel();
    let worker = thread::Builder::new()
        .name("save-check-cleanup".into())
        .spawn(move || {
            for directory in queue {
                remove(directory);
            }
        })?;
    Ok(Cleanup { sender, worker })
}

/// Records which documents received this project's latest saved marks.
struct Published {
    settings: Settings,
    marked: HashSet<DocumentId>,
}

/// Owns save checks until completion, cancellation, or module shutdown.
pub(crate) struct SaveChecks {
    workspace: Rc<ProjectWorkspace>,
    inbox: Inbox,
    state: RefCell<State>,
}

impl SaveChecks {
    pub(crate) fn new(workspace: Rc<ProjectWorkspace>, inbox: Inbox) -> Self {
        Self {
            workspace,
            inbox,
            state: RefCell::default(),
        }
    }

    /// Discards requests and results whose settings or open project changed.
    pub(crate) fn configurations_changed(&self, cx: &mut CommandContext<'_>) {
        let mut state = self.state.borrow_mut();
        if let Some(running) = &mut state.running
            && !running.request.still_enabled(&self.workspace)
        {
            running.cancel(cx.shell);
        }
        state
            .pending
            .take_if(|request| !request.still_enabled(&self.workspace));
        state
            .artifacts
            .retain(|root, _| Policy::at(&self.workspace, root).check.tool().is_some());
        state.published.retain(|root, result| {
            let current = Settings::at(&self.workspace, root);
            if current.as_ref() == Some(&result.settings) {
                return true;
            }
            self.workspace
                .set_background_problems(root, result.settings.tool.label(), Vec::new());
            for (id, session) in documents(cx.shell) {
                if result.marked.contains(&id) {
                    session.set_saved_diagnostics(Vec::new());
                }
            }
            false
        });
    }

    fn project_for(&self, path: &Path) -> Option<Arc<Project>> {
        self.workspace
            .project_for_package("cargo", &cargo_root(path)?)
    }

    fn artifacts(&self, root: &Path) -> Result<Arc<Artifacts>, String> {
        let mut state = self.state.borrow_mut();
        let State {
            artifacts, cleanup, ..
        } = &mut *state;
        let directory = match artifacts.entry(root.to_owned()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                if cleanup.is_none() {
                    *cleanup = Some(start_cleanup(drop).map_err(|error| {
                        format!("cannot start check artifact cleanup: {error}")
                    })?);
                }
                let cleanup = cleanup
                    .as_ref()
                    .expect("cleanup worker is started")
                    .sender
                    .clone();
                let directory = tempfile::Builder::new()
                    .prefix("retrowork-save-check-")
                    .tempdir()
                    .map_err(|error| format!("cannot create check artifact directory: {error}"))?;
                entry.insert(Arc::new(Artifacts {
                    directory: Some(directory),
                    cleanup,
                }))
            }
        };
        Ok(Arc::clone(directory))
    }

    fn start(&self, request: Request, shell: &mut Shell) {
        let project = Arc::clone(&request.project);
        let tool = request.settings.tool;
        let inbox = self.inbox.clone();
        let launched = (|| {
            let directory = self.artifacts(&project.root)?;
            let toolchain = self
                .workspace
                .with_project_facts(&project.root, retrowork_cargo::Toolchain::from_facts)
                .flatten();
            let spec = tool.plan(
                &project,
                toolchain.as_ref(),
                request.settings.build.as_ref(),
                directory.path(),
            )?;
            if let Some(toolchain) = toolchain {
                self.workspace.record_tool_command(
                    &project.root,
                    tool.label(),
                    &toolchain.summary(),
                    &spec,
                );
            }
            // Retain the directory until Cargo is reaped even if checking is disabled.
            let mut artifacts = Some(directory);
            let mut diagnostics = Vec::new();
            let mut truncated = false;
            let mut omitted = false;
            let mut stderr = None;
            let mut error = None;
            task::spawn_with_stdout_limit(&spec, task::MAX_STDOUT_RECORD_BYTES, move |event| {
                match event {
                    TaskEvent::Output(batch) => {
                        for line in batch.lines {
                            if line.stream == Stream::Stderr && !line.text.is_empty() {
                                if line.text.starts_with("error:") {
                                    error = Some(line.text.clone());
                                }
                                stderr = Some(line.text);
                            } else if line.stream == Stream::Stdout {
                                truncated |= line.truncated;
                                if !omitted
                                    && let Some((mut diagnostic, end)) =
                                        check_diagnostic(&project, &line)
                                {
                                    if diagnostics.len() == MAX_DIAGNOSTICS {
                                        omitted = true;
                                        continue;
                                    }
                                    if let Some(location) = &mut diagnostic.location
                                        && let Ok(file) = location.file.canonicalize()
                                    {
                                        location.file = file;
                                    }
                                    diagnostics.push((diagnostic, end));
                                }
                            }
                        }
                    }
                    TaskEvent::Finished { outcome, .. } => {
                        // Finished is delivered after process-group cleanup, including cancellation.
                        drop(artifacts.take());
                        let mut diagnostics = std::mem::take(&mut diagnostics);
                        if !outcome.succeeded()
                            && outcome != TaskOutcome::Cancelled
                            && !diagnostics
                                .iter()
                                .any(|(diagnostic, _)| diagnostic.severity == Severity::Error)
                        {
                            let message = error
                                .take()
                                .or_else(|| stderr.take())
                                .unwrap_or_else(|| format!("{outcome:?}"));
                            diagnostics.push((failure(tool, &message), None));
                        }
                        if truncated {
                            diagnostics.push((Diagnostic {
                            severity: Severity::Warning,
                            message: "Check results are incomplete because a Cargo output record exceeded the size limit.".into(),
                            location: None,
                        }, None));
                        }
                        if omitted {
                            diagnostics.push((Diagnostic {
                                severity: Severity::Warning,
                                message: format!("Check results are incomplete because Cargo reported more than {MAX_DIAGNOSTICS} diagnostics."),
                                location: None,
                            }, None));
                        }
                        let _ = inbox.post_blocking(Box::new(move |cx| {
                            if let Some(checks) = cx.services.get::<SaveChecks>() {
                                checks.finished(diagnostics, cx.shell);
                            }
                        }));
                    }
                }
            })
        })();
        let stamps = documents(shell)
            .filter_map(|(id, session)| {
                let stamp = Stamp::of(&session)?;
                self.project_for(&stamp.path)
                    .filter(|project| project.root == request.project.root)
                    .map(|_| (id, stamp))
            })
            .collect();
        match launched {
            Ok(handle) => {
                shell.trace_mut().record("rust.check.started", tool.label());
                self.state.borrow_mut().running = Some(Running {
                    request,
                    handle,
                    stamps,
                    superseded: false,
                });
            }
            Err(error) => {
                shell
                    .output()
                    .append(format!("{}: {error}", tool.label()), Tone::Error);
                self.publish(
                    &request,
                    &stamps,
                    vec![(failure(tool, &error), None)],
                    shell,
                );
            }
        }
    }

    fn finished(&self, diagnostics: Vec<(Diagnostic, Option<TextPoint>)>, shell: &mut Shell) {
        let Some(running) = self.state.borrow_mut().running.take() else {
            return;
        };
        if !running.superseded && running.request.still_enabled(&self.workspace) {
            self.publish(&running.request, &running.stamps, diagnostics, shell);
        }
        let pending = self.state.borrow_mut().pending.take();
        if let Some(request) = pending.filter(|request| request.still_enabled(&self.workspace)) {
            self.start(request, shell);
        }
    }

    fn publish(
        &self,
        request: &Request,
        stamps: &BTreeMap<DocumentId, Stamp>,
        diagnostics: Vec<(Diagnostic, Option<TextPoint>)>,
        shell: &mut Shell,
    ) {
        let root = &request.project.root;
        let source = request.settings.tool.label();
        let mut by_file: BTreeMap<&Path, Vec<EditorDiagnostic>> = BTreeMap::new();
        let mut problems = Vec::new();
        let mut seen = HashSet::new();
        for (diagnostic, end) in diagnostics
            .iter()
            .filter(|diagnostic| seen.insert(*diagnostic))
        {
            problems.push(diagnostic.clone());
            if let Some(location) = &diagnostic.location {
                let start = TextPoint::new(location.line, location.column);
                by_file
                    .entry(&location.file)
                    .or_default()
                    .push(EditorDiagnostic {
                        start,
                        end: end.unwrap_or(start).max(start),
                        severity: diagnostic.severity,
                        message: diagnostic.message.clone(),
                        source: source.into(),
                    });
            }
        }
        let mut updated = HashSet::new();
        let mut marked = HashSet::new();
        for (id, session) in documents(shell) {
            let path = session.path();
            if self
                .project_for(&path)
                .is_some_and(|project| project.root == *root)
            {
                let marks = match (stamps.get(&id), Stamp::of(&session)) {
                    (Some(before), Some(after)) if *before == after => {
                        by_file.get(path.as_path()).cloned().unwrap_or_default()
                    }
                    _ => Vec::new(),
                };
                updated.insert(id);
                if !marks.is_empty() {
                    marked.insert(id);
                }
                session.set_saved_diagnostics(marks);
            }
        }
        self.workspace
            .set_background_problems(root, source, problems);
        let mut state = self.state.borrow_mut();
        for result in state.published.values_mut() {
            result.marked.retain(|id| !updated.contains(id));
        }
        state.published.insert(
            root.clone(),
            Published {
                settings: request.settings.clone(),
                marked,
            },
        );
        shell.trace_mut().record("rust.check.published", source);
    }
}

impl DocumentObserver for SaveChecks {
    fn documents_changed(&self, _: &Shell) {}

    fn document_saved(&self, path: &Path, cx: &mut CommandContext<'_>) {
        let is_manifest = path.file_name().is_some_and(|name| name == "Cargo.toml");
        let is_rust = path.extension().is_some_and(|extension| extension == "rs");
        if !(is_manifest || is_rust) {
            return;
        }
        let Some(project) = self.project_for(path) else {
            return;
        };
        let Some(settings) = Settings::at(&self.workspace, &project.root) else {
            return;
        };
        let request = Request { project, settings };
        {
            let mut state = self.state.borrow_mut();
            if let Some(running) = &mut state.running {
                running.cancel(cx.shell);
                state.pending = Some(request);
                return;
            }
        }
        self.start(request, cx.shell);
    }
}

impl ModuleResource for SaveChecks {
    fn shutdown(&self) {
        drop(self.begin_shutdown());
    }

    fn begin_shutdown(&self) -> Option<retrowork_platform::ShutdownWorker> {
        let state = std::mem::take(&mut *self.state.borrow_mut());
        state.cleanup.map(|cleanup| cleanup.worker.into())
    }
}

fn documents(shell: &Shell) -> impl Iterator<Item = (DocumentId, DocumentSession)> + '_ {
    shell
        .documents()
        .iter()
        .filter_map(|document| Some((document.id, document.provider.session()?)))
}

fn failure(tool: CheckTool, reason: &str) -> Diagnostic {
    Diagnostic {
        severity: Severity::Error,
        message: format!("{}: {reason}", tool.label()),
        location: None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use retrowork_platform::Platform;

    use super::*;

    #[test]
    fn idle_shutdown_returns_while_artifact_deletion_is_held() {
        let platform = Platform::builder()
            .module(retrowork_editor::EditorModule)
            .module(retrowork_projects::ProjectsModule::default())
            .module(retrowork_cargo::CargoModule)
            .module(retrowork_language_server::LanguageServerModule)
            .module(crate::RustModule)
            .build();
        let checks = platform.services().get::<SaveChecks>().unwrap();
        let (entered, working) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let (removed, done) = mpsc::channel();
        let patience = Duration::from_secs(5);
        checks.state.borrow_mut().cleanup = Some(
            start_cleanup(move |directory| {
                entered.send(()).unwrap();
                wait.recv_timeout(patience).unwrap();
                drop(directory);
                removed.send(()).unwrap();
            })
            .unwrap(),
        );
        let path = checks
            .artifacts(Path::new("/project"))
            .unwrap()
            .path()
            .to_owned();
        std::fs::write(path.join("artifact"), "cached output").unwrap();

        let shutdown = platform
            .begin_shutdown()
            .expect("cleanup is part of normal exit");
        working.recv_timeout(patience).unwrap();
        assert!(path.join("artifact").is_file());
        release.send(()).unwrap();
        done.recv_timeout(patience).unwrap();
        shutdown.shutdown(patience).unwrap();
        assert!(!path.exists());
    }
}
