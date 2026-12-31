//! Checks projects with Cargo when they open and after a save: one at a time, with at most
//! one waiting request for each workspace. Between them it has Clippy look at packages for
//! modules that want to know all that it can find.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::Arc,
};

use retrowork_cargo::{CheckTool, Toolchain, plan_lints};
use retrowork_host::{Stop, work::Told};
use retrowork_platform::{
    CommandContext, Document, Shell, Tone,
    host::{Host, Running},
};
use retrowork_projects::{
    BuildConfiguration, CompilerInputs, Diagnostic, LintEnd, Linted, Lints, Project,
    ProjectWorkspace, Unit, VerificationOutcome, VerificationRun,
};

use crate::{
    check::{CheckProject, Checked, LintPackage, Said, failure},
    window::policy::{Check as Checks, Policy},
};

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
    work: Running<Stop>,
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

/// A package that Clippy is to look at for a module.
struct Lint {
    project: Arc<Project>,
    unit: Unit,
    file: PathBuf,
    /// Belongs to the module that asked.
    host: Host,
    then: LintEnd,
}

/// Clippy looks at a package.
struct Linting {
    lint: Lint,
    /// Whether a check goes first. Then this starts again after it. What Cargo has done of
    /// it by then stays.
    is_put_off: bool,
    work: Running<Stop>,
}

#[derive(Default)]
struct State {
    /// Where Clippy is to look when no check runs or waits.
    lints: VecDeque<Lint>,
    linting: Option<Linting>,
    running: Option<Check>,
    pending: BTreeMap<PathBuf, Request>,
    /// Cargo has exited, but a later save might invalidate its result.
    awaiting_ownership: BTreeMap<PathBuf, (Check, Checked)>,
    /// What checks each open project whose checks are on.
    tools: BTreeMap<PathBuf, CheckTool>,
    /// The settings of each project's last result.
    published: BTreeMap<PathBuf, Settings>,
}

impl State {
    /// Asks Cargo to stop. Its result does not count, whether it was in time or not.
    fn cancel_running(&mut self, shell: &mut Shell) {
        let Some(check) = self.running.as_mut().filter(|check| !check.superseded) else {
            return;
        };
        check.superseded = true;
        // Its end is told if it is not there any more.
        let _ = check.work.send(Stop);
        let root = &check.request.project.root;
        (shell.trace_mut()).record("rust.check.cancelled", root.display().to_string());
    }
}

/// Owns these checks until completion, cancellation, or module shutdown.
pub(crate) struct SaveChecks {
    this: Weak<Self>,
    workspace: Rc<ProjectWorkspace>,
    host: Host,
    state: RefCell<State>,
}

impl SaveChecks {
    pub(crate) fn new(workspace: Rc<ProjectWorkspace>, host: Host) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            workspace,
            host,
            state: RefCell::default(),
        })
    }

    /// Discards requests and results whose settings or open project changed, and checks the
    /// projects whose checks came on.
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
        state.published.retain(|root, settings| {
            let same = Settings::at(&self.workspace, root).as_ref() == Some(settings);
            if !same {
                self.workspace.invalidate_save_check(root);
            }
            same
        });
        drop(state);
        self.check_switched_on(cx.shell);
    }

    /// Checks each project that has opened with its checks on, or whose checks the user has
    /// switched on or given another tool. Waits until all projects of the last session are
    /// open, to begin with the one of the file in front.
    fn check_switched_on(&self, shell: &mut Shell) {
        if self.workspace.is_restoring() {
            return;
        }
        let tools: BTreeMap<_, _> = (self.workspace.open_projects().into_iter())
            .filter_map(|open| {
                let tool = Policy::at(&self.workspace, &open.root).check.tool()?;
                Some((open.root, tool))
            })
            .collect();
        let before = std::mem::replace(&mut self.state.borrow_mut().tools, tools.clone());
        for (root, tool) in tools {
            if before.get(&root) != Some(&tool)
                && let Some(project) = self.workspace.project_for_package("cargo", &root)
            {
                self.request(project, shell);
            }
        }
        self.start_next(shell);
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
        let check = CheckProject {
            tool: settings.tool,
            toolchain: self.toolchain(root),
            build: settings.build.clone(),
            project: Arc::clone(&project),
        };
        let work = self.host.start(check, |told, cx| {
            if let Some(checks) = cx.services.get::<Self>() {
                checks.hear(told, cx.shell);
            }
        });
        self.state.borrow_mut().running = Some(Check {
            request,
            verification,
            superseded: false,
            work,
        });
    }

    /// Takes up what the running check tells.
    fn hear(&self, told: Told<Said, Result<Checked, String>>, shell: &mut Shell) {
        let running = (self.state.borrow().running.as_ref())
            .filter(|check| !check.superseded)
            .map(|check| (check.verification, check.request.settings.tool));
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
            Told::Ended(checked) => self.finished(checked, shell),
        }
    }

    /// Takes up the result of the running check, and starts the next one that waits.
    fn finished(&self, checked: Result<Checked, String>, shell: &mut Shell) {
        let check = self.state.borrow_mut().running.take();
        let Some(check) = check else {
            return;
        };
        match checked {
            _ if check.superseded => self.workspace.discard_verification(check.verification),
            Ok(checked) => self.complete_or_wait(check, checked, shell),
            Err(reason) => self.failed(&check, reason, shell),
        }
        self.start_next(shell);
    }

    /// Starts a check that waits, unless one is running. The project of the file in front
    /// goes first, or else the active one.
    fn start_next(&self, shell: &Shell) {
        let front = (shell.active_document())
            .and_then(Document::backing_file)
            .and_then(|file| self.workspace.root_of(file));
        self.start_waiting(front);
    }

    /// Does the same with the project at `front` as the one of the file in front.
    fn start_waiting(&self, front: Option<PathBuf>) {
        let front = front.or_else(|| Some(self.workspace.project()?.root.clone()));
        {
            let state = &mut *self.state.borrow_mut();
            if let Some(linting) = &mut state.linting {
                if !linting.is_put_off && !state.pending.is_empty() {
                    linting.is_put_off = true;
                    let _ = linting.work.send(Stop);
                }
                return;
            }
        }
        while self.state.borrow().running.is_none() {
            let next = {
                let pending = &mut self.state.borrow_mut().pending;
                (front.as_ref().and_then(|root| pending.remove(root)))
                    .or_else(|| Some(pending.pop_first()?.1))
            };
            let Some(request) = next else {
                return self.lint_next();
            };
            if request.still_enabled(&self.workspace) {
                self.start(request);
            }
        }
    }

    /// Has Clippy look at the next package that a module wants to know about.
    fn lint_next(&self) {
        let next = self.state.borrow_mut().lints.pop_front();
        let Some(lint) = next else { return };
        let root = &lint.project.root;
        let work = LintPackage {
            unit: lint.unit.clone(),
            toolchain: self.toolchain(root),
            build: self.workspace.build_configuration_for_root(root),
            file: lint.file.clone().into(),
            project: Arc::clone(&lint.project),
        };
        let checks = self.this.clone();
        let work = lint.host.start(work, move |told, cx| {
            if let (Told::Ended(linted), Some(checks)) = (told, checks.upgrade()) {
                checks.linted(linted, cx);
            }
        });
        self.state.borrow_mut().linting = Some(Linting {
            lint,
            is_put_off: false,
            work,
        });
    }

    /// Hands on what Clippy has found, and starts what comes next.
    fn linted(&self, linted: Linted, cx: &mut CommandContext<'_>) {
        let linting = self.state.borrow_mut().linting.take();
        let Some(Linting {
            lint, is_put_off, ..
        }) = linting
        else {
            return;
        };
        if is_put_off {
            self.state.borrow_mut().lints.push_front(lint);
        } else {
            (lint.then)(linted, cx);
        }
        self.start_next(cx.shell);
    }

    fn toolchain(&self, root: &Path) -> Option<Toolchain> {
        (self.workspace)
            .with_project_facts(root, Toolchain::from_facts)
            .flatten()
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

    /// Checks the saved sources of a project, after a save or an explicit retry.
    pub(crate) fn check_saved(&self, project: Arc<Project>, shell: &mut Shell) {
        self.request(project, shell);
        self.start_next(shell);
    }

    /// Has a project checked as soon as its turn comes. An older check of it does not count
    /// any more.
    fn request(&self, project: Arc<Project>, shell: &mut Shell) {
        let Some(settings) = Settings::at(&self.workspace, &project.root) else {
            return;
        };
        let mut state = self.state.borrow_mut();
        let root = project.root.clone();
        if let Some((check, _)) = state.awaiting_ownership.remove(&root) {
            self.workspace.discard_verification(check.verification);
        }
        if let Some(running) = &state.running
            && running.is_of(&root)
        {
            self.workspace.discard_verification(running.verification);
            state.cancel_running(shell);
        }
        state.pending.insert(root, Request { project, settings });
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

/// The package that `file` belongs to.
fn unit_of<'a>(project: &'a Project, file: &Path) -> Result<&'a Unit, String> {
    let folder = |unit: &'a Unit| unit.manifest.parent().filter(|it| file.starts_with(it));
    (project.units.iter())
        .filter(|_| project.provider == "cargo")
        .filter_map(|unit| Some((folder(unit)?.components().count(), unit)))
        .max_by_key(|(depth, _)| *depth)
        .map(|(_, unit)| unit)
        .ok_or_else(|| format!("the file is in no Cargo package of {}.", project.name))
}

impl Lints for SaveChecks {
    /// Clippy runs build scripts and macros, as the other checks do.
    fn check(&self, project: &Project, file: &Path) -> Result<(), String> {
        let Project { name, root, .. } = project;
        let unit = unit_of(project, file)?;
        let policy = Policy::at(&self.workspace, root);
        let runs_code = policy.build_scripts && policy.proc_macros;
        if !runs_code && policy.check == Checks::Off {
            return Err(format!(
                "Clippy would run code of {name}, and that is not allowed. Choose “Allow Project \
                 to Run Its Code”."
            ));
        }
        let build = self.workspace.build_configuration_for_root(root);
        plan_lints(project, unit, self.toolchain(root).as_ref(), build.as_ref()).map(drop)
    }

    fn look(
        &self,
        project: Arc<Project>,
        file: PathBuf,
        asking: &Host,
        then: LintEnd,
    ) -> Result<(), String> {
        let lint = Lint {
            unit: unit_of(&project, &file)?.clone(),
            project,
            file,
            host: asking.clone(),
            then,
        };
        self.state.borrow_mut().lints.push_back(lint);
        self.start_waiting(None);
        Ok(())
    }
}
