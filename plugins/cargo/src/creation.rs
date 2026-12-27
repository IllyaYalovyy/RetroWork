//! Creates packages with Cargo and hands the result to Projects.

use super::{CARGO, tool_failure, without_install};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    FolderRequest, InputAction, InputModel, MenuId, ModuleResource, Shell, ShutdownWorker,
    TextLine, Tone, ViewContent, ViewEvent, ViewId, ViewLocation, ViewProvider,
    core::{MENU_FILE, MENU_START},
    task::{self, Captured, ProcessSpec},
};
use retrowork_projects::ProjectWorkspace;
use serde::Deserialize;
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    thread::{self, JoinHandle},
    time::Duration,
};

const VIEW: &str = "cargo.new-project";
const PICKED: &str = "cargo.create-in-folder";

/// The open form and the single admitted Cargo creation process.
#[derive(Default)]
struct Creation {
    form: RefCell<Form>,
    worker: RefCell<Option<JoinHandle<()>>>,
}

#[derive(Default)]
struct Form {
    workspace: Option<PathBuf>,
    revision: u64,
    error: Option<String>,
}

#[derive(Deserialize)]
struct FolderChoice {
    directory: PathBuf,
    name: String,
    library: bool,
}

pub(super) fn contribute(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let creation = Rc::new(Creation::default());
    cx.provide(creation.clone())?;
    cx.manage(creation.clone());
    cx.view(
        ViewId::literal(VIEW),
        "New Cargo Package",
        ViewLocation::Dialog,
        0,
        creation.clone(),
    )?;
    for (menu, item, title, command, member, order) in [
        (
            MENU_FILE,
            "new-project",
            "New Project",
            "cargo.new-project",
            false,
            5,
        ),
        (
            "project",
            "new-package",
            "New Package",
            "cargo.new-package",
            true,
            2,
        ),
    ] {
        let command = CommandId::literal(command);
        let form = creation.clone();
        cx.register_command(
            CommandDefinition::new(command.clone(), title, move |cx| {
                let projects = cx
                    .services
                    .get::<ProjectWorkspace>()
                    .expect("Projects service");
                let workspace = if member {
                    Some(cargo_workspace(&projects)?)
                } else {
                    None
                };
                let revision = form.form.borrow().revision + 1;
                *form.form.borrow_mut() = Form {
                    workspace,
                    revision,
                    error: None,
                };
                cx.shell.show_view(ViewId::literal(VIEW));
                Ok(())
            })
            .available_when({
                let creation = creation.clone();
                move |_, services, _| {
                    creation.idle().map_err(|error| error.to_string())?;
                    if member {
                        let projects = services
                            .get::<ProjectWorkspace>()
                            .expect("Projects service");
                        cargo_workspace(&projects).map_err(|error| error.to_string())?;
                    }
                    Ok(())
                }
            }),
        )?;
        let title = format!("{title}…");
        if !member {
            let start = MenuId::literal(MENU_START);
            cx.menu_item(start, item, &title, command.clone(), None, 101)?;
        }
        cx.menu_item(MenuId::literal(menu), item, &title, command, None, order)?;
    }
    cx.register_command(
        CommandDefinition::new(CommandId::literal(PICKED), "Create in Folder", move |cx| {
            let choice: FolderChoice = serde_json::from_value(cx.args.cloned().unwrap_or_default())
                .map_err(|error| CommandError::InvalidArguments(error.to_string()))?;
            if !choice.directory.is_absolute() {
                return Err(CommandError::failed("Select an absolute parent folder"));
            }
            creation.start(choice.directory, choice.name, choice.library, false, cx)
        })
        .requires_arguments(),
    )
}

fn cargo_workspace(projects: &ProjectWorkspace) -> Result<PathBuf, CommandError> {
    projects
        .project()
        .filter(|project| project.provider == "cargo")
        .map(|project| project.root.clone())
        .ok_or_else(|| CommandError::failed("Open a Cargo workspace first"))
}

impl ViewProvider for Creation {
    fn content(&self, _: &Shell) -> ViewContent {
        let form = self.form.borrow();
        let hint = form.workspace.as_ref().map_or_else(
            || "Choose Binary or Library to select the parent folder.".into(),
            |root| {
                format!(
                    "Choose Binary or Library to create a package in {}.",
                    root.display()
                )
            },
        );
        let error = (form.error.iter()).map(|error| TextLine::new(error, Tone::Error));
        let lines = [TextLine::new(hint, Tone::Normal)]
            .into_iter()
            .chain(error)
            .collect();
        ViewContent::InputForm(
            lines,
            InputModel {
                revision: form.revision,
                placeholder: "Package name".into(),
                actions: vec![
                    InputAction {
                        id: "binary",
                        label: "Binary".into(),
                        enabled: true,
                    },
                    InputAction {
                        id: "library",
                        label: "Library".into(),
                        enabled: true,
                    },
                ],
                ..InputModel::default()
            },
        )
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (name, library) = match event {
            ViewEvent::InputAction { action, text } if action == "binary" => (text, false),
            ViewEvent::InputAction { action, text } if action == "library" => (text, true),
            ViewEvent::InputSubmitted(text) => (text, false),
            ViewEvent::InputEdited(_) => {
                self.form.borrow_mut().error = None;
                return Ok(());
            }
            _ => return Err(CommandError::failed("Choose Binary or Library")),
        };
        if let Err(error) = child_name(&name) {
            self.form.borrow_mut().error = Some(error.clone());
            return Err(CommandError::failed(error));
        }
        let workspace = self.form.borrow().workspace.clone();
        if let Some(workspace) = workspace {
            self.start(workspace, name, library, true, cx)?;
        } else {
            cx.shell.choose_folder(FolderRequest {
                confirm: "Create Project Here".into(),
                command: CommandId::literal(PICKED),
                args: [
                    ("name".into(), name.into()),
                    ("library".into(), library.into()),
                ]
                .into_iter()
                .collect(),
            });
        }
        cx.shell.close_dialog();
        Ok(())
    }
}

impl Creation {
    fn idle(&self) -> Result<(), CommandError> {
        if self.worker.borrow().is_some() {
            return Err(CommandError::failed("Cargo is already creating a package"));
        }
        Ok(())
    }

    /// Admits one submission. Once it starts, the subprocess owns all writes.
    fn start(
        &self,
        directory: PathBuf,
        name: String,
        library: bool,
        member: bool,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.idle()?;
        child_name(&name).map_err(CommandError::failed)?;
        let destination = directory.join(&name);
        let inbox = cx.services.inbox();
        let worker = thread::Builder::new()
            .name("cargo-new".into())
            .spawn(move || {
                let result = create(&directory, &name, library, |spec| {
                    task::capture(spec, 64 * 1024, Duration::from_secs(60))
                });
                let _ = inbox.post_blocking(Box::new(move |cx| {
                    if let Some(creation) = cx.services.get::<Creation>() {
                        creation.worker.borrow_mut().take();
                        creation.finished(directory, &name, member, result, cx);
                    }
                }));
            })
            .map_err(|error| {
                CommandError::failed(format!(
                    "Cannot start cargo new at {}: {error}",
                    destination.display()
                ))
            })?;
        *self.worker.borrow_mut() = Some(worker);
        cx.shell
            .trace_mut()
            .record("cargo.creation_started", destination.display().to_string());
        cx.shell
            .set_status(format!("Creating {}…", destination.display()));
        Ok(())
    }

    fn finished(
        &self,
        parent: PathBuf,
        name: &str,
        member: bool,
        result: Result<Captured, String>,
        cx: &mut CommandContext<'_>,
    ) {
        let destination = parent.join(name);
        let result = result.and_then(|output| {
            let succeeded = output.outcome.succeeded();
            let tone = if succeeded { Tone::Normal } else { Tone::Error };
            for line in output.stdout.lines().chain(output.stderr.lines()) {
                cx.shell.output().append(line, tone);
            }
            if succeeded {
                Ok(())
            } else {
                Err(tool_failure("new", &output))
            }
        });
        match result {
            Err(reason) => {
                let message = format!("Cannot create {name}: {reason}");
                let path = format!("Destination: {}", destination.display());
                cx.shell
                    .trace_mut()
                    .record("cargo.creation_failed", format!("{message}\n{path}"));
                cx.shell.output().append(&message, Tone::Error);
                cx.shell.output().append(path, Tone::Error);
                cx.shell.set_status(message);
            }
            Ok(()) => {
                cx.shell
                    .trace_mut()
                    .record("cargo.created", destination.display().to_string());
                let projects = cx
                    .services
                    .get::<ProjectWorkspace>()
                    .expect("Projects service");
                if member {
                    projects.refresh_after_creation(&parent, destination, cx);
                } else {
                    projects.import_created(destination, cx);
                }
            }
        }
    }
}

impl ModuleResource for Creation {
    fn shutdown(&self) {
        drop(self.begin_shutdown());
    }

    fn begin_shutdown(&self) -> Option<ShutdownWorker> {
        self.worker.borrow_mut().take().map(Into::into)
    }
}

/// Validates the destination boundary. Cargo validates the actual package name.
fn child_name(name: &str) -> Result<(), String> {
    if name.contains(['\\', '\0']) || Path::new(name).file_name().is_none_or(|part| part != name) {
        return Err("Enter one package name with no path components".into());
    }
    Ok(())
}

/// Runs Cargo once against a missing direct child. Cargo owns all filesystem changes.
fn create(
    parent: &Path,
    name: &str,
    library: bool,
    run: impl FnOnce(&ProcessSpec) -> Result<Captured, String>,
) -> Result<Captured, String> {
    match fs::symlink_metadata(parent.join(name)) {
        Ok(_) => return Err("the destination already exists".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("cannot check the destination: {error}")),
    }
    let kind = if library { "--lib" } else { "--bin" };
    let spec = without_install(ProcessSpec::new(CARGO, parent))
        .args(["new", kind, "--color", "never", "--", name]);
    run(&spec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use task::TaskOutcome;

    #[test]
    fn a_name_is_one_literal_child() {
        for name in [
            "",
            ".",
            "..",
            "../elsewhere",
            "/absolute",
            "child/",
            "a/b",
            "a\\b",
            "a\0b",
        ] {
            assert!(child_name(name).is_err(), "{name:?}");
        }
        for name in ["example", "--help", "1invalid"] {
            assert_eq!(child_name(name), Ok(()), "{name:?}");
        }
    }

    #[test]
    fn interruption_leaves_cargo_output_and_a_retry_refuses_the_collision() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path();
        let destination = parent.join("sample");
        let source = destination.join("Cargo.toml");
        let output = create(parent, "sample", true, |spec| {
            assert_eq!(spec.cwd, parent);
            assert_eq!(
                spec.args,
                ["new", "--lib", "--color", "never", "--", "sample"]
            );
            fs::create_dir(&destination).unwrap();
            fs::write(&source, "partial output").unwrap();
            Ok(Captured {
                stdout: String::new(),
                stderr: "Cargo diagnostic".into(),
                outcome: TaskOutcome::Signalled(15),
            })
        })
        .unwrap();
        assert!(tool_failure("new", &output).contains("Cargo diagnostic"));
        let retry = create(parent, "sample", true, |_| {
            panic!("retry must not run Cargo")
        });
        assert_eq!(
            retry.err().as_deref(),
            Some("the destination already exists")
        );
        assert_eq!(fs::read_to_string(source).unwrap(), "partial output");
    }

    #[test]
    fn a_dangling_destination_symlink_is_an_existing_entry() {
        let temp = tempfile::tempdir().unwrap();
        let destination = temp.path().join("link");
        std::os::unix::fs::symlink("missing", &destination).unwrap();
        let result = create(temp.path(), "link", false, |_| panic!("must not run Cargo"));
        assert_eq!(
            result.err().as_deref(),
            Some("the destination already exists")
        );
        assert_eq!(fs::read_link(destination).unwrap(), Path::new("missing"));
    }
}
