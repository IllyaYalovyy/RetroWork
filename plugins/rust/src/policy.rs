//! Machine-local permission to run project code, and the project settings dialog.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_cargo::CheckTool;
use retrowork_language_server::{COMMAND_RESTART_SERVER, LanguageServers};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    MenuId, Shell, StatusAction, StatusLabel, TreeModel, TreeNode, ViewContent, ViewEvent, ViewId,
    ViewLocation, ViewProvider,
};
use retrowork_projects::{MENU_RUN, ProjectWorkspace};
use serde::{Deserialize, Serialize};

use crate::save_checks::SaveChecks;

pub(crate) const COMMAND_POLICY: &str = "rust.project-policy";
pub(crate) const VIEW_POLICY: &str = "rust.project-policy";
const ENABLE_CHECKS: &str = "rust.enable-checks-on-save";
pub(crate) const RETRY_CHECK: &str = "rust.retry-save-check";

/// The settings only affect this Cargo workspace on this machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Policy {
    pub(crate) build_scripts: bool,
    pub(crate) proc_macros: bool,
    pub(crate) check: Check,
}

impl Policy {
    pub(crate) fn at(workspace: &ProjectWorkspace, root: &Path) -> Self {
        let mut policy: Self = workspace
            .local_setting(root, COMMAND_POLICY)
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        policy.proc_macros &= policy.build_scripts;
        policy
    }

    fn grants(self, other: Self) -> bool {
        self.build_scripts && !other.build_scripts
            || self.proc_macros && !other.proc_macros
            || self.check != Check::Off && self.check != other.check
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Check {
    #[default]
    Off,
    Cargo,
    Clippy,
}

impl Check {
    pub(crate) fn tool(self) -> Option<CheckTool> {
        match self {
            Self::Off => None,
            Self::Cargo => Some(CheckTool::Check),
            Self::Clippy => Some(CheckTool::Clippy),
        }
    }
}

/// A proposal belongs to the project and effective values that the user saw.
struct Proposal {
    root: PathBuf,
    before: Policy,
    after: Policy,
}

struct PolicyView {
    workspace: Rc<ProjectWorkspace>,
    selected: RefCell<Option<String>>,
    confirmation: RefCell<Option<Proposal>>,
}

fn leaf(id: &str, label: impl Into<String>) -> TreeNode {
    TreeNode {
        status: None,
        kind: None,
        id: id.into(),
        label: label.into(),
        children: Vec::new(),
        is_folder: false,
        expanded: false,
    }
}

fn toggle(on: bool) -> &'static str {
    if on { "On" } else { "Off" }
}

impl PolicyView {
    fn apply(
        &self,
        root: &Path,
        before: Policy,
        policy: Policy,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let value = serde_json::to_string(&policy)
            .map_err(|error| CommandError::failed(error.to_string()))?;
        self.workspace
            .set_local_setting(root, COMMAND_POLICY, value, cx)?;
        // Analysis changes already restart through the configuration observer.
        if before.check != policy.check
            && before.build_scripts == policy.build_scripts
            && before.proc_macros == policy.proc_macros
            && cx.services.get::<LanguageServers>().is_some_and(|servers| {
                servers
                    .servers()
                    .iter()
                    .any(|server| server.is("rust-analyzer", root))
            })
        {
            cx.shell.run_command(
                CommandId::literal(COMMAND_RESTART_SERVER),
                Some(serde_json::json!({ "root": root, "name": "rust-analyzer" })),
            );
        }
        if before.check != policy.check
            && policy.check != Check::Off
            && let Some(project) = self
                .workspace
                .project()
                .filter(|project| project.root == root)
            && let Some(checks) = cx.services.get::<SaveChecks>()
        {
            checks.check_saved(project, cx.shell);
        }
        cx.shell
            .trace_mut()
            .record("rust.policy.changed", format!("{policy:?}"));
        cx.shell.set_status("Rust project settings updated");
        Ok(())
    }

    fn activate(&self, id: &str, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let Some(project) = self
            .workspace
            .project()
            .filter(|project| project.provider == "cargo")
        else {
            return Ok(());
        };
        let root = &project.root;
        let before = Policy::at(&self.workspace, root);
        if id == "cancel" {
            self.confirmation.take();
            return Ok(());
        }
        if id == "enable" {
            if let Some(proposal) = self.confirmation.take()
                && proposal.root == *root
                && proposal.before == before
            {
                self.apply(root, before, proposal.after, cx)?;
            }
            return Ok(());
        }
        if self.confirmation.borrow().is_some() {
            return Ok(());
        }
        let mut after = before;
        match id {
            "build-scripts" => {
                after.build_scripts = !before.build_scripts;
                after.proc_macros &= after.build_scripts;
            }
            "proc-macros" => {
                after.proc_macros = !before.proc_macros;
                after.build_scripts |= after.proc_macros;
            }
            "check-off" => after.check = Check::Off,
            "check-cargo" => after.check = Check::Cargo,
            "check-clippy" => after.check = Check::Clippy,
            _ => return Ok(()),
        }
        if after.grants(before) {
            *self.confirmation.borrow_mut() = Some(Proposal {
                root: root.clone(),
                before,
                after,
            });
            cx.shell.trace_mut().record("rust.policy.prompt", id);
        } else if after != before {
            self.apply(root, before, after, cx)?;
        }
        Ok(())
    }
}

impl ViewProvider for PolicyView {
    fn content(&self, _shell: &Shell) -> ViewContent {
        let mut tree = TreeModel {
            empty_hint: "Open a Cargo project to set its Rust policy.".into(),
            selected: self.selected.borrow().clone(),
            ..TreeModel::default()
        };
        if let Some(project) = self
            .workspace
            .project()
            .filter(|project| project.provider == "cargo")
        {
            let policy = Policy::at(&self.workspace, &project.root);
            let check_choice = |id, label, check| {
                let mark = if policy.check == check { "(x)" } else { "( )" };
                leaf(id, format!("{mark} Check on save · {label}"))
            };
            tree.roots.extend([
                leaf(
                    "project",
                    format!("{} · Settings on this machine", project.name),
                ),
                leaf(
                    "build-scripts",
                    format!("Build scripts · {}", toggle(policy.build_scripts)),
                ),
                leaf(
                    "proc-macros",
                    format!("Procedural macros · {}", toggle(policy.proc_macros)),
                ),
                check_choice("check-off", "Off", Check::Off),
                check_choice("check-cargo", "cargo check", Check::Cargo),
                check_choice("check-clippy", "cargo clippy", Check::Clippy),
            ]);
            if !policy.build_scripts || !policy.proc_macros {
                tree.roots.push(leaf(
                    "generated",
                    "Analysis of disabled generated code is incomplete.",
                ));
            }
            if let Some(proposal) = self.confirmation.borrow().as_ref()
                && proposal.root == project.root
                && proposal.before == policy
            {
                let warning = if proposal.after.check != policy.check {
                    "Checking on save will run project code, including scripts and macros."
                } else if proposal.after.proc_macros {
                    "Procedural macros require build scripts. Both will run project code."
                } else {
                    "Build scripts will run project code during Rust analysis."
                };
                tree.roots.extend([
                    leaf("warning", warning),
                    leaf("enable", "Enable"),
                    leaf("cancel", "Cancel"),
                ]);
            }
        }
        ViewContent::Tree(tree)
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::TreeSelect(id) => *self.selected.borrow_mut() = Some(id),
            ViewEvent::TreeActivate(id) => {
                *self.selected.borrow_mut() = Some(id.clone());
                self.activate(&id, cx)?;
            }
            _ => {}
        }
        Ok(())
    }
}

pub(crate) fn contribute(
    cx: &mut ActivationContext<'_>,
    workspace: &Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    let view = Rc::new(PolicyView {
        workspace: Rc::clone(workspace),
        selected: RefCell::default(),
        confirmation: RefCell::default(),
    });
    cx.view(
        ViewId::literal(VIEW_POLICY),
        "Rust Project Settings",
        ViewLocation::Dialog,
        0,
        view.clone(),
    )?;
    let command = CommandId::literal(COMMAND_POLICY);
    let policy_view = Rc::clone(&view);
    let enable = CommandId::literal(ENABLE_CHECKS);
    cx.command(enable.clone(), "Enable checks on save", move |cx| {
        policy_view.confirmation.take();
        policy_view.selected.take();
        policy_view.activate("check-cargo", cx)?;
        cx.shell.show_view(ViewId::literal(VIEW_POLICY));
        Ok(())
    })?;
    let projects = Rc::clone(workspace);
    cx.status_indicator(
        Some("status.enable-checks"),
        Some(StatusAction::Command(enable)),
        move |_| {
            let project = projects
                .project()
                .filter(|project| project.provider == "cargo")?;
            (Policy::at(&projects, &project.root).check == Check::Off).then(|| {
                let mut label = StatusLabel::new("Enable checks");
                label.detail = Some(
                    "Saved files are not checked with Cargo. Click to choose checks on save."
                        .into(),
                );
                label
            })
        },
    );
    let projects = Rc::clone(workspace);
    cx.command(
        CommandId::literal(RETRY_CHECK),
        "Retry Save Check",
        move |cx| {
            let root: PathBuf = serde_json::from_value(
                cx.args
                    .and_then(|args| args.get("root"))
                    .cloned()
                    .unwrap_or_default(),
            )
            .map_err(|error| CommandError::InvalidArguments(error.to_string()))?;
            let project = projects
                .project()
                .filter(|project| project.root == root)
                .ok_or_else(|| CommandError::failed("the active project changed"))?;
            if Policy::at(&projects, &root).check == Check::Off {
                return Err(CommandError::failed("checks on save are disabled"));
            }
            let checks = cx
                .services
                .get::<SaveChecks>()
                .ok_or_else(|| CommandError::failed("save checks are unavailable"))?;
            checks.check_saved(project, cx.shell);
            Ok(())
        },
    )?;
    cx.register_command(
        CommandDefinition::new(command.clone(), "Rust Project Settings…", move |cx| {
            view.confirmation.take();
            view.selected.take();
            cx.shell.show_view(ViewId::literal(VIEW_POLICY));
            Ok(())
        })
        .available_when(|_, services, _| {
            let project = services
                .get::<ProjectWorkspace>()
                .and_then(|workspace| workspace.project());
            match project {
                Some(project) if project.provider == "cargo" => Ok(()),
                _ => Err("open a Cargo project first".into()),
            }
        }),
    )?;
    cx.menu_item(
        MenuId::literal(MENU_RUN),
        "rust-project-settings",
        "Rust Project Settings…",
        command,
        None,
        39,
    )
}
