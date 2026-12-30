//! Dependency commands and their package-scoped input dialog.

use crate::{CARGO, Toolchain, without_install};
use retrowork_host::{task::ProcessSpec, work::Never};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    InputAction, InputModel, MenuContext, Shell, TextLine, Tone, ViewContent, ViewEvent, ViewId,
    ViewLocation, ViewProvider, host::Running,
};
use retrowork_projects::{ActionDefinition, DependencyPackage, ProjectWorkspace, Unit, VIEW_TREE};
use std::{cell::RefCell, rc::Rc};

const VIEW: &str = "cargo.dependencies";
static ADD: ActionDefinition = ActionDefinition {
    id: "cargo.add-dependency",
    title: "Add Dependency",
};
static REMOVE: ActionDefinition = ActionDefinition {
    id: "cargo.remove-dependency",
    title: "Remove Dependency",
};
static UPDATE: ActionDefinition = ActionDefinition {
    id: "cargo.update-dependencies",
    title: "Update Dependencies",
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Add,
    Remove,
    Update,
}

impl Operation {
    fn definition(self) -> &'static ActionDefinition {
        match self {
            Self::Add => &ADD,
            Self::Remove => &REMOVE,
            Self::Update => &UPDATE,
        }
    }

    /// Names the selected manifest explicitly and lets Cargo read its own configuration.
    fn plan(
        self,
        unit: &Unit,
        arguments: &[String],
        facts: &serde_json::Value,
    ) -> Result<ProcessSpec, String> {
        let manifest = &unit.manifest;
        let directory = manifest.parent().ok_or("Cargo manifest has no directory")?;
        let name = manifest
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("Cargo manifest has no UTF-8 file name")?;
        let mut spec = ProcessSpec::new(CARGO, directory).args([
            match self {
                Self::Add => "add",
                Self::Remove => "remove",
                Self::Update => "update",
            },
            "--color",
            "never",
            "--manifest-path",
            name,
        ]);
        spec.args.extend(arguments.iter().cloned());
        match Toolchain::from_facts(facts) {
            Some(toolchain) => toolchain.pin(spec),
            None => Ok(without_install(spec)),
        }
    }
}

#[derive(Clone)]
struct Form {
    package: DependencyPackage,
    operation: Operation,
    dependency: Option<String>,
    revision: u64,
    error: Option<String>,
    /// Leads to the question whether the command may run.
    asking: Option<Rc<Running<Never>>>,
}

#[derive(Default)]
struct Dialog(Rc<RefCell<Option<Form>>>);

pub(super) fn contribute(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let dialog = Rc::new(Dialog::default());
    cx.view(
        ViewId::literal(VIEW),
        "Cargo Dependencies",
        ViewLocation::Dialog,
        0,
        dialog.clone(),
    )?;
    for (order, operation) in [
        (450, Operation::Add),
        (451, Operation::Remove),
        (452, Operation::Update),
    ] {
        let definition = operation.definition();
        let command = CommandId::literal(definition.id);
        let dialog = dialog.clone();
        cx.register_command(
            CommandDefinition::new(command.clone(), definition.title, move |cx| {
                let projects = cx
                    .services
                    .get::<ProjectWorkspace>()
                    .expect("Projects service");
                let package = projects
                    .selected_dependency_package("cargo")
                    .map_err(CommandError::failed)?;
                let revision = dialog
                    .0
                    .borrow()
                    .as_ref()
                    .map_or(1, |form| form.revision + 1);
                *dialog.0.borrow_mut() = Some(Form {
                    package,
                    operation,
                    dependency: None,
                    revision,
                    error: None,
                    asking: None,
                });
                cx.shell.show_view(ViewId::literal(VIEW));
                Ok(())
            })
            .available_when(|_, services, _| {
                let projects = services
                    .get::<ProjectWorkspace>()
                    .ok_or("Project service unavailable")?;
                projects.selected_dependency_package("cargo").map(drop)
            }),
        )?;
        cx.context_menu_item(
            MenuContext::TreeNode(ViewId::literal(VIEW_TREE)),
            definition.id.strip_prefix("cargo.").expect("Cargo command"),
            &format!("{}…", definition.title),
            command,
            None,
            order,
        )?;
    }
    Ok(())
}

const KINDS: &[(&str, &str)] = &[("normal", "Normal"), ("dev", "Dev"), ("build", "Build")];
const CONTINUE: &[(&str, &str)] = &[("continue", "Continue")];
const PREVIEW: &[(&str, &str)] = &[("preview", "Preview")];

impl ViewProvider for Dialog {
    fn content(&self, _: &Shell) -> ViewContent {
        let state = self.0.borrow();
        let Some(form) = state.as_ref() else {
            return ViewContent::Text(Default::default());
        };
        let (hint, placeholder, actions) = match (form.operation, &form.dependency) {
            (Operation::Add, None) => (
                "Enter a crate name. Append @version to choose a version requirement.",
                "Crate name[@version]",
                CONTINUE,
            ),
            (Operation::Add, Some(_)) => (
                "Enter features separated by commas or spaces, or leave blank. Choose a dependency kind to preview.",
                "Features (optional)",
                KINDS,
            ),
            (Operation::Remove, _) => (
                "Enter the name as declared in Cargo.toml and choose its dependency kind.",
                "Dependency name",
                KINDS,
            ),
            (Operation::Update, _) => (
                "Enter a Cargo package specification, or leave blank to update the whole workspace lockfile.",
                "Package specification (optional)",
                PREVIEW,
            ),
        };
        let heading = form.dependency.as_ref().map_or_else(
            || form.operation.definition().title.into(),
            |dependency| format!("Add {dependency}"),
        );
        let heading = format!("{heading} · {}", form.package.name());
        let error = (form.error.iter()).map(|error| TextLine::new(error, Tone::Error));
        let lines = [heading.as_str(), hint]
            .map(|text| TextLine::new(text, Tone::Normal))
            .into_iter()
            .chain(error)
            .collect();
        ViewContent::InputForm(
            lines,
            InputModel {
                revision: form.revision,
                placeholder: placeholder.into(),
                actions: actions
                    .iter()
                    .map(|&(id, label)| InputAction {
                        id,
                        label: label.into(),
                        enabled: true,
                    })
                    .collect(),
                ..InputModel::default()
            },
        )
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let mut form = self
            .0
            .borrow()
            .clone()
            .ok_or_else(|| CommandError::failed("Open a dependency action from Projects"))?;
        let (button, text) = match event {
            ViewEvent::InputAction { action, text } => (action, text),
            ViewEvent::InputSubmitted(text) => (String::new(), text),
            ViewEvent::InputEdited(_) => {
                if let Some(form) = self.0.borrow_mut().as_mut() {
                    form.error = None;
                }
                return Ok(());
            }
            _ => return Ok(()),
        };
        let text = text.trim();
        if form.operation == Operation::Add && form.dependency.is_none() {
            let (name, version) = text
                .split_once('@')
                .map_or((text, None), |(name, version)| (name, Some(version)));
            check_name(name)?;
            if version.is_some_and(|version| version.trim().is_empty()) {
                return Err(CommandError::failed(
                    "Enter a version after @ or remove the @",
                ));
            }
            form.dependency = Some(text.into());
            form.revision += 1;
            *self.0.borrow_mut() = Some(form);
            return Ok(());
        }

        let mut arguments = Vec::new();
        if form.operation != Operation::Update {
            match button.as_str() {
                "dev" => arguments.push("--dev".into()),
                "build" => arguments.push("--build".into()),
                _ => {}
            }
        }
        let dependency = match form.operation {
            Operation::Add => {
                if !text.is_empty() {
                    arguments.push(format!("--features={text}"));
                }
                form.dependency
                    .as_deref()
                    .expect("crate name step completed")
            }
            Operation::Remove => {
                check_name(text)?;
                text
            }
            Operation::Update => text,
        };
        if !dependency.is_empty() {
            arguments.extend(["--".into(), dependency.into()]);
        }
        let lockfile = form.package.root().join("Cargo.lock");
        let projects = cx
            .services
            .get::<ProjectWorkspace>()
            .expect("Projects service");
        let operation = form.operation;
        let shown = Rc::clone(&self.0);
        let tell = move |error: &CommandError| {
            if let Some(form) = shown.borrow_mut().as_mut() {
                form.error = Some(error.to_string());
            }
        };
        let is_refused = tell.clone();
        let asking = projects
            .confirm_dependency_action(
                &form.package,
                operation.definition(),
                &lockfile,
                move |unit, facts| operation.plan(unit, &arguments, facts),
                move |asked, cx| match asked {
                    Ok(()) => cx.shell.close_dialog(),
                    Err(error) => {
                        is_refused(&error);
                        cx.shell.report_failure(error.to_string());
                    }
                },
                cx,
            )
            .inspect_err(tell)?;
        if let Some(form) = self.0.borrow_mut().as_mut() {
            form.asking = Some(Rc::new(asking));
        }
        Ok(())
    }
}

fn check_name(name: &str) -> Result<(), CommandError> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
    {
        Err(CommandError::failed(
            "Enter a crate name using letters, digits, hyphens or underscores",
        ))
    } else {
        Ok(())
    }
}
