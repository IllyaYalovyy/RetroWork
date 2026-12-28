//! Runs one Cargo save check at a time and coalesces requests per workspace.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashSet, btree_map::Entry},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, mpsc},
    thread,
};

use retrowork_cargo::{CheckTool, check_diagnostic, collect_dependency_files};
use retrowork_host::task::{self, Stream, TaskEvent, TaskHandle, TaskOutcome};
use retrowork_platform::{CommandContext, Inbox, ModuleResource, Severity, Shell, Tone, here};
use retrowork_projects::{
    BuildConfiguration, CargoOutput, CompilerInputs, DependencyFiles, Diagnostic, Project,
    ProjectWorkspace, VerificationOutcome, VerificationRun,
};

use crate::policy::Policy;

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

/// The project and configuration when Cargo starts.
struct Check {
    request: Request,
    verification: VerificationRun,
}

impl Check {
    fn cancel_if_settings_changed(&self, workspace: &ProjectWorkspace) -> bool {
        let current = Settings::at(workspace, &self.request.project.root);
        if current.as_ref() == Some(&self.request.settings) {
            return false;
        }
        if current.is_some_and(|settings| settings.tool != self.request.settings.tool) {
            workspace.discard_verification(self.verification);
        } else {
            workspace.finish_verification(
                self.verification,
                VerificationOutcome::Cancelled,
                [],
                CompilerInputs::default(),
            );
        }
        true
    }
}

struct Running {
    check: Check,
    handle: TaskHandle,
    superseded: bool,
}

struct CheckResult {
    verdict: VerificationOutcome,
    diagnostics: Vec<Diagnostic>,
    inputs: CompilerInputs,
}

impl Running {
    fn cancel(&mut self, shell: &mut Shell) {
        if !self.superseded {
            self.superseded = true;
            self.handle.cancel();
            shell.trace_mut().record(
                "rust.check.cancelled",
                self.check.request.project.root.display().to_string(),
            );
        }
    }
}

#[derive(Default)]
struct State {
    running: Option<Running>,
    pending: BTreeMap<PathBuf, Request>,
    /// Cargo has exited, but a later save might invalidate its result.
    awaiting_ownership: BTreeMap<PathBuf, (Check, CheckResult)>,
    /// The settings of each project's last result.
    published: BTreeMap<PathBuf, Settings>,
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
            && running.check.cancel_if_settings_changed(&self.workspace)
        {
            running.cancel(cx.shell);
        }
        state
            .awaiting_ownership
            .retain(|_, (check, _)| !check.cancel_if_settings_changed(&self.workspace));
        state
            .pending
            .retain(|_, request| request.still_enabled(&self.workspace));
        state
            .artifacts
            .retain(|root, _| Policy::at(&self.workspace, root).check.tool().is_some());
        state.published.retain(|root, settings| {
            let same = Settings::at(&self.workspace, root).as_ref() == Some(settings);
            if !same {
                self.workspace.invalidate_save_check(root);
            }
            same
        });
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
        let Some(verification) = self.workspace.begin_save_check(
            &project.root,
            tool.label(),
            request.settings.build.clone(),
        ) else {
            return;
        };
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
            self.workspace
                .record_save_check_command(verification, &spec);
            // Retain the directory until Cargo is reaped even if checking is disabled.
            let mut artifacts = Some(directory);
            let mut diagnostics = Vec::new();
            let mut truncated = false;
            let mut omitted = false;
            let mut source_errors = false;
            let mut stderr = None;
            let mut error = None;
            let mut output = CargoOutput::default();
            let mut dependencies = DependencyFiles::default();
            let here = here();
            let place = here.clone();
            task::spawn_with_stdout_limit(
                &place,
                &spec,
                task::MAX_STDOUT_RECORD_BYTES,
                move |event| {
                    match event {
                        TaskEvent::Output(batch) => {
                            let mut progress = None;
                            let mut reported_error = None;
                            for line in batch.lines {
                                if let Some(reported) = output.observe(&line) {
                                    progress = Some(reported);
                                }
                                if line.stream == Stream::Stderr && !line.text.is_empty() {
                                    if line.text.starts_with("error:") {
                                        error = Some(line.text.clone());
                                    }
                                    stderr = Some(line.text);
                                } else if line.stream == Stream::Stdout {
                                    collect_dependency_files(&project, &line, &mut dependencies);
                                    truncated |= line.truncated
                                        && !line
                                            .text
                                            .starts_with("{\"reason\":\"compiler-artifact\"");
                                    if (!omitted || !source_errors)
                                        && let Some(diagnostic) =
                                            check_diagnostic(here.files(), &project, &line)
                                    {
                                        let first_source_error = !source_errors
                                            && diagnostic.severity == Severity::Error
                                            && diagnostic.location.is_some();
                                        source_errors |= first_source_error;
                                        if diagnostics.len() == MAX_DIAGNOSTICS {
                                            omitted = true;
                                            if !first_source_error {
                                                continue;
                                            }
                                            diagnostics.pop();
                                        }
                                        if first_source_error {
                                            reported_error = Some(diagnostic.clone());
                                        }
                                        diagnostics.push(diagnostic);
                                    }
                                }
                            }
                            if progress.is_some() || reported_error.is_some() {
                                let _ = inbox.post_blocking(Box::new(move |cx| {
                                    if let Some(checks) = cx.services.get::<SaveChecks>()
                                        && checks.state.borrow().running.as_ref().is_some_and(
                                            |run| {
                                                !run.superseded
                                                    && run.check.verification == verification
                                            },
                                        )
                                    {
                                        if let Some(progress) = progress {
                                            checks
                                                .workspace
                                                .verification_progress(verification, progress);
                                        }
                                        if let Some(error) = reported_error {
                                            checks
                                                .workspace
                                                .verification_source_error(verification, error);
                                        }
                                    }
                                }));
                            }
                        }
                        TaskEvent::Finished { outcome, .. } => {
                            let verdict = output.verdict(&outcome, source_errors);
                            let inputs = if verdict == VerificationOutcome::Passed {
                                std::mem::take(&mut dependencies)
                                    .read(self::here().files(), &project.root)
                            } else {
                                CompilerInputs::default()
                            };
                            // Finished is delivered after process-group cleanup, including cancellation.
                            drop(artifacts.take());
                            let mut diagnostics = std::mem::take(&mut diagnostics);
                            if !outcome.succeeded()
                                && outcome != TaskOutcome::Cancelled
                                && !diagnostics
                                    .iter()
                                    .any(|diagnostic| diagnostic.severity == Severity::Error)
                            {
                                let message = error
                                    .take()
                                    .or_else(|| stderr.take())
                                    .unwrap_or_else(|| format!("{outcome:?}"));
                                diagnostics.push(failure(tool, &message));
                            }
                            if truncated {
                                diagnostics.push(incomplete(
                                    "a Cargo output record exceeded the size limit",
                                ));
                            }
                            if omitted {
                                diagnostics.push(incomplete(&format!(
                                    "Cargo reported more than {MAX_DIAGNOSTICS} diagnostics"
                                )));
                            }
                            let _ = inbox.post_blocking(Box::new(move |cx| {
                                if let Some(checks) = cx.services.get::<SaveChecks>() {
                                    checks.finished(
                                        verification,
                                        CheckResult {
                                            verdict,
                                            diagnostics,
                                            inputs,
                                        },
                                        cx.shell,
                                    );
                                }
                            }));
                        }
                    }
                },
            )
        })();
        match launched {
            Ok(handle) => {
                shell.trace_mut().record("rust.check.started", tool.label());
                self.state.borrow_mut().running = Some(Running {
                    check: Check {
                        request,
                        verification,
                    },
                    handle,
                    superseded: false,
                });
            }
            Err(error) => {
                self.workspace.finish_verification(
                    verification,
                    VerificationOutcome::LaunchFailed(error.clone()),
                    [],
                    CompilerInputs::default(),
                );
                shell
                    .output()
                    .append(format!("{}: {error}", tool.label()), Tone::Error);
                self.publish(&request, &[failure(tool, &error)], shell);
            }
        }
    }

    fn finished(&self, verification: VerificationRun, result: CheckResult, shell: &mut Shell) {
        let Some(running) = self
            .state
            .borrow_mut()
            .running
            .take_if(|run| run.check.verification == verification)
        else {
            return;
        };
        if running.superseded {
            self.workspace.discard_verification(verification);
        } else {
            self.complete_or_wait(running.check, result, shell);
        }
        loop {
            let pending = self.state.borrow_mut().pending.pop_first();
            let Some((_, request)) = pending else { break };
            if request.still_enabled(&self.workspace) {
                self.start(request, shell);
                if self.state.borrow().running.is_some() {
                    break;
                }
            }
        }
    }

    fn complete_or_wait(&self, check: Check, result: CheckResult, shell: &mut Shell) {
        if self.workspace.await_save_ownership(check.verification) {
            self.state
                .borrow_mut()
                .awaiting_ownership
                .insert(check.request.project.root.clone(), (check, result));
            return;
        }
        let CheckResult {
            verdict,
            diagnostics,
            inputs,
        } = result;
        if check.request.still_enabled(&self.workspace)
            && self
                .workspace
                .finish_verification(check.verification, verdict, &diagnostics, inputs)
        {
            self.publish(&check.request, &diagnostics, shell);
        } else {
            self.workspace.discard_verification(check.verification);
        }
    }

    pub(crate) fn saved_sources_resolved(
        &self,
        project: Arc<Project>,
        revision: Option<u64>,
        shell: &mut Shell,
    ) {
        if revision
            .is_some_and(|revision| !self.workspace.save_check_covers(&project.root, revision))
        {
            self.check_saved(project, shell);
            return;
        }
        let held = self
            .state
            .borrow_mut()
            .awaiting_ownership
            .remove(&project.root);
        if let Some((check, result)) = held {
            self.complete_or_wait(check, result, shell);
        }
    }

    /// Checks already saved sources after consent or an explicit retry.
    pub(crate) fn check_saved(&self, project: Arc<Project>, shell: &mut Shell) {
        let Some(settings) = Settings::at(&self.workspace, &project.root) else {
            return;
        };
        let request = Request { project, settings };
        {
            let mut state = self.state.borrow_mut();
            if let Some((check, _)) = state.awaiting_ownership.remove(&request.project.root) {
                self.workspace.discard_verification(check.verification);
            }
            if let Some(running) = &mut state.running {
                if running.check.request.project.root == request.project.root {
                    self.workspace
                        .discard_verification(running.check.verification);
                    running.cancel(shell);
                }
                state.pending.insert(request.project.root.clone(), request);
                return;
            }
        }
        self.start(request, shell);
    }

    /// Hands what the check found to Problems, once for each problem: Cargo
    /// reports it again for every target that shares the source.
    fn publish(&self, request: &Request, diagnostics: &[Diagnostic], shell: &mut Shell) {
        let root = &request.project.root;
        let source = request.settings.tool.label();
        let mut seen = HashSet::new();
        let problems = (diagnostics.iter())
            .filter(|diagnostic| seen.insert(*diagnostic))
            .cloned()
            .collect();
        self.workspace
            .set_background_problems(root, source, problems);
        (self.state.borrow_mut().published).insert(root.clone(), request.settings.clone());
        shell.trace_mut().record("rust.check.published", source);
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

fn failure(tool: CheckTool, reason: &str) -> Diagnostic {
    remark(Severity::Error, format!("{}: {reason}", tool.label()))
}

fn incomplete(reason: &str) -> Diagnostic {
    let message = format!("Cargo diagnostics are incomplete because {reason}.");
    remark(Severity::Warning, message)
}

/// A problem with the check itself, which has no place in a file.
fn remark(severity: Severity, message: String) -> Diagnostic {
    Diagnostic {
        severity,
        message,
        location: None,
        end: None,
        details: Arc::default(),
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
