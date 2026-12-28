//! Runs one Cargo save check at a time and coalesces requests per workspace.

mod check;

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use retrowork_cargo::{CheckTool, Toolchain};
use retrowork_host::work::Told;
use retrowork_platform::{
    CommandContext, Shell, Tone,
    host::{Host, Running},
};
use retrowork_projects::{
    BuildConfiguration, CompilerInputs, Diagnostic, Project, ProjectWorkspace, VerificationOutcome,
    VerificationRun,
};

pub(crate) use check::CheckProject;
use check::{Checked, Order, Said, Wanted, failure};

use crate::policy::Policy;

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
    superseded: bool,
}

impl Check {
    fn is_of(&self, root: &Path) -> bool {
        self.request.project.root == root
    }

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

#[derive(Default)]
struct State {
    running: Option<Check>,
    pending: BTreeMap<PathBuf, Request>,
    /// Cargo has exited, but a later save might invalidate its result.
    awaiting_ownership: BTreeMap<PathBuf, (Check, Checked)>,
    /// The settings of each project's last result.
    published: BTreeMap<PathBuf, Settings>,
    /// Check each project while that is enabled. They keep Cargo's private files.
    checkers: BTreeMap<PathBuf, Running<Order>>,
}

impl State {
    /// Asks Cargo to stop. Its result does not count, whether it was in time or not.
    fn cancel_running(&mut self, shell: &mut Shell) {
        let Some(check) = self.running.as_mut().filter(|check| !check.superseded) else {
            return;
        };
        check.superseded = true;
        let root = &check.request.project.root;
        if let Some(checker) = self.checkers.get(root) {
            // Its end is told if it is not there any more.
            let _ = checker.send(Order::Stop);
        }
        (shell.trace_mut()).record("rust.check.cancelled", root.display().to_string());
    }

    /// Lets the private files go of projects that are not checked any more. A running
    /// check still needs them.
    fn drop_unused(&mut self, workspace: &ProjectWorkspace) {
        let running = self.running.as_ref();
        self.checkers.retain(|root, _| {
            Policy::at(workspace, root).check.tool().is_some()
                || running.is_some_and(|check| check.is_of(root))
        });
    }
}

/// Owns save checks until completion, cancellation, or module shutdown.
pub(crate) struct SaveChecks {
    workspace: Rc<ProjectWorkspace>,
    host: Host,
    state: RefCell<State>,
}

impl SaveChecks {
    pub(crate) fn new(workspace: Rc<ProjectWorkspace>, host: Host) -> Self {
        Self {
            workspace,
            host,
            state: RefCell::default(),
        }
    }

    /// Discards requests and results whose settings or open project changed.
    pub(crate) fn configurations_changed(&self, cx: &mut CommandContext<'_>) {
        let mut state = self.state.borrow_mut();
        let is_outdated = (state.running.as_ref())
            .is_some_and(|check| check.cancel_if_settings_changed(&self.workspace));
        if is_outdated {
            state.cancel_running(cx.shell);
        }
        state
            .awaiting_ownership
            .retain(|_, (check, _)| !check.cancel_if_settings_changed(&self.workspace));
        state
            .pending
            .retain(|_, request| request.still_enabled(&self.workspace));
        state.drop_unused(&self.workspace);
        state.published.retain(|root, settings| {
            let same = Settings::at(&self.workspace, root).as_ref() == Some(settings);
            if !same {
                self.workspace.invalidate_save_check(root);
            }
            same
        });
    }

    fn start(&self, request: Request) {
        let project = Arc::clone(&request.project);
        let root = &project.root;
        let settings = &request.settings;
        let verification =
            self.workspace
                .begin_save_check(root, settings.tool.label(), settings.build.clone());
        let Some(verification) = verification else {
            return;
        };
        let wanted = Wanted {
            tool: settings.tool,
            toolchain: (self.workspace)
                .with_project_facts(root, Toolchain::from_facts)
                .flatten(),
            build: settings.build.clone(),
            project: Arc::clone(&project),
        };
        let mut state = self.state.borrow_mut();
        state.running = Some(Check {
            request,
            verification,
            superseded: false,
        });
        let checker = (state.checkers.entry(root.clone())).or_insert_with(|| {
            let root = root.clone();
            self.host.start(CheckProject, move |told, cx| {
                if let Some(checks) = cx.services.get::<Self>() {
                    checks.hear(&root, told, cx.shell);
                }
            })
        });
        // Its end is told if it cannot check anything.
        let _ = checker.send(Order::Check(Box::new(wanted)));
    }

    /// Takes up what the check of the project at `root` tells.
    fn hear(&self, root: &Path, told: Told<Said, Result<(), String>>, shell: &mut Shell) {
        let running = |state: &State| {
            let check = state.running.as_ref()?;
            let counts = check.is_of(root) && !check.superseded;
            counts.then_some((check.verification, check.request.settings.tool))
        };
        let running = running(&self.state.borrow());
        match told {
            Told::Event(Said::Starts(spec)) => {
                if let Some((verification, tool)) = running {
                    (self.workspace).record_save_check_command(verification, &spec);
                    shell.trace_mut().record("rust.check.started", tool.label());
                }
            }
            Told::Event(Said::News { progress, error }) => {
                let Some((verification, _)) = running else {
                    return;
                };
                if let Some(progress) = progress {
                    self.workspace.verification_progress(verification, progress);
                }
                if let Some(error) = error {
                    self.workspace
                        .verification_source_error(verification, error);
                }
            }
            Told::Event(Said::Checked(checked)) => {
                self.finished(root, checked.map(|checked| *checked), shell);
            }
            Told::Ended(ended) => {
                self.state.borrow_mut().checkers.remove(root);
                let reason = ended.err().unwrap_or_else(|| "it has ended".into());
                self.finished(root, Err(reason), shell);
            }
        }
    }

    /// Ends the running check, if it is the one of the project at `root`, and starts the
    /// next one that waits.
    fn finished(&self, root: &Path, checked: Result<Checked, String>, shell: &mut Shell) {
        let check = (self.state.borrow_mut().running).take_if(|check| check.is_of(root));
        let Some(check) = check else {
            return;
        };
        match checked {
            _ if check.superseded => self.workspace.discard_verification(check.verification),
            Ok(checked) => self.complete_or_wait(check, checked, shell),
            Err(reason) => self.failed(&check, reason, shell),
        }
        self.state.borrow_mut().drop_unused(&self.workspace);
        while self.state.borrow().running.is_none() {
            let pending = self.state.borrow_mut().pending.pop_first();
            let Some((_, request)) = pending else { break };
            if request.still_enabled(&self.workspace) {
                self.start(request);
            }
        }
    }

    /// Tells that Cargo could not be started.
    fn failed(&self, check: &Check, reason: String, shell: &mut Shell) {
        let tool = check.request.settings.tool;
        let message = format!("{}: {reason}", tool.label());
        shell.output().append(message, Tone::Error);
        let problems = [failure(tool, &reason)];
        self.workspace.finish_verification(
            check.verification,
            VerificationOutcome::LaunchFailed(reason),
            [],
            CompilerInputs::default(),
        );
        self.publish(&check.request, &problems, shell);
    }

    fn complete_or_wait(&self, check: Check, checked: Checked, shell: &mut Shell) {
        if self.workspace.await_save_ownership(check.verification) {
            self.state
                .borrow_mut()
                .awaiting_ownership
                .insert(check.request.project.root.clone(), (check, checked));
            return;
        }
        let Checked {
            verdict,
            diagnostics,
            inputs,
        } = checked;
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
        if let Some((check, checked)) = held {
            self.complete_or_wait(check, checked, shell);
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
            let root = &request.project.root;
            if let Some((check, _)) = state.awaiting_ownership.remove(root) {
                self.workspace.discard_verification(check.verification);
            }
            if let Some(running) = &state.running {
                if running.is_of(root) {
                    self.workspace.discard_verification(running.verification);
                    state.cancel_running(shell);
                }
                state.pending.insert(root.clone(), request);
                return;
            }
        }
        self.start(request);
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
