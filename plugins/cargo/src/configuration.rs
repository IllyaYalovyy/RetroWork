//! The Cargo view: the target, profile, features and arguments that Build,
//! Run and Test use in the active Cargo project.
//!
//! Choices are stored as the actions' options in the project workspace, in
//! the form their commands accept as arguments, so the toolbar, menu and
//! shortcuts all use them. An item is chosen by double-clicking it;
//! arguments and a custom profile name are typed into the field above the
//! list after selecting their item. The view also shows the command each action
//! would run, or why it cannot.

use std::{cell::RefCell, collections::BTreeSet, rc::Rc, sync::Arc};

use retrowork_platform::{
    CommandContext, CommandError, InputModel, Shell, TreeModel, TreeNode, ViewContent, ViewEvent,
    ViewProvider,
};
use retrowork_projects::{ActionId, Project, ProjectProvider, ProjectWorkspace, Scope, TargetKind};

use crate::{CargoOptions, CargoProvider};

/// Id of the Cargo view in the left dock.
pub const VIEW_CONFIGURATION: &str = "cargo.configuration";

/// What Build, Run and Test share, and the arguments of Run and Test.
#[derive(Clone, Debug, Default, PartialEq)]
struct Settings {
    /// Profile, workspace and features; never arguments.
    shared: CargoOptions,
    program_arguments: Vec<String>,
    test_arguments: Vec<String>,
}

impl Settings {
    /// Reads the settings back from the stored options; options this view
    /// cannot read count as unset.
    fn read(workspace: &ProjectWorkspace) -> Self {
        let options = |action: ActionId| {
            CargoOptions::parse(&workspace.configuration(&action), &action).unwrap_or_default()
        };
        let mut shared = options(ActionId::TEST);
        let test_arguments = std::mem::take(&mut shared.arguments);
        Self {
            shared,
            program_arguments: options(ActionId::RUN).arguments,
            test_arguments,
        }
    }

    /// Checks the options of Build, Run and Test and stores them.
    fn write(&self, workspace: &ProjectWorkspace) -> Result<(), String> {
        let run = CargoOptions {
            workspace: false,
            arguments: self.program_arguments.clone(),
            ..self.shared.clone()
        };
        let test = CargoOptions {
            arguments: self.test_arguments.clone(),
            ..self.shared.clone()
        };
        let actions = [
            (ActionId::BUILD, self.shared.clone()),
            (ActionId::RUN, run),
            (ActionId::TEST, test),
        ];
        let mut checked = Vec::new();
        for (action, options) in actions {
            let value = serde_json::to_value(options).map_err(|error| error.to_string())?;
            CargoOptions::parse(&value, &action)?;
            checked.push((action, value));
        }
        for (action, value) in checked {
            workspace.configure(action, value)?;
        }
        Ok(())
    }
}

/// Escapes a unit id so it cannot contain the `:` that ends it in an item id.
fn key(unit: &str) -> String {
    unit.replace('%', "%25").replace(':', "%3A")
}

fn leaf(id: String, label: String) -> TreeNode {
    TreeNode {
        id,
        label,
        children: Vec::new(),
        is_folder: false,
        expanded: false,
    }
}

fn choice(id: String, chosen: bool, label: &str) -> TreeNode {
    leaf(
        id,
        format!("{} {label}", if chosen { "(x)" } else { "( )" }),
    )
}

fn arguments_text(arguments: &[String]) -> String {
    if arguments.is_empty() {
        return "(none)".into();
    }
    shlex::try_join(arguments.iter().map(String::as_str)).unwrap_or_else(|_| arguments.join(" "))
}

/// Shows and changes the Cargo settings of the active project.
pub(crate) struct ConfigurationView {
    workspace: Rc<ProjectWorkspace>,
    /// The selected item, which typed text applies to.
    selected: RefCell<Option<String>>,
    collapsed: RefCell<BTreeSet<String>>,
}

impl ConfigurationView {
    pub(crate) fn new(workspace: Rc<ProjectWorkspace>) -> Self {
        Self {
            workspace,
            selected: RefCell::default(),
            collapsed: RefCell::default(),
        }
    }

    fn project(&self) -> Option<Arc<Project>> {
        self.workspace
            .project()
            .filter(|project| project.provider == CargoProvider.id())
    }

    fn folder(&self, id: &str, label: &str, children: Vec<TreeNode>) -> TreeNode {
        TreeNode {
            id: id.into(),
            label: label.into(),
            children,
            is_folder: true,
            expanded: !self.collapsed.borrow().contains(id),
        }
    }

    fn targets(project: &Project, scope: &Scope, workspace: bool) -> Vec<TreeNode> {
        let mut items = vec![
            choice(
                "scope:project".into(),
                *scope == Scope::Project && !workspace,
                "Whole project (default members)",
            ),
            choice(
                "scope:workspace".into(),
                *scope == Scope::Project && workspace,
                "All workspace members (--workspace)",
            ),
        ];
        for unit in &project.units {
            items.push(choice(
                format!("scope:unit:{}", key(&unit.id)),
                *scope == Scope::Unit(unit.id.clone()),
                &format!("package {}", unit.name),
            ));
            let selectable = unit.targets.iter().filter(|target| {
                !matches!(target.kind, TargetKind::BuildScript | TargetKind::Other(_))
            });
            for target in selectable {
                let chosen = *scope
                    == Scope::Target {
                        unit: unit.id.clone(),
                        target: target.id.clone(),
                    };
                items.push(choice(
                    format!("scope:target:{}:{}", key(&unit.id), target.id),
                    chosen,
                    &format!("{}: {} {}", unit.name, target.kind.label(), target.name),
                ));
            }
        }
        items
    }

    fn profiles(options: &CargoOptions) -> Vec<TreeNode> {
        let custom = match &options.profile {
            Some(name) => format!("custom: {name}"),
            None => "custom: type its name above".into(),
        };
        vec![
            choice(
                "profile:dev".into(),
                !options.release && options.profile.is_none(),
                "dev (debug build)",
            ),
            choice(
                "profile:release".into(),
                options.release,
                "release (--release)",
            ),
            choice("profile:custom".into(), options.profile.is_some(), &custom),
        ]
    }

    /// Features of the packages in scope, as `package/feature`, and every
    /// chosen feature, so a choice made for another scope can be undone.
    fn features(project: &Project, scope: &Scope, chosen: &[String]) -> Vec<TreeNode> {
        let in_scope = |unit: &str| match scope {
            Scope::Project => true,
            Scope::Unit(selected) | Scope::Target { unit: selected, .. } => selected == unit,
        };
        let mut names: BTreeSet<String> = (project.units.iter())
            .filter(|unit| in_scope(&unit.id))
            .flat_map(|unit| {
                (unit.features.iter()).map(move |feature| format!("{}/{feature}", unit.name))
            })
            .collect();
        names.extend(chosen.iter().cloned());
        if names.is_empty() {
            return vec![leaf(
                "features:none".into(),
                "The selected packages declare no optional features".into(),
            )];
        }
        (names.into_iter())
            .map(|name| {
                let mark = if chosen.contains(&name) { "[x]" } else { "[ ]" };
                leaf(format!("feature:{name}"), format!("{mark} {name}"))
            })
            .collect()
    }

    fn items(&self, project: &Project) -> Vec<TreeNode> {
        let settings = Settings::read(&self.workspace);
        let scope = self.workspace.scope();
        let arguments = vec![
            leaf(
                "arguments:run".into(),
                format!(
                    "Program arguments (Run): {}",
                    arguments_text(&settings.program_arguments)
                ),
            ),
            leaf(
                "arguments:test".into(),
                format!(
                    "Test arguments (Test): {}",
                    arguments_text(&settings.test_arguments)
                ),
            ),
        ];
        let commands = [
            (ActionId::BUILD, "Build"),
            (ActionId::RUN, "Run"),
            (ActionId::TEST, "Test"),
        ]
        .into_iter()
        .map(|(action, title)| {
            let options = self.workspace.configuration(&action);
            let command = match CargoProvider.plan(project, &action, &scope, &options) {
                Ok(spec) => spec.command_line(),
                Err(reason) => format!("not available: {reason}"),
            };
            leaf(
                format!("command:{}", action.as_str()),
                format!("{title}: {command}"),
            )
        })
        .collect();
        vec![
            self.folder(
                "target",
                "Target",
                Self::targets(project, &scope, settings.shared.workspace),
            ),
            self.folder("profile", "Profile", Self::profiles(&settings.shared)),
            self.folder(
                "features",
                "Features",
                Self::features(project, &scope, &settings.shared.features),
            ),
            self.folder("arguments", "Arguments", arguments),
            self.folder("commands", "Commands", commands),
        ]
    }

    /// The scope an item id names, and whether it is the whole workspace.
    fn scope(project: &Project, item: &str) -> Result<(Scope, bool), String> {
        let missing = || "the chosen package or target no longer exists".to_owned();
        match item {
            "project" => return Ok((Scope::Project, false)),
            "workspace" => return Ok((Scope::Project, true)),
            _ => {}
        }
        if let Some(unit_key) = item.strip_prefix("unit:") {
            let unit = (project.units.iter())
                .find(|unit| key(&unit.id) == unit_key)
                .ok_or_else(missing)?;
            return Ok((Scope::Unit(unit.id.clone()), false));
        }
        let (unit_key, target) = item
            .strip_prefix("target:")
            .and_then(|rest| rest.split_once(':'))
            .ok_or_else(missing)?;
        let unit = (project.units.iter())
            .find(|unit| key(&unit.id) == unit_key)
            .ok_or_else(missing)?;
        Ok((
            Scope::Target {
                unit: unit.id.clone(),
                target: target.to_owned(),
            },
            false,
        ))
    }

    /// Applies the item `node`. Returns what changed, or `None` for items
    /// that are not choices.
    fn choose(&self, node: &str) -> Result<Option<String>, String> {
        let project = self.project().ok_or("no Cargo project is open")?;
        let mut settings = Settings::read(&self.workspace);
        let options = &mut settings.shared;
        let change = if let Some(item) = node.strip_prefix("scope:") {
            let (scope, workspace) = Self::scope(&project, item)?;
            let target = match &scope {
                Scope::Project if workspace => "all workspace members".to_owned(),
                Scope::Project => "whole project".to_owned(),
                Scope::Unit(unit) => format!("package {unit}"),
                Scope::Target { unit, target } => format!("{unit} {target}"),
            };
            self.workspace.set_scope(scope)?;
            options.workspace = workspace;
            format!("target {target}")
        } else if let Some(profile) = node.strip_prefix("profile:") {
            match profile {
                "dev" => (options.release, options.profile) = (false, None),
                "release" => (options.release, options.profile) = (true, None),
                _ if options.profile.is_some() => return Ok(None),
                _ => return Err("type the profile name in the field above and press Enter".into()),
            }
            format!("profile {profile}")
        } else if let Some(feature) = node.strip_prefix("feature:") {
            if let Some(index) = options.features.iter().position(|name| name == feature) {
                options.features.remove(index);
                format!("feature {feature} off")
            } else {
                let declared = feature.split_once('/').is_some_and(|(package, name)| {
                    (project.units.iter()).any(|unit| {
                        unit.name == package && unit.features.iter().any(|item| item == name)
                    })
                });
                if !declared {
                    return Err(format!("the project declares no feature {feature}"));
                }
                options.features.push(feature.to_owned());
                options.features.sort();
                format!("feature {feature} on")
            }
        } else if node.starts_with("arguments:") {
            return Err("type the arguments in the field above and press Enter".into());
        } else {
            return Ok(None);
        };
        settings.write(&self.workspace)?;
        Ok(Some(change))
    }

    /// Applies typed text to the selected item: arguments, split like a
    /// shell does, or a custom profile name.
    fn type_in(&self, text: &str) -> Result<String, String> {
        self.project().ok_or("no Cargo project is open")?;
        let mut settings = Settings::read(&self.workspace);
        let split = || shlex::split(text).ok_or("the arguments have an unclosed quote");
        let change = match self.selected.borrow().as_deref() {
            Some("arguments:run") => {
                settings.program_arguments = split()?;
                format!(
                    "program arguments {}",
                    arguments_text(&settings.program_arguments)
                )
            }
            Some("arguments:test") => {
                settings.test_arguments = split()?;
                format!(
                    "test arguments {}",
                    arguments_text(&settings.test_arguments)
                )
            }
            Some("profile:custom") => {
                let name = text.trim();
                settings.shared.release = false;
                settings.shared.profile = (!name.is_empty()).then(|| name.to_owned());
                format!("profile {}", if name.is_empty() { "dev" } else { name })
            }
            _ => {
                return Err(
                    "select Program arguments, Test arguments or the custom profile, then type"
                        .into(),
                );
            }
        };
        settings.write(&self.workspace)?;
        Ok(change)
    }
}

impl ViewProvider for ConfigurationView {
    fn content(&self, _shell: &Shell) -> ViewContent {
        let project = self.project();
        ViewContent::Tree(TreeModel {
            roots: project
                .as_deref()
                .map(|project| self.items(project))
                .unwrap_or_default(),
            selected: self.selected.borrow().clone(),
            empty_hint: "Open a Cargo project to choose what Build, Run and Test use.".into(),
            // The workbench creates fields only for views that declare one at
            // start, before any project is open.
            input: Some(InputModel {
                initial_text: String::new(),
                placeholder:
                    "Select Program arguments, Test arguments or Custom profile, type, press Enter"
                        .into(),
            }),
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let change = match event {
            ViewEvent::TreeSelect(node) => {
                *self.selected.borrow_mut() = Some(node);
                None
            }
            ViewEvent::TreeToggle(node) => {
                let mut collapsed = self.collapsed.borrow_mut();
                if !collapsed.remove(&node) {
                    collapsed.insert(node.clone());
                }
                *self.selected.borrow_mut() = Some(node);
                None
            }
            ViewEvent::TreeActivate(node) => {
                *self.selected.borrow_mut() = Some(node.clone());
                self.choose(&node).map_err(CommandError::Failed)?
            }
            ViewEvent::InputSubmitted(text) => {
                Some(self.type_in(&text).map_err(CommandError::Failed)?)
            }
            _ => None,
        };
        if let Some(change) = change {
            cx.shell.trace_mut().record("cargo.configured", &change);
            cx.shell.set_status(format!("Cargo: {change}"));
        }
        Ok(())
    }
}
